# Checking native Rust code

`dreamvm check --lint` looks for Rust patterns that are legal to compile but
unsafe or surprising inside a DREAM process. It complements `rustc` and Clippy;
it does not check general Rust style.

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

Every run ends with a coverage line on stderr, so a clean result says what it
covered: `no findings in 12 files`, or `12 files scanned, 0 skipped` when there
are findings. An input the scanner cannot cover (an unreadable file, directory
or directory entry, or a file that does not parse) is listed as skipped, and
the summary reports `N scanned, M skipped; coverage is incomplete`.

| Exit | Meaning |
| ---- | ------- |
| `0` | The scan finished. Without `--deny-lints`, findings and skipped inputs do not fail it. |
| `1` | `--deny-lints` and at least one finding. This takes precedence over `3`. |
| `3` | The scan did not cover its input: skipped inputs left no Rust file scanned, or, under `--deny-lints`, any input was skipped. |

An empty but readable tree is not an incomplete scan. A named path that does
not exist, or that is neither a directory nor a file the selected checks read,
is rejected before scanning with exit `2`.

Running bare `dreamvm check` in a project validates `dreamvm.toml`, runs these
native Rust lints plus `cargo check`, and verifies BEAM specs together.
`dreamvm build` also runs warning-level lint checks over native crates named in
`dreamvm.toml`. The DREAM workspace runs the linter over its native examples
and external SDK fixture in `just gate`.

## Understand a finding

Every finding has a stable ID and an explanation page:

```console
$ dreamvm check --explain-lint DVM-L020
$ dreamvm check --list-lints
```

The explanation describes why the pattern is risky and shows the preferred
alternative. For example, a blocking host call from async process code should
use its async form. Put supervised blocking work in a thread process or use
`tokio::task::spawn_blocking` for a blocking call from async Tokio code. Passing an unknown lint ID exits with status `2`.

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
line. This is the recommended form because it compiles on every Rust toolchain.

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
| `DVM-L012` | `spawn-outside-the-model` | built in | A bare OS-thread or Tokio-runtime spawn inside native process code. |
| `DVM-L020` | `blocking-twin-in-wrong-tier` | built in | A blocking facade method, including `compile_and_load_blocking`, from async or scheduler code. |
| `DVM-L021` | `ambient-clock-in-process` | built in | Direct wall or monotonic clock reads where the process environment should supply time. |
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
Scopes are recognized by spelling: a call whose last path segment is `fiber` or
`thread` and that has a closure argument opens process scope for that closure,
and the blocking-call and runtime-operation checks match method names without
resolving the receiver type, so a same-named method on an unrelated type is
reported too. Thread-local access is matched by unqualified name, so a local
variable that reuses the name of a `thread_local!` static is reported. They do
not follow calls into another function. A
blocking helper called indirectly from a fiber may therefore require ordinary
code review even when the linter is quiet.

When a misuse can be prevented by an API type or macro error, DREAM uses the
type system or macro check instead of adding a lint. A compiler-integrated lint
pack only earns its place when concrete missed cases or false positives require
type information.
