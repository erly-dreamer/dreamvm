# Fresh-eyes v5 review -- findings

Date: 2026-06-06. Worktree branch:
`worktree-agent-ab420e9ff12e57346`, base SHA `a49a16b9`.

Scope: ~26 commits since fresh-eyes v4 (sweep landed v4 F2/F3/F4 file:copy
arms with Pid fallthrough + integer limit + shared helper, v4 F8
`where_is_file` archive scan, v4 F9 `set_primary_archive` loud-error
branch, v4 F11 BootExecutor wall-clock retry budget, v4 F13 decode_packet
`http` vs `http_bin` distinction, v4 F14 external_size compressed length,
v4 F15 iterative Cons Debug, the HO BIF tail-call ApplyFunCall frame
pop (mnesia create_table un-block), `put_record/6` stub for OTP-29
modules, MatchContext arms for `byte_size`/`bit_size`/`binary_to_list`,
io:setopts/getopts Pid io_server forwarding, io_reply mailbox dedup
in `send_with_token`, keyfind/keysearch/keymember non-tuple skip,
`system_info` time-key shape corrections + `cpu_topology`, `rand`
exsplus/normal_s/pdict `rand_seed` writes, `gen_tcp:connect/4`, the
expanded mnesia / file_io_server / inets probes, and the `-remsh`
passthrough doc).

Read-only review -- no source changed apart from this document. Findings
are sorted by severity within each section. Severity ladder: **critical**
(correctness bug observable on real OTP fixtures), **important** (latent
OTP-divergence or perf/wedge hazard reachable from production code),
**nit** (smell, documentation gap, low-impact divergence).

## Target 1 -- `rand` pdict `rand_seed` write integration

The `rand` BIFs now push deferred `(rand_seed, StateTuple)` pairs onto
`Process::pending_pdict_writes`; the interpreter is expected to drain
them into the real pdict after each successful process-BIF dispatch so
that `erlang:get(rand_seed)` reflects the post-call state (OTP's
`seed_put` contract). The vec lives at
`crates/dreamvm-process/src/process.rs:1207`. The drain is at
`crates/dreamvm-interp/src/lib.rs:8275-8284`, in the `op_call_ext`
process-BIF arm.

### F1 (important) -- `pending_pdict_writes` is only drained at one of six process-BIF dispatch sites

`crates/dreamvm-interp/src/lib.rs`. The drain block lives in
`op_call_ext` at line 8275 and runs only on the `BifReturn::Term`
success arm. Five other call sites dispatch through
`ctx.process_bif_table.dispatch(...)` and do **not** drain:

- `lib.rs:4010` (`apply_fun_call` reentry)
- `lib.rs:7642` (`op_call_ext_last` early arg-expansion path)
- `lib.rs:9085` (`op_call_ext_only` process-BIF fallback)
- `lib.rs:10346` (single-call BIF helper for arity-0 process BIFs)
- `lib.rs:11894` (`op_call_bif` / `op_call_bif1` family)
- `lib.rs:12147` (`op_apply`)
- `lib.rs:12449` (`op_apply_last`)

Concrete consequence: a tail-call to `rand:uniform/0` from a
gen_server handler (the common shape in OTP application code) goes
through `op_call_ext_only` or `op_apply_last`, updates
`Process::rand_state`, and pushes the `rand_seed` pdict write -- but
nothing drains it. The write sits in `pending_pdict_writes` until the
next BIF call that *does* go through `op_call_ext` and resolves to
`BifReturn::Term`. That call then drains the stale write into pdict
as if it had originated from the current BIF.

The blast radius:

- `erlang:get(rand_seed)` after a tail-call `rand:uniform/0` returns
  the previously-written value (or `undefined` if no prior call), not
  the post-call state. This breaks the OTP contract.
- Worse, when the drain eventually fires from an unrelated call_ext,
  the BIF that pushed the write may have failed, trapped, or been
  apply'd; the drain attributes the write to the wrong call site.
