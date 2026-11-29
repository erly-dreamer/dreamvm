# Example 02: Rust Supervised Workers

## The Everyday Problem

Outbound webhook workers fail in production. A customer endpoint sends back a
corrupt response, or resets the connection halfway through, and the code that
parses the answer gives up. With plain Tokio tasks, callers usually hold an
`mpsc::Sender` for the worker. When the task panics or exits, that channel
closes, and every caller has to notice, rebuild the worker, and find the new
channel. Restart logic written by hand also needs a limit: a worker that fails
on every start, for example because of a bad configuration, should not spin in
a tight crash loop.

This example puts the worker under a supervisor. Callers reach it by a
registered name, the supervisor replaces it after a crash, and a restart budget
stops the tree when failures keep coming.

## New Concepts in Plain English

- **Registered name (`webhook_worker`):** A process can be registered under a
  name. Callers send to the name, and DREAM looks up the current process on
  every call, so after a restart the same call reaches the replacement. Rust
  developers can think of it as a service-discovery entry that updates itself;
  BEAM developers know it as `register/2`.
- **Supervisor and restart type (`SupervisorSpec`, `Child`,
  `RestartType::Transient`):** A supervisor starts its children and watches
  them. A `Transient` child is restarted when it exits abnormally (a crash) and
  left stopped when it exits normally. Each restart builds the worker from
  scratch through the factory you supplied, so it never inherits half-updated
  state.
- **Restart intensity (`intensity(3, Duration::from_secs(60))`):** The restart
  budget. Up to 3 restarts within 60 seconds are treated as transient glitches.
  A fourth crash inside that window means something is persistently broken, so
  the supervisor stops its children and exits, letting a supervisor above it
  (or the operator) decide what to do.
- **Inspecting processes (`ProcessHandle::summary`,
  `SupervisorHandle::children`):** `summary` reports a process's mailbox
  length and other counters; `children` lists the supervisor's children and the
  pid each one currently runs under. The example uses them instead of side
  channels to see what the tree is doing.

## Step-by-Step Walkthrough

`dreamvm run` executes `src/main.rs`, which prints one line per step:

1. **Step 1 - Boot the supervision tree:** Starts `webhook_supervisor` with one
   child, the shared worker registered as `webhook_worker` (generation 1).
2. **Step 2 - Deliver a healthy webhook by name:** Calls `webhook_worker` by
   name and reads the worker's `summary()` to see its mailbox length.
3. **Step 3 - Recover after a crash:** Sends a delivery whose simulated
   endpoint answers with garbage. The worker stops with
   `corrupt_upstream_response`, so the in-flight call fails with that reason.
   The example asks `children()` until the supervisor reports a new pid, then
   calls `webhook_worker` by name again and reaches generation 2.
4. **Step 4 - Attach and retire a dynamic worker:** Adds a worker for a
   priority tenant with `start_child`, delivers one event to it, removes it
   with `terminate_child` and `delete_child`, and stops DREAM.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/protocol.rs` | **DREAM (Rust)** | `DeliverWebhook`, `DeliveryReceipt`, the simulated endpoint, and `UpstreamFailure` |
| `src/webhook_worker.rs` | **DREAM (Rust)** | The `WebhookWorker` typed service, which stops with an error reason on a corrupt response |
| `src/supervisor_tree.rs` | **DREAM (Rust)** | Builds the `SupervisorSpec` and worker `Child` entries, and waits for a replacement worker |
| `src/main.rs` | **Entrypoint & Tests** | Runs Steps 1-4; tests cover the walkthrough and a crash loop that exhausts the restart budget |
| `dreamvm.toml` | **Config** | Marks the directory as a pure-Rust DREAM project (`runtime = "none"`) |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with the `actors` feature |

The project uses the `dreamvm` `actors` profile, which links processes,
mailboxes, typed services, and supervision without the BEAM bytecode engine.
This example uses the blocking API (`call_blocking`, `children_blocking`) from
a plain `fn main`; every blocking method has an async twin for Tokio code.

## Run and Test

```bash
cd examples/02-rust-supervised-workers
dreamvm run
dreamvm test
```

Expected output from `dreamvm run`:

```text
Step 1: webhook_supervisor started webhook_worker
Step 2: delivered event 1 with status 202 (worker generation 1, 0 queued)
Step 3: worker exited with corrupt_upstream_response; the replacement delivered event 3 (worker generation 2)
Step 4: priority_webhook_worker delivered event 4 and was removed; 1 child left; DREAM stopped (Drained)
```

`cargo run` and `cargo test` work the same way.
