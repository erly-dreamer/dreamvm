# Fresh-eyes v8 review -- findings

Date: 2026-06-07. Worktree: `agent-slot-3` (`.claude/agent-pool/slot-3`),
base SHA `6d703911` (fresh-eyes-v7-findings.md).

Scope: 7 commits (4 on the slot branch, 3 on `main` ahead of slot):

- `fe6a498f` -- fix(sched,bif-erlang): v7 F4 + F10 (long_schedule out_mfa + map_info badmap)
- `44e671ae` -- shell(phase 3): dream erl smoke test + prim_tty load_nif unblock
- `c5570ca0` -- bif(file): return {error,eisdir} when prim_file:open/2 opens a directory read-only
- `892f0884` -- fix(bif-erlang): un-ignore prim_tty pty read tests; reactor-race + sandbox probe
- `ba125991` -- fix(prim_tty): tty_is_open/2 fd argument is an atom, not an integer (v7 F1 fix)
- `1d8c6e53` -- fix(sched): emit gc_minor_start before the GC sweep, not after (v7 F5 fix)
- `eb8f26d1` -- fix(ir,interp): intercept -nifs([..]) intra-module local calls

Read-only review -- no source files modified. One commit at end for this
document. Severity ladder: **critical** (correctness bug on real OTP fixtures
or production-equivalent path), **important** (latent OTP-divergence or
perf/wedge hazard reachable from production code), **nit** (smell,
documentation gap, low-impact divergence).

---

## Target 1 -- NifStartBifIntercept post-lower rewrite

Files: `crates/dreamvm-ir/src/lower.rs`, `crates/dreamvm-ir/src/lib.rs`,
`crates/dreamvm-interp/src/lib.rs`.

### F1 (important) -- gc_minor_start false-negative when live_hint=Some(0) and heap is pre-populated

Commit `1d8c6e53` precomputes `will_gc` to decide whether to emit
`gc_minor_start` before the GC sweep. The predicate is:

```rust
let will_gc = !roots.is_empty() || gc_requested;
```

`roots` is built from `x_regs[..x_root_extent]` and `y_stack[..y_gc_extent]`.
When a `test_heap` opcode records `gc_live_hint = Some(0)` (zero declared live
registers), `x_root_extent = 0` and `y_gc_extent = 0`, so `roots` is empty.

Inside the `proc` borrow block, roots are pushed into young-gen before the
`should_gc` check. But the young-gen could have been non-empty from a prior
slot (terms surviving there before promotion to old-gen). In that case:

- `will_gc = false` (roots empty, gc_requested false)
- `should_gc = true` (young_len > 0 from prior slot content)
- GC runs, `did_gc_cell.set(true)`
- Chain B fires: `gc_minor_end` is emitted with no preceding `gc_minor_start`

The commit message says "roots vector is non-empty (they are pushed into
young-gen before the should_gc check, making young_len > 0)". That reasoning
is only valid when the pre-push young_len was 0. It does not hold when
young_len was already > 0 from a previous slot.

The gap is observable when:
1. A process runs one slot with `gc_live_hint = Some(0)` and no explicit GC
   (e.g., a loop body where the compiler declares all temps dead at a `test_heap`).
2. The process's young heap was left non-empty from the previous slot.

Practical frequency is moderate: `Some(0)` hints are normal for tight loops.
Pre-existing young-gen content is possible whenever a prior slot's roots were
non-empty and the minor-GC escalation threshold has not yet been crossed.

Fix sketch: redefine `will_gc` to also check `proc.heap.young_len() > 0`
before the `proc` borrow block ends, or move the `gc_minor_start` emission
into the borrow block itself (requiring a `Cell`-wrapped flag like
`did_gc_cell`). Either preserves the "before sweep" ordering.

OTP authority: `erts/emulator/beam/erl_trace.c:1439` (start fires before
the minor-GC call, end fires after).

---

### F2 (nit) -- `first_body_instruction_index` has no per-function stop boundary

`first_body_instruction_index` (lower.rs) scans forward from `func_start`
over the flat instruction vector without stopping at the next function's
prologue:

```rust
instructions.iter().enumerate().skip(func_start)
    .find(|(_, ir)| !matches!(ir, Label { .. } | Line { .. } | FuncInfo { .. }))
```

If a function has only a prologue (Label/FuncInfo/Line) and no body -- invalid
BEAM, but possible with a malformed input file -- the scan can match into the
next function's body and write a `NifStartBifIntercept` at the wrong offset.
The subsequent `matches!(instructions[first_idx], Instruction::NifStart)` guard
limits the damage: the wrong-function write only fires if the next function
also starts with a NifStart and the current function's MFA resolves to a
native BIF. In practice valid `.beam` output is never empty-bodied.

