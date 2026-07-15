# Checking native Rust code

`dreamvm lint` looks for Rust patterns that are legal to compile but unsafe or
surprising inside a DREAM process. It complements rustc and Clippy; it does not
check general Rust style.

Run it from a native crate or pass one or more files and directories:

```console
dreamvm lint
dreamvm lint native/my_app/src
```

Findings are warnings by default. Use `--deny-lints` in CI when a finding
should fail the job:

```console
dreamvm lint --deny-lints native/my_app/src
```

`dreamvm build` runs the same warning-level checks over native crates named in
`dream.build.toml`. The DREAM workspace also runs the linter over its native
examples and external SDK fixture in `just gate`.

## Understand a finding

Every finding has a stable ID and an explanation page:

```console
dreamvm lint --explain DVM-L020
dreamvm lint --list
```

The explanation describes why the pattern is risky and shows the preferred
alternative. For example, a blocking host call from async process code should
use its async form; blocking library work belongs on a thread process or the
offload pool.

## Suppress a deliberate use

The scanner recognizes item-level `allow` attributes:

```rust
#[allow(dreamvm::l010)]
impl Drop for Guard {
    fn drop(&mut self) {
        // The invariant and failure behavior should be clear here.
    }
}
```

Use the lowercase numeric token shown by `--explain`. A suppression applies to
the annotated item and its contents. `#[allow(dreamvm::all)]` is available, but
a narrow suppression is easier to review.

The attribute is understood by DREAM's source scanner. Stable rustc may also
report the tool lint as unknown unless the crate configures that namespace;
that compiler warning is separate from the DREAM lint result.

## Checks available today

The built-in scanner works from Rust syntax, without compiling the crate. It
emits the checks marked `built in` below. Checks marked `catalog only` need type
or call-graph information to avoid noisy results; their IDs and explanation
pages are reserved, but `dreamvm lint` does not emit them yet.

| ID | Check | Availability | What it catches |
| --- | --- | --- | --- |
| `DVM-L001` | `blocking-call-in-fiber` | built in | Known blocking calls inside a `ProcessSpec::fiber` body. |
| `DVM-L002` | `thread-local-in-fiber` | built in | Access to `thread_local!` state inside a fiber. |
| `DVM-L003` | `checkpoint-free-hot-loop` | catalog only, advisory | A long fiber loop with no wait or checkpoint. |
| `DVM-L010` | `panic-in-drop` | built in | `panic!`, `unwrap`, or `expect` inside `Drop`. |
| `DVM-L011` | `process-exit-in-native` | built in | Process code that exits or aborts the host OS process. |
| `DVM-L012` | `spawn-outside-the-model` | built in | A bare OS-thread or Tokio-runtime spawn inside native process code. |
| `DVM-L020` | `blocking-twin-in-wrong-tier` | built in | A blocking facade method, including `compile_and_load_blocking`, from async or scheduler code. |
| `DVM-L021` | `ambient-clock-in-process` | built in | Direct wall or monotonic clock reads where the process environment should supply time. |
| `DVM-L030` | `persistent-term-put-in-loop` | built in | A `persistent_term:put` evaluation inside a loop. |
| `DVM-L031` | `big-parent-pinned` | catalog only, advisory | A small borrowed slice that keeps a large binary alive. |
| `DVM-L032` | `hot-eval-import` | built in, advisory | An eval-backed `#[import]` call inside a loop. Enable with `--advisory`. |
| `DVM-L040` | `resource-lock-across-suspend` | catalog only | A resource guard held while a process waits or offloads work. |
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
They do not resolve method types or follow calls into another function. A
blocking helper called indirectly from a fiber may therefore require ordinary
code review even when the linter is quiet.

When a misuse can be prevented by an API type or macro error, DREAM should do
that instead of adding a lint. A compiler-integrated lint pack only earns its
place when concrete missed cases or false positives require type information.
