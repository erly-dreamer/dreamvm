# Fresh-eyes v6 review -- findings

Date: 2026-06-06. Worktree: `agent-slot-4` (`.claude/agent-pool/slot-4`),
base SHA `f7bf2e07` (fresh-eyes-v5-findings.md).

Scope: 18 commits: dreamvm-sched god-object decomposition (Phase 1-3:
ModuleRegistry, fixtures, Environment), prim_tty NIF Phase 1 + ShellState
resource, v5 F3/F5 fixes (byte_size MatchContext rounds up, cpu_topology shape),
pending_pdict_writes drain (v5 F1), HO BIF tail-call frame pop, fullsweep_after
spawn-default, 4-slot persistent agent pool, erly symlink, doc fixes (v5
F6/F7/F8/F9/F11/F14/F15).

Read-only review -- no source files modified. One commit at end for this
document. Severity ladder: **critical** (correctness bug on real OTP fixtures or
production-equivalent path), **important** (latent OTP-divergence or perf/wedge
hazard reachable from production code), **nit** (smell, documentation gap,
low-impact divergence).

---

## Target 1 -- `prim_tty` NIF surface

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs`.

### F1 (important) -- `tty_is_open/2` ignores the fd argument; OTP uses `poll(POLLHUP)`

DREAM's `bif_prim_tty_tty_is_open` ignores `_fd` and returns `true` for any live
`ShellState` resource. OTP's NIF (`prim_tty_nif.c:678-744`) calls
`poll(fd, POLLHUP, 0)` on the actual fd: if `POLLHUP` fires, the fd is dead and
the NIF returns `false`. DREAM always returns `true`, even for a hung-up fd.

Consequence: on Phase 1b (async read_nif) or when `user_drv` drives the REPL and
the underlying pty master is closed, `prim_tty.erl` would see `is_open = true`
indefinitely and loop rather than exiting gracefully. The `is_open` check is used
by `prim_tty:tty_select_done/1` to decide whether to re-register with the driver.

OTP source: `erts/emulator/nifs/common/prim_tty_nif.c:726-742`
(`poll(fd, POLLHUP, 0)` + `POLLHUP` check).

Fix sketch: extract the fd from the `_fd` argument (the atom `stdin`/`stdout`
passed by `prim_tty.erl`), call `rustix::event::poll` with `POLLHUP | POLLRDHUP`,
and return the result.

### F2 (important) -- `tty_init/2` re-enables OPOST; OTP explicitly disables it

DREAM's `tty_init` calls `make_raw()` (cfmakeraw equivalent) then re-enables
`OPOST`:

```rust
new_termios.make_raw();
new_termios.output_modes |= rustix::termios::OutputModes::OPOST;
```

OTP's NIF (`prim_tty_nif.c:1117`) explicitly clears OPOST:
`tty->tty_smode.c_oflag &= ~OPOST`.

`OPOST` enables output post-processing, most visibly `\n` -> `\r\n` translation.
When OPOST is on, writing `\n` emits two bytes; when off, it emits one. OTP
disables it so `prim_tty.erl` controls all cursor movement explicitly via ANSI
sequences. With OPOST on, DREAM will double the line-feed character for every
newline in the REPL output, producing misaligned cursor positioning once Phase 1b
lands real I/O.

This is benign for Phase 1 (no real tty I/O flows; `write_nif` works on
non-raw output), but must be fixed before Phase 1b is wired.

OTP source: `prim_tty_nif.c:1117` (`c_oflag &= ~OPOST`).

Fix: change `|= OPOST` to `&= ~OPOST` (remove the re-enable line).

### F3 (important) -- `tty_init/2` uses `OptionalActions::Drain`; OTP uses `TCSANOW`

DREAM passes `OptionalActions::Drain` to `tcsetattr`, which waits for all
pending output to drain before applying the new termios. OTP's NIF uses `TCSANOW`
(`prim_tty_nif.c:1131`), which applies immediately regardless of pending output.

In practice on a freshly opened tty with no pending output, the difference is
invisible. However in a session where output is buffered (e.g., the user's shell
startup emits text), DREAM's `Drain` blocks the caller until the buffer is
flushed. This could cause a noticeable delay when starting the interactive shell.

OTP source: `prim_tty_nif.c:1131` (`tcsetattr(tty->ofd, TCSANOW, ...)`).

Fix: change `OptionalActions::Drain` to `OptionalActions::Now`.

### F4 (nit) -- `tty_window_size` pty test bypasses the resource; only tests raw `tcgetwinsize`

The PTY-based test (`tty_window_size_against_pty`) directly calls
`termios::tcgetwinsize(slave.as_fd())` rather than routing through the
`ShellState` resource and `bif_prim_tty_tty_window_size_inner`. The comment
explains this is because `ShellState::fd_out()` maps non-standard fds to stdout.
The test therefore validates the syscall works in CI (useful), but does not
actually exercise `bif_prim_tty_tty_window_size` end-to-end.

The test comment is honest about this. No correctness risk; document only.

### F5 (nit) -- `read_nif/3` stub returns `{ok, <<>>}` unconditionally; OTP returns `{ok, <<>>}` only on EAGAIN

OTP's NIF does a real non-blocking read on `ifd` and returns the bytes on
success; only `EAGAIN`/`EWOULDBLOCK` yields `{ok, <<>>}`. DREAM's Phase 1 stub
always returns `{ok, <<>>}`.

The Erlang reader loop expects that `{ok, <<>>}` means "no data yet, wait for
the next select event." With DREAM always returning `{ok, <<>>}`, the loop will
spin on every scheduler pass until Phase 1b wires the actual async read. In
Phase 1 this is fine because the reader loop only re-registers for a select event
that never fires (no `tty_select` driver wired). Documented; no fix needed until
Phase 1b.

---

## Target 2 -- `system_info` cpu_topology shape

File: `crates/dreamvm-interp/src/dispatch/runtime_system_info.rs`.

### F6 (critical) -- `cpu_topology` returns the wrong shape: nested proplist vs flat 7-tuple list

DREAM emits:
```erlang
[{processor, [{core, [{thread, {logical, N}}]}, ...]}]
```

OTP's `erts_get_cpu_topology_term` (`erl_cpu_topology.c:1516-1543`,
`bld_topology_term`) emits a flat list of 7-element tuples:
```erlang
[{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}, ...]
```
one tuple per logical CPU.

This is a critical divergence. Any code that pattern-matches
`erlang:system_info(cpu_topology)` against `{cpu, ...}` 7-tuples will either
`badmatch` or fall through on DREAM's output.

The nested proplist shape is what `erlang:system_flag(cpu_topology, NewTopo)`
ACCEPTS as input (the format written TO the system), not what `system_info`
returns. DREAM has conflated the write format with the read format.

OTP source: `erts/emulator/beam/erl_cpu_topology.c:1516-1543`,
function `bld_topology_term`. The returned tuples are
`{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` with 7 fields
(arity 7 plus the `cpu` tag = 8-element tuples in OTP terms; the constant
`7` passed to `erts_bld_tuple` is the arity of the data payload, making
the final tuple have 8 elements).

Fix: change the `"cpu_topology"` arm to emit a list of
`{cpu, N, 0, -1, I, 0, I}` tuples (one per logical CPU index `I`), using
`node = -1` (no NUMA node), `processor = 0`, `processor_node = -1`,
`core = I`, `thread = 0`, `logical = I` -- the flat single-NUMA emission
OTP uses when hwloc cannot distinguish cores from threads.

---

## Target 3 -- dreamvm-sched decomposition

Files: `crates/dreamvm-sched/src/{environment,module_registry,controllers/}.rs`.

### F7 (nit) -- `ControllerSet` comment says "Phase 4 holds only `ac`" but the doc says `BootExecutor` is excluded "for the duration of a single boot run"

The comment in `controllers/mod.rs:24` states the `BootExecutor` "holds a borrow
of `Scheduler` for the duration of a single boot run and is not stored here,"
which is correct. However, the Phase 4 note in the `ControllerSet` struct doc
implies that subsequent phases may add additional fields, but `BootExecutor`'s
transient nature means it will never be stored here -- this lifetime constraint is
not called out. A minor doc clarity gap; no correctness issue.

### F8 (nit) -- `Environment::new` takes too many positional arguments; moves future callers toward confusion

`Environment::new` at line 174 takes 5 arguments (`atom_table`, `bif_table`,
`dispatch_table`, `export_registry`, `ets_registry`) and hard-codes the rest.
There is no builder or doc comment explaining which fields must be initialized
after construction (e.g., `vm_registries`, `boot_mode`). This is a seam-design
observation for Phase 5 (multi-scheduler prep); no current bug.

---

## Target 4 -- `pending_pdict_writes` drain (v5 F1 fix)

Commit `7a01898c`. File: `crates/dreamvm-interp/src/lib.rs`.

### F9 (nit) -- `discard_pending_pdict_writes` is named "discard" but the doc says "clear stale writes before dispatch"

The function name `discard_pending_pdict_writes` and its doc ("clears stale
writes from a previous dispatch cycle") are correct. The more surprising case is
calling `discard` BEFORE dispatch and `drain` AFTER success. The asymmetry is
correct (stale writes from a previous errored BIF call must not bleed into the
next), but one of the tests at line 23133 calls it "stale write cleared before
next dispatch" while the discard function's own doc says "must be empty at
scheduling boundaries." The difference is subtle but tests are the story here.
Low risk; doc consistency only.

---

## Target 5 -- HO BIF tail-call frame pop (commit `0250c833`)

File: `crates/dreamvm-interp/src/lib.rs`.

### F10 (nit) -- `BifReturn::Term` arm in the non-tail `op_call_ext` ETS HO BIF path does not restore `y_top`

In the non-tail ETS HO BIF path (`op_call_ext`, line 8556-8559):
```rust
Ok(BifReturn::Term(result)) => {
    self.process.x_regs[0] = result;
    self.process.ip = outer_resume_ip;
}
```
The `y_top` is NOT restored here, because for a non-tail call the return frame
was NOT popped (the frame will be popped by the normal `Return` opcode from the
continuation). The `outer_resume_ip = self.process.ip + 1` is set BEFORE any
stack mutation and the frame is left intact. This is correct: the fold completes
synchronously (term result), no frame push happened for the fold itself, and the
existing return frame is intact for the continuation. No bug; observational
verification only.

---

## Target 6 -- agent pool scripts

Files: `scripts/agent-pool-init.sh`, `scripts/agent-pool-reset.sh`.

### F11 (important) -- `agent-pool-reset.sh` does not re-apply the per-slot `target-dir` after `git reset --hard`

`agent-pool-reset.sh` runs `git reset --hard $slot_branch` inside the slot
directory. `git reset --hard` reverts ALL tracked files to the HEAD state,
including `.cargo/config.toml`. Even though `git update-index --assume-unchanged`
was set at init time, `git reset --hard` still overwrites the working-tree file.

After the reset, `.cargo/config.toml` contains only `[alias]` (the committed
content) -- the `[build] target-dir = "/tmp/dream-slot-N"` entry written by
`agent-pool-init.sh` is gone. The next agent that uses the slot will build into
the default workspace `target/` directory shared with the main checkout, violating
build isolation.

The reset script should re-write the target-dir after reset (same content
`agent-pool-init.sh` wrote originally) and re-set `--assume-unchanged`.

Fix sketch: add to `agent-pool-reset.sh` after the `git reset --hard` + clean:
```bash
cat > "$slot_dir/.cargo/config.toml" <<CARGO
[alias]
xtask = "run --quiet -p xtask --"

[build]
target-dir = "/tmp/dream-slot-$slot"
CARGO
(cd "$slot_dir" && git update-index --assume-unchanged .cargo/config.toml)
```

Note: `init-worktree-cargo.sh` (the SessionStart hook) would create
`/tmp/dream-wt-slot-N` (different from `/tmp/dream-slot-N`), compounding the
issue if the hook fires after a reset. The pool's slots and the
`init-worktree-cargo.sh` generic worktree hook use different naming conventions
-- the pool's target dirs should take precedence for pooled slots.

### F12 (nit) -- erly symlink uses `realpath` which breaks if `../erly` is itself a symlink

`agent-pool-init.sh:35`:
```bash
ln -s "$(realpath "$repo_root/../erly")" "$repo_root/.claude/agent-pool/erly"
```

`realpath` resolves the final target. If `~/projects/erly` is itself a symlink
(e.g., pointing to a different location), `realpath` will expand it to the
ultimate target. If that path later becomes invalid (disk remount, moved repo),
the pool symlink silently breaks. A simpler `ln -s "$repo_root/../erly"` with a
relative path would tolerate the indirection. Low-risk in practice; noted for
future robustness.

---

## Target 7 -- compile probe tests (`compile:forms/2`, `compile:file/2`)

File: `crates/dreamvm/tests/compile_forms_probe.rs`.

### F13 (nit) -- probe correctly gates on mise OTP 29.0.1 but does not skip cleanly under `cargo test --no-run`

The probe's `eprintln!` + `return` guard (line 178-184) means `cargo test` in a
CI environment without OTP will produce an unexpected-pass (the test exits
without `#[ignore]`). The test will show as passing (exit 0), not as skipped.
This is fine for correctness but slightly odd in CI output -- a
`#[cfg_attr(not(feature = "otp-installed"), ignore)]` or
`std::env::var("SKIP_OTP_PROBES")` check would be cleaner. Low priority.

---

## Summary

| # | Severity | Area | Short description |
|---|----------|------|-------------------|
| F1 | important | prim_tty | `tty_is_open` ignores fd; OTP polls POLLHUP |
| F2 | important | prim_tty | `tty_init` re-enables OPOST; OTP disables it |
| F3 | important | prim_tty | `tty_init` uses Drain; OTP uses TCSANOW |
| F4 | nit | prim_tty | pty test bypasses the resource |
| F5 | nit | prim_tty | `read_nif` stub always returns `{ok,<<>>}` |
| F6 | critical | system_info | `cpu_topology` emits nested proplist not OTP 7-tuple list |
| F7 | nit | sched decomp | ControllerSet doc omits BootExecutor permanence reasoning |
| F8 | nit | sched decomp | `Environment::new` positional args grow without builder |
| F9 | nit | pdict drain | `discard` naming vs doc slightly inconsistent |
| F10 | nit | HO BIF fix | non-tail BifReturn::Term arm verified correct (observation) |
| F11 | important | pool scripts | `reset.sh` loses `target-dir` after `git reset --hard` |
| F12 | nit | pool scripts | erly symlink uses `realpath`; relative path more robust |
| F13 | nit | compile probe | probe shows as passing (not skipped) when OTP absent |

**Critical**: 1 (F6 -- cpu_topology wrong shape).
**Important**: 4 (F1 -- tty_is_open, F2 -- OPOST, F3 -- TCSANOW, F11 -- pool reset target-dir loss).
**Nit**: 8.