Noted as a nit rather than important because: (a) the BIF-resolver check
provides a second gate, (b) DREAM's single-tenant trust model trusts bytecode
that passed the loader's validation, and (c) the OTP compiler never emits
empty bodies.

No fix required before v0.6 unless malformed-bytecode resilience is promoted
in `docs/stewardship/resilience.md`.

---

### F3 (nit) -- `op_nif_start_bif_intercept` indexes x_regs without a bounds check

```rust
let args: Vec<Term> = (0..arg_count)
    .map(|i| self.process.x_regs[i].clone())
    .collect();
```

`x_regs` is initialized to 1024 slots (`X_REG_COUNT`). OTP caps function
arity at 255, well under 1024, so this is safe for any `.beam` file produced
by OTP tools. A crafted module with arity > 1024 would panic here. The single-
tenant trust model currently treats loaded bytecode as validated, so this is
low risk. Consistent with the pattern in `op_call_ext` (which also indexes
x_regs by arity) and the `X_REG_COUNT = 1024` constant already acts as the
de-facto cap.

Nit: match the `.get(i).cloned().unwrap_or(Term(Repr::Nil))` defensive style
used in `op_func_info` (line 6450) for consistency with other x_regs accesses
that acknowledge the bounds.

---

## Target 2 -- dream erl smoke test

File: `crates/dreamvm-cli/tests/dream_erl_smoke.rs`.

### F4 (nit) -- output pattern `b"2\r"` / `b"2\n"` matches on any `2` preceded by a digit

The banner probe loops polling `buf.windows(2)` for `b"2\r"` or `b"2\n"`.
This would false-positive on output like `12\n` or `32\n`. For the specific
`1+1.\n` -> `2\n` round-trip the REPL emits (without preceding digits in the
same write), this is fine in practice. If the shell prefixes `2` with prompt
text like `1> 2\n`, the window check would still fire correctly. Noted as a nit
rather than a bug because the only value on stdout from `1+1.` is the literal
integer `2`.

---

### F5 (nit) -- drain threads are detached; final_buf may be stale at assertion time

`spawn_dreamvm_cli` spawns two detached `std::thread::spawn` threads that
drain stdout/stderr into a shared `Arc<Mutex<Vec<u8>>>`. After `child.wait()`
the test clones `buf` for the error-message dump. Because the drain threads are
not joined, there is a race between `child.wait()` completing (which closes the
child's write end of the pipe, unblocking the drain threads' `read(2)` with
EOF) and the drain threads actually writing the final bytes into `buf`. The
`final_buf` used in the assertion error message may therefore be missing the
last few bytes of output.

This does not affect correctness of the `saw_two` / `saw_banner` flags (those
are set during the polling loop, before `child.wait()`). The race only affects
the diagnostic dump in the assertion message on failure.

Fix sketch: return `JoinHandle`s from `spawn_dreamvm_cli` and join them before
cloning the final buffer.

---

## Target 3 -- prim_file eisdir

File: `crates/dreamvm-bif-file/src/handles.rs`.

### F6 (pass) -- metadata() call is fstat on the open fd; no TOCTOU

The commit note claims `file.metadata()` calls `fstat` (no TOCTOU). This is
confirmed: `std::fs::File::metadata()` on Unix is `fstat(fd)`, not
`stat(path)`. The `is_ok_and` guard collapses to `false` if `fstat` itself
fails (impossible in normal operation on a just-opened fd), silently passing
the dirfd through as a valid handle. That is conservative and safe.

The check is conditioned on `!write_flag && !append_flag`. On Linux,
`open(dir, O_WRONLY)` fails with `EISDIR` at the kernel level, so the
`Err(e)` path fires first and the directory check is not needed for write/
append modes. The conditional is correct.

Non-Linux behavior: macOS `open(dir, O_RDONLY)` also succeeds and returns a
dirfd, so the `fstat` check fires and returns `{error, eisdir}` correctly. On
Windows, `std::fs::OpenOptions::open()` on a directory with read-only mode
fails with `Access is denied`, so `Err(e)` fires before the fstat check --
correct behavior without platform-specific code.

No issues found in this area.

---