- A future BIF that pushes a write then raises (e.g., a validation
  failure after the push) leaves the write buffered to be drained by
  the next successful BIF -- silent pdict corruption.

Suggested fix: lift the drain into a small helper
`fn drain_pending_pdict_writes(&mut self, ctx: &mut ProcessBifCtx<'_>)`
on `Dispatcher` and call it from every site that dispatches through
`ctx.process_bif_table.dispatch(...)`, including the Trap and
ApplyFunCall arms (the writes apply post-call regardless of which
continuation kind fires). A defensive cleaner is to drain the vec at
the start of each BIF dispatch too -- any leftover writes from a
previous failed dispatch are stale and should be discarded.

### F2 (nit) -- a BIF that pushes a write then errors leaks the write into a later dispatch

Same site as F1. Currently the `rand` BIFs only push on the success
path (after the `rand_state` update lands), so the leak window is
unreachable. But the contract -- "the interp drains writes after each
successful process-BIF dispatch" -- silently delegates the
"errored-BIF leftover writes" cleanup to the next BIF's drain. Any
future BIF that pushes a write before validating the args, then
raises, will pollute the next pdict mutation.

Suggested fix: clear `pending_pdict_writes` at the start of each
process-BIF dispatch (or drain-and-discard on Err / Trap arms), so the
invariant "the vec only contains writes from the current call" holds.

## Target 2 -- MatchContext arms on `byte_size` / `bit_size` / `binary_to_list`

The arms at `crates/dreamvm-bif-erlang/src/stdlib.rs:2563-2580`
(`byte_size`), `:2604-2607` (`bit_size`), and `:3666-3686`
(`binary_to_list`) unblock the io:get_line Pid path through
file_io_server (the `<<$\n, T/binary>>` pattern in
`io_lib:collect_line_bin/4`).

### F3 (important) -- `erlang:byte_size/1` raises badarg on non-byte-aligned MatchContext; OTP rounds up

`crates/dreamvm-bif-erlang/src/stdlib.rs:2575-2580`. The arm:

```rust
Repr::MatchContext(ctx) => {
    let bits = ctx.bits_remaining();
    if bits % 8 != 0 {
        return Err(Exception::badarg_no_interner());
    }
    Ok(Term::from((bits / 8) as i64))
}
```

OTP's `byte_size_1` (`erts/emulator/beam/erl_bif_guard.c:376`) accepts
any bitstring and returns `NBYTES(size) = (size + 7) / 8` --
**rounds up**, never raises badarg. DREAM diverges for non-byte-aligned
match contexts (any pattern like `<<X:3, T/bitstring>>` produces one).

The triggering shape: any OTP code that matches a bit-width on the
head and computes `byte_size(Tail)` to count the remainder. Rare on
the boot path (which is what F3 unblocked) but reachable from any
binary-protocol consumer. CSV/TLV parsers in OTP idioms do this.

Suggested fix: drop the alignment check and return `(bits + 7) / 8`.
For `Repr::Binary` the bit count is `bytes.len() * 8` so the arm
naturally rounds to `bytes.len()`. A single uniform expression
mirrors OTP's NBYTES macro.

### F4 (nit) -- comment on `byte_size`'s MatchContext arm says "non-byte-aligned contexts are bitstrings and raise badarg per OTP semantics"

`crates/dreamvm-bif-erlang/src/stdlib.rs:2570-2573`. The comment
asserts OTP semantics that are wrong (see F3). After fixing F3, drop
the comment too.

## Target 3 -- `system_info` time keys + `cpu_topology`

The time-key shape corrections at
`crates/dreamvm-interp/src/dispatch/runtime_system_info.rs:280-410`
match OTP 29.0.1 native-time-unit observed values closely
(`start_time = -576460752000000000`, `end_time = 8646911283000000000`,
`time_offset = final` atom, `time_correction` platform-honest).

