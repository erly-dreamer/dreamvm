# KA-3 / KA-4: native erly file device `get_until` + sole file front door

Status note (currentness): KA-3 has SHIPPED. The `request_apply`
primitive, `HostOp::ApplyMfa`, the `get_until` device state machine, and
the transient-applier trampoline are integrated; `file:consult/1`,
`file:path_consult/2`, and `dets` are served on every path through the
native host (proof in
`crates/dreamvm/tests/native_consult_get_until_probe.rs`). KA-4 (the
sole file front door, retiring `dispatch_file_bif` and OTP's
`file_server` boot child) was DESCOPED to the v0.7 performance milestone:
the dual path works and is differentially tested, and retiring it is
deferred behind a measured perf before/after. The implementation plans
below remain the design authority for both halves; read the KA-3
sections as landed and the KA-4 sections as v0.7-deferred.

Original design status: DESIGNED 2026-06-26. Tracks the K-B Chain-A
remainder. Authority for the implementation sequence below.

## Problem

OTP's `file_io_server` serves io_requests for opened files. erly's
pure-Rust file device (`erly/crates/erly-file-host-core/src/device.rs`,
`io_request/2` around line 310) implements `get_line`, `get_chars`,
`put_chars`, `setopts`, `getopts`, `position`, `close`, `requests`, but
NOT `{get_until, Enc, Prompt, Mod, Func, Xtra}` (and the bc 4-tuple).
Unknown requests hit the catch-all and return `{error, {request, _}}`,
which `io:read/2` reads as a hard error. So `file:consult/1`,
`file:path_consult/2`, and `dets` work on DREAM ONLY through the
kernel-boot real-OTP `file_io_server.beam` (a BEAM process), never
through the bare-VM native erly host.

- KA-3: give the native device `get_until`.
- KA-4 (depends on KA-3, HIGH risk): make the native host the SOLE file
  front door; retire OTP's `file_server` boot child + the interp's
  `dispatch_file_bif` whole-file intercept.

`io:read` drives exactly `request(Io, {get_until, unicode, Prompt,
erl_scan, tokens, [1]})` (`otp/lib/stdlib/src/io.erl:709`). Mod=`erl_scan`,
Func=`tokens`; real loaded BEAM Erlang, arbitrary and user-supplyable.

## The crux: there is no apply-MFA-from-host seam anywhere

`get_until` repeatedly reads a chunk and applies `Mod:Func(Cont, Data,
Enc, Xtra)` until it returns `{stop, Result, Buf}` (vs a continuation).
The applied function is arbitrary BEAM code; it cannot be special-cased
in Rust.

- erly host-core is sans-io: side effects sit behind the `NodeSubstrate`
  trait (`erly/crates/erly-node-substrate/src/substrate.rs`); the device
  never reaches back to the substrate. No suspend/await pattern exists in
  `erly-io-host-core` either; the primitive is genuinely new.
- The existing "MFA" handling is NOT a general apply: io host's
  `decode_put_chars_mfa` (`erly-io-host-core/src/protocol.rs:215-254`)
  only handles `{put_chars, Enc, io_lib, format|fwrite|write, As}` via a
  pure-Rust reimpl of those three io_lib fns. It cannot evaluate
  `erl_scan:tokens`.
- DREAM serves the device OFF the scheduler on a tokio task with no VM
  (`dreamvm-host-runtime/src/file_host.rs`, `FileDeviceDriver::drive`);
  it cannot run BEAM bytecode and block-on-scheduler is forbidden (ADR
  0012 amendment).

## OTP loop reference (`file_io_server.erl:362-678`)

`get_chars(io_lib, get_until, {Mod,Func,Xtra}, Enc, State)` loop: (1) read
a `read_size` chunk or `eof`; (2) encoding-convert (pure: binary_to_list
for latin1; `unicode:characters_to_list/binary` leaving an incomplete
trailing remainder `NewBuff`); (3) `catch Mod:Func(S0, Data1, Enc, Xtra)`;
(4) `{stop, Result, Buf}` -> reply Result VERBATIM + save Buf;
`{'EXIT', R}` -> close + `{error, err_func}` (`err_func(io_lib, get_until,
{_,F,_}) -> F`, line 699); else continuation `S1` -> read next chunk,
re-apply. Only step 3 needs the VM.

## Chosen mechanism: VM-apply trampoline

Lift ONLY the single `catch Mod:Func(...)` to the VM via a new async
`NodeSubstrate` primitive. The device suspends its loop state; the DREAM
substrate runs the apply in a transient BEAM process under `catch` and
feeds the result back to resume the device. 1:1 with OTP's loop; keeps
erly sans-io (apply behind the trait), file IO in the device (plain
`std::fs::File` reads), only the BEAM apply on the VM.