## Target 4 -- prim_tty tty_is_open atom fix

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs` (commit `ba125991`).

### F7 (pass) -- atom dispatch matches OTP authority

Commit `ba125991` replaces the `Repr::Int(0) / Repr::Int(_)` gate with
`Repr::Atom` matching on `"stdin"` -> `fd_in()`, `"stdout"` or `"stderr"` ->
`fd_out()`. OTP's `tty_get_fd` (prim_tty_nif.c:228-239) does exactly this.
Integer arguments now hit the `_ => Err(badarg())` arm, which is correct:
OTP's `tty_get_fd` also returns 0 (badarg) for non-atom inputs.

The pre-existing test that passed `Repr::Int(0)` is updated to `atom("stdout")`
as a regression guard. Five new tests cover all three atoms plus integer and
unknown-atom badarg cases.

No issues found in this area.

---

## Target 5 -- GC trace ordering (split verdict)

### F8 (pass) -- gc_minor_start emitted before sweep in the common case

Commit `1d8c6e53` correctly moves `gc_minor_start` emission to before the
`proc` borrow block when `will_gc = true`. In the common case (non-empty
roots from live x_regs, or explicit `garbage_collect/0`), `will_gc = true`
and the start event fires before the GC sweep. The test
`gc_trace_start_emitted_before_end` drives this path and asserts message
ordering. The test is sound: it uses a raw (never-scheduled) tracer process
with `peek_all()` to read the mailbox without races.

The `gc_minor_end` Chain-B path is correctly gated on `did_gc_cell.get()`
(which is only set when GC actually ran). If `will_gc` is a false positive
(GC predicted but not run -- impossible by construction since `will_gc`
implies either non-empty roots that push into young-gen or `gc_requested`
which also gates `should_gc`), no `gc_minor_end` would fire. The pairing
logic is sound for the `will_gc = true` path.

See F1 for the `will_gc = false` / `should_gc = true` false-negative edge case.

---

## Target 6 -- prim_tty pty read test un-ignore

File: `crates/dreamvm-bif-erlang/src/prim_tty.rs`.

### F9 (nit) -- `read_nif_future_drops_cleanly` writer thread sleep is a timing assumption

The writer thread sleeps 50ms before writing `b"after_drop"` to the pty
master. The first `read_nif_via_async_fd` is dropped after a 20ms timeout,
leaving 30ms for the second `AsyncFd` to register and park before the write
arrives. On a heavily loaded CI runner (e.g., shared infrastructure during
peak), OS scheduling could delay the writer thread beyond 50ms from its spawn
time, causing the second `read_nif_via_async_fd` to `await` indefinitely with
no data arriving. There is no test-level timeout guarding against an infinite
hang.

The `pty_master_to_slave_works` skip probe prevents the hang when the pty
subsystem is non-functional, but a delayed writer thread on a functional pty
would still hit this. Consider adding a `tokio::time::timeout` around the
second `read_nif_via_async_fd` with a generous deadline (e.g., 2s) to surface
a clear failure instead of a silent hang.

---

### F10 (nit) -- probe byte drain ignores read error; null byte could contaminate test read

`pty_master_to_slave_works` drains the probe `\x00` with:

```rust
let _ = rustix::io::read(slave.as_fd(), &mut buf);
```

If `read` fails (e.g., EINTR), the null byte remains in the pty buffer and
the subsequent test read (`read_nif_round_trips_through_pty`) may consume it
before the expected `b"hello"` bytes. Since POLLIN was confirmed to be set
before the drain attempt, a failure here would be extremely unusual. The test
would fail with a payload mismatch rather than hang. Low-risk nit.

---

## Summary

| # | Severity  | Area                        | Finding                                                  |
|---|-----------|-----------------------------|----------------------------------------------------------|
| F1 | important | GC trace ordering (sched)  | gc_minor_start false-negative when live_hint=Some(0) and heap pre-populated |
| F2 | nit       | IR lowering (NifStart)      | first_body_instruction_index has no function-end stop boundary |
| F3 | nit       | interp NifStartBifIntercept | x_regs[arity] accessed without bounds check              |
| F4 | nit       | dream_erl_smoke.rs          | "2\r"/"2\n" window pattern matches on any trailing `2`  |
| F5 | nit       | dream_erl_smoke.rs          | detached drain threads; final_buf may be stale in error msg |
| F6 | pass      | prim_file eisdir            | fstat approach is correct; no TOCTOU; cross-platform OK  |
| F7 | pass      | prim_tty tty_is_open        | atom dispatch matches OTP authority                      |
| F8 | pass      | GC trace ordering (common)  | start-before-end ordering correct for non-empty roots path |
| F9 | nit       | prim_tty pty read test      | writer thread sleep is a timing assumption; no hang guard |
| F10 | nit      | prim_tty pty probe          | probe byte drain ignores read error; null could contaminate |

**Totals**: 0 critical, 1 important, 0 pass/important, 7 nit.

**Highlight (F1)**: The `will_gc` predicate added in `1d8c6e53` can be false
even when GC will run, producing a `gc_minor_end` without a preceding
`gc_minor_start`. The edge condition is `gc_live_hint = Some(0)` with pre-
existing young-gen heap content from a prior slot. Trace-based GC pause
measurement would see asymmetric events in that case.