### F5 (important) -- `cpu_topology` reports a single core with N threads; OTP idiomatic shape is N cores with 1 thread each

`crates/dreamvm-interp/src/dispatch/runtime_system_info.rs:495-528`.
The construction is:

```rust
let mut threads = Nil;
for i in (0..logical_count).rev() {
    threads = cons({thread, {logical, i}}, threads);
}
let core_entry = {core, threads};
let core_list = cons(core_entry, Nil);
let processor = {processor, core_list};
let topo = cons(processor, Nil);
```

The doc-comment immediately above (line 506) claims "one
thread-per-core using `std::thread::available_parallelism()` as the
logical CPU count" -- but the code puts *all* logical CPUs as threads
inside *one* core. So an 8-core 16-thread system reports

```
[{processor, [{core, [{thread, {logical, 0}}, ..., {thread, {logical, 15}}]}]}]
```

instead of OTP's typical

```
[{processor, [{core, [{thread, {logical, 0}}]},
              {core, [{thread, {logical, 1}}]}, ...]}]
```

`erts_get_cpu_topology_term` (`erl_cpu_topology.c`) reflects the real
hardware topology -- e.g. on a hyperthreaded 8-core CPU it returns 8
cores with 2 threads each. Observer and scheduler-binding callers
parse this and compute thread-per-core counts; DREAM's shape inflates
core 0's thread count to the full logical-CPU count.

Suggested fix: invert the loop. Build one `{core, [{thread, {logical,
I}}]}` per logical CPU, wrap them in a single processor. Mirrors the
flat single-NUMA shape OTP emits when topology detection is unable to
distinguish cores from threads. Update the doc-comment to match.

### F6 (nit) -- `start_time` / `end_time` constants are hardcoded for nanosecond `ERTS_COMPILE_TIME_MONOTONIC_TIME_UNIT`; not portable across OTP builds

`crates/dreamvm-interp/src/dispatch/runtime_system_info.rs:317-339`.
The constants `-576_460_752_000_000_000` and `8_646_911_283_000_000_000`
are derived assuming `ERTS_COMPILE_TIME_MONOTONIC_TIME_UNIT = 1_000_000_000`
(nanosecond unit). OTP's `erl_time.h:303-322` shows that on ARCH_64
with a time unit of <= 10us, `ERTS_MONOTONIC_TIME_START_EXTERNAL = 0`;
the hardcoded values only hold for the >10us ns-resolution builds.
OTP 29 on most Linux/macOS x86_64 builds is ns-resolution, so the
values match in practice, but a build with `--enable-time-unit=us`
would diverge.

Suggested fix: defer until a real consumer (a benchmark or compat run
on a non-ns OTP build) drives the divergence. The hardcoded constants
are honest for the OTP 29 default and were the right pragmatic call
to land the time-key shape fix.

## Target 4 -- `decode_packet/3` `http` vs `http_bin`

The KNOWN_HTTP_METHODS (7 entries) and KNOWN_HTTP_HEADERS (52 entries)
tables at
`crates/dreamvm-bif-erlang/src/decode_packet.rs:286-353` match OTP's
`packet_parser.c:64-133` exactly. The known-header atom emission for
both `http_bin` and `http` forms matches OTP's `http_header_erl`.
`lookup_known_header` uses `eq_ignore_ascii_case`, which matches
OTP's normalise-to-Title-Case + exact-hash lookup for any input
casing.

### F7 (nit) -- module-level doc-comment says "32 entries in `http_hdr_strings[]`"; actual table has 52

`crates/dreamvm-bif-erlang/src/decode_packet.rs:60`:

```
//! Well-known header field names (the 32 entries in
//! `http_hdr_strings[]` at `packet_parser.c:64-122`) are also always
//! emitted as atoms;
```

`KNOWN_HTTP_HEADERS` at line 295 has 52 entries (`Cache-Control` ..
`Proxy-Connection`), matching OTP's full table. The "32" is a
stale-doc-comment hangover from an earlier draft.