Rejected:
- Reimplement the tokenizer in Rust; this forks `erl_scan`/`io_lib:get_until`
  (no-fork / erly-boundary / BEAM-compat) AND is incomplete by
  construction (Mod:Func is user-supplied).
- Reuse the put_chars-MFA seam; it is a hardcoded pure-Rust reimpl of
  three io_lib fns, not a VM apply; collapses to the tokenizer fork.
- Caller-side run loop (intercept io:request); the leftover `Buf` must
  persist in the DEVICE across consecutive `io:read` calls; caller-side
  needs a new "unget" request of equal complexity plus fragile message
  interception.
- Partial front door (keep real `file_io_server.beam` for opened-file IO):
  REJECTED as primary; KEPT as a documented, honestly-recorded
  fallback ONLY if the trampoline cannot go repeatably green under +S N
  (then KA-4 is explicitly descoped, never silently shipped).

## KA-3 implementation plan (erly first)

New primitive (fire-and-forget), in the `NodeSubstrate` trait so host-core
stays pure/mock-testable:

```
fn request_apply(&mut self, device: Pid, token: u64, module: Atom,
                 function: Atom, args: Vec<Term>) -> Result<(), Error>;
```

Contract: evaluate `catch module:function(args)` on the VM; re-deliver the
outcome to `device` as an `ApplyResult { token, result }` event (value, or
`{'EXIT', Reason}` on raise, mirroring OTP `catch`); never blocks.

Device state machine (`device.rs`):
- Add `get_until` arms to `io_request` (5-tuple + bc 4-tuple; default
  `Enc = latin1` per `file_io_server.erl:395-396`).
- New outcome so a request can yield: `enum DeviceOutcome {
  Reply(DeviceAction), Apply(ApplyRequest) }`; existing paths wrap
  `Reply`.
- `GetUntilState` stored in the host `DeviceEntry` keyed by `token`:
  `out_enc, read_mode, xtra:{Mod,Func,Xtra}, new_buff, to, reply_as`.
  First apply reads the first chunk, encoding-converts (reuse existing
  `char_prefix_len`/`utf8_seq_len`/`cast`), emits `Apply` with
  `io_lib:get_until, args=[start, Data1, Enc, Xtra]`.
- `resume_get_until(token, result) -> DeviceOutcome`: `{stop, Result,
  Buf}` -> save Buf, `Reply { Result verbatim }`; `{'EXIT', R}` -> `Reply
  { {error, Func}, stop=true }` (pragmatic v0.6: emit OTP's own catch-all
  `{error, err_func}`; the location-precise invalid-unicode variant needs
  `erl_scan:continuation_location` (a VM call) and is a filed follow-on,
  not a consult/dets correctness gate); else `S1` -> read next chunk,
  convert, emit `Apply` with `[S1, Data1, Enc, Xtra]`; on EOF apply with
  `Data1 = eof`. Port the latin1-vs-unicode `Data1`/`NewBuff` split in
  pure Rust.

erly tests (failing-first), with a mock substrate that resolves applies
inline: (1) get_until over a multi-line temp file returns each form's
Result + correct leftover Buf; EOF -> `eof`; raising Mod:Func ->
`{error, Func}` + close (prove RED via the pre-change `{error, {request,
_}}`); (2) a form straddling the `READ_SIZE_LIST` (128-byte) boundary
needs >= 2 applies; (3) a UTF-8 multibyte sequence split across the
boundary preserves `new_buff`. Push erly (slot-N, green in erly), bump the
dreamvm path-dep BEFORE any DREAM consumption (erly-boundary: DREAM may
not reference `request_apply` before it exists).

DREAM consumption (after erly push): `DreamSubstrateTx::request_apply` ->
`HostOp::ApplyMfa { device_pid, token, module, function, args }`. The
scheduler HostOp drain spawns a transient BEAM process evaluating `catch
module:function(args)` (always yields a term) and sends `{'$file_io_
apply_result', token, Result}` to `device_pid`; the existing
device-mailbox bridge routes it through `handle_device_event` ->
`resume_get_until`. `io_lib:get_until`/`erl_scan:tokens` are pure (no
sends/receives) so each apply runs to completion in one slice and never
blocks; one outstanding apply per device (the caller blocks). Proof:
`file:consult/1` + `path_consult/2` + `net_adm:host_file`
(`dreamvm/tests/net_adm_host_file_probe.rs`) byte-identical to OTP-29 on
the explicitly-installed native host.

A synchronous reentrant pure-MFA evaluator would let DREAM call inline and
skip the spawn, but none exists today (`apply_fun_inner` is closure-entry,
not a standalone evaluator). The transient process is correct and
consult/dets are not hot paths; the inline evaluator is a later
optimization.

## KA-4 implementation plan (sole front door, HIGH risk)

