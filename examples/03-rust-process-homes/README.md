# Example 03: Rust Process Homes

## The Everyday Problem

A document ingestion pipeline mixes three kinds of work. Downloading a file
from object storage is network I/O that spends most of its time waiting.
Verifying and hashing the file keeps a CPU busy, and real code often calls a C
library that blocks; run on an async task, that work stalls the Tokio worker
thread under it. Tying the steps together (download, verify, retry when a
download turns out to be truncated) is sequential logic that becomes hard to
follow when written as nested callbacks or a hand-built state machine.

This example gives each kind of work the kind of process that suits it, and
all three speak the same vocabulary: pids, mailboxes, calls, links, and
supervision.

## New Concepts in Plain English

- **Process homes (`Async`, `Thread`, `Fiber`):** Where a process's code runs.
  `ProcessSpec::async_task` runs it as an async Rust future, for work that
  awaits I/O; each `.await` frees DREAM's scheduler to run other processes.
  `ProcessSpec::thread` gives it a dedicated OS thread, for work that blocks.
  `ProcessSpec::fiber` runs it on a small stack inside DREAM's scheduler, so
  straight-line code with `recv` and `call` pauses only that fiber while other
  processes keep running. BEAM developers can read all three as ordinary
  processes; the home only decides how the Rust code is executed.
- **Thread ceiling (`VmConfig::thread_ceiling(1)`):** A cap on how many
  `Thread` processes may run at once. `Async` and `Fiber` processes do not
  count toward it. When the cap is reached, spawning another thread process
  fails at once with `SpawnError::ThreadPoolSaturated` instead of quietly
  creating more OS threads.
- **Links and trapping exits (`fiber.link`, `trap_exit(true)`):** A link ties
  two processes together: when one exits abnormally, the other is stopped too.
  A process that sets `trap_exit(true)` receives the exit as a
  `Delivery::Exit` message instead, so it can react, for example by retrying.

## Step-by-Step Walkthrough

`dreamvm run` executes `src/main.rs`, which prints one line per step:

1. **Step 1 - Start the three-home pipeline:** Boots DREAM with
   `thread_ceiling(1)`, then starts the async fetcher, a supervisor running
   the thread hasher (which takes the one thread permit), and the fiber
   coordinator.
2. **Step 2 - Ingest one document:** The coordinator calls the fetcher, hands
   the bytes to the hasher, and replies with an `IngestReceipt`.
3. **Step 3 - Enforce the thread ceiling:** While it is hashing invoice-1,
   the hasher holds the only permit and tries to start a second `Thread`
   process. That fails at once with
   `SpawnError::ThreadPoolSaturated { ceiling: 1 }`, and the receipt from
   Step 2 records the refusal.
4. **Step 4 - Recover from a crashed worker:** The first download of
   `invoice-7` is truncated, so the hasher exits with `corrupt_pdf`. The
   coordinator, linked to the hasher and trapping exits, receives
   `Delivery::Exit`. The replacement hasher sends the coordinator a
   `HasherReady` message once it can take requests. With both messages in
   hand, the coordinator downloads the file again and finishes the job on the
   second attempt.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/protocol.rs` | **DREAM (Rust)** | `FetchDocument`, `VerifyDigest`, `CoordinatorMessage`, and their replies |
| `src/async_fetcher.rs` | **DREAM (`Async` home)** | Simulated object-store downloads; the first download of `invoice-7` is truncated |
| `src/blocking_hasher.rs` | **DREAM (`Thread` home)** | Supervised hasher that announces when it is ready, verifies and hashes files, and exits on a truncated one |
| `src/fiber_coordinator.rs` | **DREAM (`Fiber` home)** | Runs fetch, verify, and retry as straight-line code, linked to the hasher with `trap_exit(true)` |
| `src/main.rs` | **Entrypoint & Tests** | Boots DREAM with `thread_ceiling(1)`, runs Steps 1-4, and checks the results in a test |
| `dreamvm.toml` | **Config** | Marks the directory as a pure-Rust DREAM project (`runtime = "none"`) |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with the `actors` and `fiber` features, plus `tokio` for the fetcher's timer |

The project uses the `dreamvm` `actors` profile plus the `fiber` feature,
which adds the `Fiber` home. Neither links the BEAM bytecode engine.

## Run and Test

```bash
cd examples/03-rust-process-homes
dreamvm run
dreamvm test
```

Expected output from `dreamvm run`:

```text
Step 1: started the async fetcher, the thread hasher, and the fiber coordinator
Step 2: ingested invoice-1 (55 bytes, digest a78fe6078d0aafb5) in 1 attempt
Step 3: during the hash, a second thread process was refused (thread ceiling 1)
Step 4: ingested invoice-7 in 2 attempts after the hasher exited with ["corrupt_pdf"]
DREAM stopped (Drained)
```

`cargo run` and `cargo test` work the same way.