Suggested fix: change "32" to "52" in the doc comment.

### F8 (nit) -- `oname` is emitted from the raw wire bytes, not the Title-Case normalised buffer

`crates/dreamvm-bif-erlang/src/decode_packet.rs:583` -- `header_name_terms`
returns `(bit, name_atom_or_string)` from `lookup_known_header`, and
the call site emits `oname_term = build_http_string(field, ...)` where
`field` is the raw wire bytes.

OTP's `http_header_erl` (`erl_bif_port.c:1380-1412`) passes
`(name_ptr, name_len)` for the normalised buffer and `(oname_ptr,
oname_len)` for the original wire bytes. The parser
(`packet_parser.c:820-855`) computes `name_buf` (Title-Case
normalised) for the hash lookup, but `oname_ptr` is `buf` -- the raw
bytes prior to any normalisation. So OTP and DREAM both emit raw
bytes for `oname`. Match.

Flagging this only because the comment in `header_name_terms` calls
the bytes "already-normalised" -- they're not; they're the raw wire
bytes. The function works correctly because OTP's oname is also raw
wire bytes.

Suggested fix: change the comment on `lookup_known_header` to say
"compares case-insensitively against the canonical table; the caller
emits oname from raw wire bytes (matching OTP's oname_ptr argument)."

## Target 5 -- `io:setopts/2` / `io:getopts/1` Pid io_server forwarding

`crates/dreamvm-bif-erlang/src/io_format.rs:546-624`
(`send_io_request_to_pid`). The shape mirrors the io_format Pid path:
mint a ref via `fresh_reply_ref`, send
`{io_request, Caller, Ref, Request}` via `deliver_send`, register a
slot in `io_reply_waiters`, monitor the io_pid, return
`BifReturn::Trap(future)` over `IoReplyPassthrough` (getopts) or
`IoReplyFuture` (setopts).

### F9 (nit) -- the `Err(_)` arm of `deliver_send` is silently treated as "ok"

`crates/dreamvm-bif-erlang/src/io_format.rs:579-589`. The call:

```rust
let delivered = table
    .deliver_send(caller.inner(), io_pid_term, msg, true)
    .ok()
    .and_then(|opt| opt)
    .is_some();
if !delivered {
    return Ok(BifReturn::Term(atom_ok()));
}
```

`deliver_send` returns `Result<Option<ErlPid>, SendError>`. The `.ok()`
folds `Err(SendError::...)` into `None`, which then short-circuits to
`Ok(atom_ok())`. So both "io_pid is dead" and "deliver_send returned
an error" (the latter is currently unreachable, but the contract is
fragile) collapse to the same observable -- the caller sees `ok` and
proceeds as if the io_request succeeded.

For `io:setopts` (`IoReplyFuture` returns `ok` unconditionally) this
is consistent: the caller cannot distinguish a delivered-but-ignored
io_request from an undelivered one. For `io:getopts`, returning
`ok` violates the caller's expectation of an opts-list. The caller
pattern-matches on the opts list and crashes.

Suggested fix: split the two arms. For undelivered: `ok` is consistent
for setopts but the wrong shape for getopts; return `{error,
terminated}` to mirror OTP's `io.erl:execute_request/3` DOWN
fallback. For SendError, surface as Err rather than silent ok.

### F10 (nit) -- io_reply_waiters slot registration happens after `deliver_send`; relies on single-scheduler ordering

`crates/dreamvm-bif-erlang/src/io_format.rs:592-598`. The order is:
deliver the io_request, then register the slot, then monitor. In
DREAM's single-scheduler design, the io_pid cannot process the
io_request until the current BIF returns, so the slot is in
`io_reply_waiters` before any `{io_reply, ...}` flows back. The
ordering is correct.

In a future multi-scheduler design, the io_pid could be picked up
between the deliver and the slot registration, and the reply could
land on the mailbox (because `io_reply_waiters` doesn't yet contain
the ref) instead of the slot. The trap would never resolve.