Two reversible sub-flips, each behind `file_diff_oracle`, kept as separate
bisectable commits:

- KA-4a: flip the device front door to native; make `file:open` route to
  the native device on every path; retire OTP's `kernel_sup` `file_server`
  double-register (make `install_native_file_server_2`,
  `daemon_cmd/hosts.rs`, unconditional and suppress/precede the beam
  `file_server` child). No-collide guard: a boot-readiness anchor
  asserting post-boot `whereis(file_server_2)` is the native supervisor
  pid and opened-file pids resolve to native device pids.
- KA-4b: retire `dispatch_file_bif` (`dreamvm-interp/src/lib.rs:3503-3722`,
  `try_intercept_file` around `:12071/:12195`) so read_file/write_file/
  copy/stat/dir route through `FileHost::handle_event` instead of the
  prim_file fast path. BEFORE deleting the fast path, audit
  `dispatch_file_bif`'s arm list against `FileHost::handle_event` coverage
  and close gaps in KA-4a (no partial-intercept undef regression; the
  K-C lesson). If the round-trip is materially slower at the v0.6
  perceptible-latency bar, narrow KA-4b to keep a prim_file fast path for
  whole-file ops while still retiring the DEVICE double-register (decide on
  the measured number).

Regression gate (mandatory for EACH of KA-4a/KA-4b, not just new tests):
`file_diff_oracle`; the profiling call-count diffs
`dream_eprof_lifecycle/call_counts`, `cprof_call_counts`,
`call_time_count_shape` (the KA-1 trap; any movement is a blocker);
logger `dream_logger_surface/runtime/formatter` +
`dream_logger_handler_runtime_diff`; `dream_profiler_trace_diff` (discount
only its known ~10% empty-escript flake); `rpc_erpc_surface_diff` + the
distribution suites (the K-C reroute trap); `dream_sasl_report_supervised_
diff`; `net_adm_host_file_probe` + `file_io_server_probe`; full `cargo test
--workspace --no-fail-fast`; an `+S 4` run of the consult/read path; and a
perf before/after on read_file/write_file tight loops at the v0.6 bar.

## Risk register

- KA-1 repeat (profiling call-count drift): the gen_server round-trip adds
  calls. Mitigation: call-count diffs in the gate; movement = blocker.
- K-C repeat (output reroute / partial-intercept undef): the native host
  must serve the FULL whole-file surface BEFORE KA-4b deletes the fast
  path (audit in KA-4a); KA-4a must not change default output routing.
- Error-shape fidelity: prim_file vs native `{error, Posix}` ->
  file_diff_oracle + targeted eacces/enoent/eisdir fixtures.
- Transient-applier exception: evaluate under `catch` (always sends a
  result); test a raising Mod:Func -> `{error, Func}` + close + no hang.
- Mailbox ordering: one outstanding get_until per device; apply-results go
  to the device pid, the single io_reply to the caller at `{stop,...}`,
  OTP-identical. Test two devices in flight for no token cross-talk.
- N=CPU cross-scheduler (K-A): applier and device pid may be on different
  schedulers; both the `'$file_io_apply_result'` and io_reply sends ride
  the closed chunk-5d `route_send` seam. The `+S 4` consult run is in the
  gate.
- `daemon_cmd/` chokepoint: sequence KA-4 edits serially vs other
  keystone lanes; do not parallelize with C-lane host installs.

## Dispatch sequence

1. Lane E1 (erly slot-N), KA-3 primitive + device, SOLO, FIRST. Build
   `request_apply`, `DeviceOutcome`/`GetUntilState`, failing-first erly
   tests. Green in erly, push erly, bump dreamvm. Blocking.
2. Lane D1 (dreamvm), KA-3 consumption, after E1 push. `HostOp::ApplyMfa`
   + transient applier + resume wiring + consult/path_consult/net_adm
   proof on the explicitly-installed native host. Low blast radius (real
   beam still default front door).
3. Lane D2 (dreamvm), KA-4a, after D1. Flip device front door to native;
   boot-readiness anchor; FULL gate. SOLO on the `daemon_cmd/` tree.
4. Lane D3 (dreamvm), KA-4b, after D2 green. Retire (or narrow)
   `dispatch_file_bif`; FULL gate + perf before/after. SOLO.

D2/D3 are single-lane, sequential, non-parallel (boot path + shared
`daemon_cmd/` chokepoint). KA-3 (E1 -> D1) may run parallel to unrelated
K-A residuals / K-C C-lane installs; KA-4 may not. If D1's trampoline is
not repeatably green under +S N, fall back to the partial front door
explicitly (keep `file:open` on the real `file_io_server.beam` for
opened-file IO; document KA-4 descoped; do NOT retire `dispatch_file_bif`'s
device fallthrough).
