# Checking native Rust code

Use `dreamvm check --lint` to find Rust code that can block a scheduler,
abort a node, or call the runtime during cleanup. Look up a finding by ID
to see which code triggers it and how to fix it.

[Explain a finding](#understand-a-finding) |
[Suppress a finding](#handling-intentional-exceptions) |
[Lint catalog](#checks-available-today) |
[Scanner limits](#what-the-scanner-can-and-cannot-prove)

Run it from a project root (with `dreamvm.toml`) or pass one or more files and
directories directly (no manifest or Cargo build required):

```console
$ dreamvm check --lint
$ dreamvm check --lint native/my_app/src
```

Findings are warnings by default. Use `--deny-lints` in CI when a finding
should fail the job:

```console
$ dreamvm check --lint --deny-lints native/my_app/src
```

Check stderr for the coverage summary. For example, `no findings in 12 files`
means those files parsed and passed. The scanner lists unreadable inputs
and files that fail to parse as skipped. When some files were scanned and
some were skipped, the summary says `coverage is incomplete`.

| Exit | Meaning |
| ---- | ------- |
| `0` | Scan passed. By default, findings are warnings. A partial scan passes if it scanned at least one Rust file. A readable tree with no Rust files also passes. |
| `1` | At least one finding under `--deny-lints`, or a failed project `cargo check`. Either takes precedence over incomplete coverage in the lint phase. |
| `2` | Invalid usage, such as a named path that is missing or is neither a directory nor a Rust source file for `--lint`. |
| `3` | Skipped inputs left no Rust file scanned, or `--deny-lints` was set and the scanner skipped an input without finding a denied lint. |

In a project, bare `dreamvm check` also validates the configuration, runs
`cargo check` when it finds a Rust manifest, and verifies BEAM specs.
`dreamvm build` scans linked native crates for warnings during assembly.

## Understand a finding

Every finding has a stable ID and an explanation page:

```console
$ dreamvm check --explain-lint DVM-L020
$ dreamvm check --list-lints
```

You can use the full ID, a short form such as `l20`, or the slug
`blocking-twin-in-wrong-tier`. An unknown ID exits with status `2`.

**DVM-L020** matches the following method calls inside an `async fn` or a
function marked `#[bif]`.

- **Calls and messages.** `call_blocking`, `multi_call_blocking`,
  `cast_blocking`, `send_blocking`.
- **Code loading and evaluation.** `compile_and_load_blocking`,
  `load_beam_bytes_blocking`, `eval_blocking`.
- **VM inspection.** `memory_stats_blocking`, `process_summary_blocking`,
  `summary_blocking`.

In async code, await the corresponding method, for example
`node.load_beam_bytes(bytes).await`. Use a reentrant BIF when a callback
needs to suspend. To answer a pending request, call `reply` directly.
It is synchronous and safe to use in async code.

## Handling intentional exceptions

Follow the preferred pattern shown by `--explain` whenever possible so the code
compiles cleanly on stable Rust without suppressions:

```rust
impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(err) = self.flush() {
            tracing::warn!(%err, "failed to flush guard on drop");
        }
    }
}
```

The scanner recognizes two suppression forms:

**Inline comment** (works on stable Rust):

```rust
std::thread::sleep(Duration::from_secs(1)); // dreamvm-allow(l001)
```

Place `// dreamvm-allow(lNNN)` (or `// dreamvm-allow(all)`) on the flagged
line, at the start of a Rust line comment. Text inside a string literal or
block comment does not suppress a finding.

**Item-level attribute** (nightly only):

```rust
#[allow(dreamvm::l001)]
fn legacy_sync_handler() { /* ... */ }
```

Item-level `#[allow(dreamvm::lNNN)]` and `#[allow(dreamvm::all)]` attributes
suppress findings within the annotated item. Because stable `rustc` rejects
unregistered tool namespaces with `E0710` (`unknown tool name 'dreamvm'`),
this form only compiles on nightly Rust with `#![feature(register_tool)]` and
`#![register_tool(dreamvm)]`.

`#[cfg_attr(...)]` suppression is not yet recognized.

## Checks available today

The built-in scanner works from Rust syntax without compiling the crate. It
emits the checks marked `built in` below. Checks marked `catalog only` need type
or call-graph information to avoid noisy results; their IDs and explanation
pages are reserved, but `dreamvm check --lint` does not emit them yet.

| ID | Check | Availability | What it catches |
| --- | --- | --- | --- |
| `DVM-L001` | `blocking-call-in-fiber` | built in | Known blocking calls inside a `ProcessSpec::fiber` body. |
| `DVM-L002` | `thread-local-in-fiber` | built in | Access to `thread_local!` state inside a fiber. |
| `DVM-L003` | `checkpoint-free-hot-loop` | catalog only, advisory | A long fiber loop with no suspension point. |
| `DVM-L010` | `panic-in-drop` | built in | `panic!`, `unwrap`, or `expect` inside `Drop`. |
| `DVM-L011` | `process-exit-in-native` | built in | Process code that exits or aborts the host OS process. |
| `DVM-L012` | `spawn-outside-the-model` | built in | A bare `thread::spawn` or a runtime constructor such as `Runtime::new` inside native process code. |
| `DVM-L020` | `blocking-twin-in-wrong-tier` | built in | A blocking method such as `load_beam_bytes_blocking` inside an `async fn` or `#[bif]` function. |
| `DVM-L021` | `ambient-clock-in-process` | built in | `Instant::now()` or `SystemTime::now()` inside a fiber or `#[bif]` function. |
| `DVM-L030` | `persistent-term-put-in-loop` | built in | A call inside a loop whose string argument names `persistent_term:put` (a string heuristic; it does not check that the call evaluates Erlang). |
| `DVM-L031` | `big-parent-pinned` | catalog only, advisory | A small borrowed slice that keeps a large binary alive. |
| `DVM-L032` | `hot-eval-import` | built in, advisory | An isolated `#[import]` call (`name(..)`, `module::name(..)` or `module::eval::name(..)`) inside a loop. `#[import(process)]` and the `apply`/`fiber` routes are not flagged. Enable with `--advisory`. |
| `DVM-L040` | `resource-lock-across-suspend` | catalog only | A resource guard held while a process waits or delegates work to a blocking task. |
| `DVM-L041` | `env-from-drop` | built in | Process effects reached from a `Drop` implementation. |
| `DVM-L042` | `resource-in-exit-reason` | catalog only | A resource retained by an exit reason sent to links or monitors. |
| `DVM-L043` | `await-call-holding-from` | catalog only | An outbound wait while a service still holds an unanswered `ReplyTo`. |
| `DVM-L050` | `vec-u8-encoded-as-list` | macro-enforced at typed boundaries; lint catalog only elsewhere | `Vec<u8>` encoded as a list when a BEAM binary was intended. |

Advisory checks are quiet unless `--advisory` is present. They are useful when
reviewing performance-sensitive code, but their heuristics are not suitable as
default warnings.

## What the scanner can and cannot prove

The built-in checks recognize local syntax and scopes such as `#[bif]`,
`ProcessSpec::fiber`, `ProcessSpec::thread`, `Drop`, async functions, and loops.
A call named `fiber` or `thread` opens process scope for its closure
arguments. Method checks match names without resolving the receiver type,
so an unrelated type with a method named `call_blocking` can trigger DVM-L020.
A reference to `NAME` or `self::NAME` can match a `thread_local!` static
declared in the same file, even when a local variable shadows the name.

The scanner doesn't follow calls into other functions. If a fiber calls a
helper that blocks, review the helper even if the scan passes.