Suggested fix: register the slot *before* delivering the io_request.
The slot's existence in `io_reply_waiters` is harmless if the message
never arrives (the trap would wedge, but the scheduler's monitor-DOWN
handling would also fire). Pre-emptive cleanup of latent multi-scheduler
breakage.

## Target 6 -- io_reply mailbox dedup in `send_with_token`

`crates/dreamvm-process/src/table.rs:1234-1276`. The short-circuit
when an `{io_reply, Ref, Reply}` matches a `io_reply_waiters` slot:
fill the slot, return `true`, skip the mailbox push. Unmatched refs
fall through to the normal mailbox push.

### F11 (nit) -- the matched-io_reply path returns `true` for "delivered" without distinguishing slot fill from mailbox push

`crates/dreamvm-process/src/table.rs:1271-1274`. The return value
`true` is a "the message reached its destination" signal that gets
consumed by `deliver_send` for the `pending_wakeups.push` decision
and by callers like `send_with_token` for the wake bookkeeping.

Both arms (slot-fill and mailbox-push) return `true`, and both result
in a `pending_wakeups.push`. The slot-fill wake-up is the right thing
(the trap future is polled on the next scheduler iteration). But the
wake-up could in principle re-poll a process that has no pending
mailbox change. Cheap pessimistic wake; no correctness bug.

Flagging only as a smell. A `MailboxDeliveryOutcome::SlotFilled` /
`MailboxDeliveryOutcome::MailboxPushed` discriminator would let the
sched skip the wake for a no-op slot fill, but the savings are
unlikely to matter.

## Target 7 -- HO BIF tail-call frame pop (`ApplyFunCall` arm)

`crates/dreamvm-interp/src/lib.rs:9241-9270` (maps HO BIF tail-call)
and `:9379-9430` (ETS HO BIF tail-call). Both arms now pop the
caller's frame before raising `ApplyFunRequested`, restore
`y_top`/`cur_module` from the popped frame, and use the frame's
`return_ip` as `resume_ip`. This closes the mnesia `create_table`
double-execution bug.

### F12 (nit) -- the duplicate four-arm pop logic in maps HO BIF and ETS HO BIF tail-call paths

Same range, both sites. The two `match self.process.call_stack.pop()`
blocks are byte-identical: `Some(frame) if APPLY_FUN_RETURN_SENTINEL`,
`Some(frame)`, `None`. ~30 lines duplicated. The shape is small enough
that the "3 lines > premature abstraction" rule applies, but a
`fn tail_call_pop_for_apply_fun(&mut self, closure_entry_ip: usize,
cont: ...) -> InterpError` helper would deduplicate cleanly and avoid
any future drift between the two sites.

Suggested fix: extract the helper. Both sites become two lines
(closure_entry_ip + return Err(helper)).

## Target 8 -- spot-check other landings

### F13 (nit) -- `put_record/6` stub evaluates `src` for register-read errors before raising badrecord

`crates/dreamvm-interp/src/lib.rs:10620-10629`. The stub:

```rust
let id_term = eval_operand(id, self.process)?;
// Evaluate src so that any register-read errors surface before we raise.
let _ = eval_operand(src, self.process)?;
let exc = dreamvm_error::Exception::badrecord_no_interner(id_term);
Err(InterpError::Exception(exc))
```

The "evaluate src for register-read errors" pattern is unconventional:
a register-read error here would mean a bytecode-validator bug, not
a user-visible failure mode. Raising badrecord regardless is the
right shape; the eval_operand call adds noise and complexity to a
stub that is "unreachable in well-compiled OTP-29 code."

Suggested fix: drop the `let _ = eval_operand(src, self.process)?;`
line. If a bytecode-validator bug ever surfaces a register-read
failure here, the bug is the bytecode, not the stub.

### F14 (nit) -- `CodePath::where_is_file` re-opens the zip per ebin dir + once for `enumerate_archive_ebin_dirs`

`crates/dreamvm-code-server/src/code_path.rs:404-422`. The fix calls
`self.enumerate_archive_ebin_dirs()` (one zip open) then loops over
the returned dirs calling `read_entry_from_zip` (one zip open per
dir). For a 7 MB rebar3 archive with ~10 ebin dirs, that's 11
`zip::ZipArchive::new` calls per `where_is_file` invocation.

Carry-over from v4 F10 (already noted as a perf-sweep candidate).

Suggested fix: same as v4 F10 -- cache `ebin_dirs` on the `CodePath`
once. And consider caching a per-ebin-dir file-set so the inner
`read_entry_from_zip` is also a hash hit, not a full zip reparse.

### F15 (nit) -- `inets_probe` bumps `apply_slot_budget` to 100M with an arbitrary "5-10% of C BEAM" debug-mode performance claim

`crates/dreamvm/tests/inets_probe.rs:221-227`. The comment:

> The default 1M slot budget is insufficient for the full gen_server
> message-passing chain ... 100M is generous but correct: the probe
> completes in < 1s on C BEAM; DREAM runs at ~5-10% of C BEAM speed
> in debug mode, so ~10-20x slots is reasonable.

The 5-10% figure is not supported by criterion numbers in
`dreamvm-bench`. The 100x slot bump is real (1M -> 100M) but the
budget metric doesn't measure wall-clock proportionally to C BEAM;
slot count tracks BIF dispatches, which DREAM's tracing decisions
don't currently correlate with on-the-wire wall-clock parity.

Suggested fix: re-word as "the inets probe exercises a deep
gen_server message-passing chain that exceeds the default budget;
empirically a 100M cap completes well under one minute on this
hardware. The default 1M is intentionally tight to surface boot-time
regressions." Drop the unsubstantiated speed claim. If a real perf
measurement lands, cite the bench result.

## Summary

Total: 15 findings (0 critical, 3 important, 12 nit).

Important: F1 (`pending_pdict_writes` is drained at only one of seven
process-BIF dispatch sites; tail-called or applied `rand:uniform/0`
silently fails to update the pdict and the buffered write leaks into
the next call_ext), F3 (`erlang:byte_size/1` on a non-byte-aligned
MatchContext raises badarg; OTP rounds up via NBYTES), F5
(`cpu_topology` reports a single core with N threads; OTP idiomatic
shape and the in-file doc-comment both say "one thread per core").

Nit: F2 (pdict-writes leak when a BIF pushes then errors -- currently
unreachable but the invariant is fragile), F4 (stale doc-comment on
byte_size says "raises badarg per OTP" -- wrong, see F3), F6
(start_time/end_time constants assume ns time unit; not portable to
non-default OTP builds), F7 (decode_packet doc says "32 entries" but
table has 52), F8 (decode_packet `oname` source comment mislabels
raw bytes as "already-normalised"), F9 (io:setopts/getopts collapses
SendError + undelivered to a silent `ok`; getopts caller expects opts
list), F10 (slot registration happens after deliver_send; single-
scheduler ordering masks a multi-scheduler hazard), F11 (matched
io_reply path returns plain `true`; loses a free wake-skip), F12
(duplicate four-arm pop logic in maps HO BIF and ETS HO BIF tail-call
arms), F13 (put_record stub evaluates `src` for register-read errors;
unreachable noise), F14 (where_is_file re-opens zip per ebin dir;
carry-over from v4 F10), F15 (inets_probe budget bump justified by
unsupported "5-10% of C BEAM" claim).

Critical: none. The HO BIF tail-call frame pop, the MatchContext arms
on the size BIFs, the http vs http_bin distinction, the io_reply
mailbox dedup, and the file:copy Pid fallthrough all hit clean. The
remaining hot spot is F1 (the pdict drain integration); F3 and F5 are
real divergences that should land before any consumer surfaces them.
Acceptance suite green at SHA `66f79258`.
