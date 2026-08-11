# Upstream footguns

OTP and ecosystem-dependency behaviors that bit us, how we mitigated
them in code or docs, and what to audit when adding new functionality
that touches the same surface.

This is an *inward-facing* audit checklist (distinct from
`docs/upstream-issues.md`, which tracks what we'd file with upstream).
Read it before writing new code that brushes against trace events,
file formats, match specs, ETF shapes, or anything else that has a
historical "this surprised us" entry.

## How to use this doc

- **When adding a new crate or extending an existing one** in any
  domain listed here, scan that domain's section. Each entry asks a
  one-line audit question: are you handling this in the new code?
- **When investigating an unexpected behavior**, search this doc
  first -- a related footgun may already have a documented mitigation.
- **When you hit a new footgun**, add an entry. Brief is good; rot is
  worse than gaps.

Each entry: title, audit question, what bit us, where the mitigation
lives in our code (or "N/A: documented only").

Some entries also carry a **Real upstream bug?** line: `No -- <reason>`
when the behaviour is by-design / documented / harmless, or
`Yes -- recorded in docs/upstream-issues.md` when it is a genuine
defect. We record candidates there; filing with the project is a
maintainer action, never an agent one.

---

## Trace events and tracing

### `eprof:analyze/2` and `fprof:profile/1` hang when the `rpc:call` `Gleader` slot points at a dead process

- **Audit:** are you about to invoke `eprof:analyze` or `fprof:profile`
  over RPC? Does your RPC envelope's `Gleader` slot
  (`{call, M, F, A, Gleader}` at `rpc.erl:173`) point at a real,
  responsive local io server, or at a synthesised pid with no real
  process backing it?
- **What bit us (mechanism, verified 2026-05-20 via two-node OTP 28.3
  reproducer):** the originally-suspected `-noshell` / `user_drv`
  angle was wrong; this hang has nothing to do with how the peer node
  was booted. The real mechanism is **group-leader inheritance from
  the `rpc:call` worker into anything it spawns or anything that
  captures `group_leader()`**:
    1. `rpc.erl:176` (rex's `handle_call({call, ...}, ...)`) sets the
       worker's group leader to the request's `Gleader` slot via
       `set_group_leader/1`.
    2. When `erly-rpc::Rpc::call` defaults that slot to the
       synthesised `self_pid` (a pid with no real local process), the
       worker's GL becomes a dead pid.
    3. **eprof path:** the worker calls `eprof:start/0`, which spawns
       the eprof gen_server (`gen_server:start({local, eprof}, ...)`).
       Erlang's standard `spawn`-GL-inheritance rule means the
       gen_server inherits the worker's GL. The gen_server outlives
       the worker. Later, `eprof:analyze/2` runs `print_bp_mfa`
       (`eprof.erl:761-777`); per-row `format/3` calls **two**
       `io:format` -- one to the user-supplied `Fd` (the log file)
       and one with no explicit `Fd` (`eprof.erl:791`). The second
       resolves `Fd` via the gen_server's own `group_leader()` =
       dead self_pid, sends `{io_request, ...}` to it, and waits
       forever for `{io_reply, _, ok}`.
    4. **fprof path:** `fprof:profile/N` and `analyse/N` capture the
       *calling process's* `group_leader()` at request-build time
       (`fprof.erl:1084`, `1102`, `1259`) and store it on the
       `#profile{}` / `#analyse{}` records. The calling process is
       the rex worker, so fprof captures the worker's GL = dead
       self_pid. Subsequent
       `io:format(GroupLeader, "Processing data...~n", [])` at
       `fprof.erl:3148` and similar calls block on the same dead pid.
  Empirically: writing to a working peer GL completes in
  milliseconds; writing to a dead pid blocks until the RPC envelope
  timeout fires (~30s+ -> `RpcTimeout`).
- **Why `erpc:call` doesn't hit this:** erpc spawns the worker on
  the peer via `spawn`/`spawn_request`, which inherits the peer's
  default GL (the peer-side `user` group process). The peer's
  `user` is alive and responds to `put_chars` requests, so eprof's
  gen_server (spawned through that worker) inherits a responsive GL
  and `io:format/2` returns promptly. Standard `rpc:call/4` works
  for the same reason on real BEAM callers: the caller's
  `group_leader()` is a real local io server.
- **Mitigation (shipped):** `erly-rpc` now supports an optional
  default `Gleader` via `Rpc::set_default_gleader(Some(Pid))`. The
  live wrappers (`erly-eprof-blocking`, `erly-fprof-blocking`) call
  `erlang:whereis(user)` once at `connect` time and feed the
  resulting pid into `set_default_gleader`, so every subsequent
  `Rpc::call` / `Rpc::block_call` carries the peer's real `user` pid
  in its `Gleader` slot. This makes erly-rpc behave like `erpc:call`
  semantically. The previously-`#[ignore]`'d eprof and fprof realotp
  tests now run and pass; the workaround is verified against OTP
  28.3 in both single-node and two-node configurations.
- **Footgun for new live-wrapper authors:** if you write a phase-9.5
  live wrapper whose RPC target captures or inherits `group_leader()`,
  you need the same `bootstrap_default_gleader` step in your
  `connect`. See `EprofClient::bootstrap_default_gleader` for the
  canonical idiom.
- **Real upstream bug?** No -- this is by-design OTP behaviour
  (`set_group_leader` is the documented contract of `rpc:call`'s
  `Gleader` slot, and `spawn`-GL-inheritance is canonical Erlang
  semantics). The footgun is the synthesised-self_pid default in
  erly-rpc, not anything OTP could change.

### The `rpc:call` `Gleader` slot accepts only a pid, `{send_stdout_to_caller,_}`, or `user` -- a wrong value crashes the worker but a `badrpc` reply still comes back

- **Audit:** are you hand-building a `{call, M, F, A, Gleader}` envelope to
  `rex` (rather than going through `erly-rpc`)? Is the `Gleader` slot one of
  the three values `rpc.erl`'s `set_group_leader/1` actually matches?
- **What bit us (verified against `lib/kernel/src/rpc.erl`, OTP 28.3):**
  `erly-erldist-blocking`'s `health_check` probe hand-built
  `{call, erlang, node, [], none}`. `rex`'s `handle_call({call, ...})` spawns
  a worker that first runs `set_group_leader(Gleader)`, and that function has
  exactly three clauses: `is_pid(GL)`, `{send_stdout_to_caller, _}`, and the
  atom `user`. Any other value (`none`, an arbitrary atom, a tuple) is a
  `function_clause` that crashes the spawned worker **before** the target MFA
  runs. The insidious part: rex `spawn_monitor`s the worker, so the crash
  becomes a `{badrpc, {'EXIT', ...}}` reply delivered to the caller's
  alias/ref. Code that accepts "any inbound reply" as success (the probe did)
  sees a reply and concludes the call worked -- while leaving a
  `function_clause` ERROR REPORT on the peer for every single call and never
  actually executing the requested MFA.
- **Mitigation (shipped):** use the atom `user` for the `Gleader` slot when
  you want a clean call with no IO routed back -- it is OTP's documented
  "no IO wanted" choice (hidden C nodes use it) and falls back to
  `proxy_user/0` when `user` is unregistered. See
  `crates/erly-erldist-blocking/src/driver.rs::health_check`. If you DO want
  IO routed to a real process, pass that pid (and see the dead-pid footgun
  above). `erly-rpc` consumers are insulated: `Rpc` only ever puts a pid or
  the bootstrapped `user` pid in the slot, never a bare atom like `none`.
- **Real upstream bug?** No -- `set_group_leader/1`'s narrow contract is
  by-design. The genuinely surprising part worth recording is that a wrong
  value does not surface as a clean call error: the worker-crash-to-`badrpc`
  path means a malformed `Gleader` looks like a working call to any caller
  that does not inspect the reply body.

### Synthesised `self_pid` + peer monitor: auto-reply `MONITOR_P_EXIT/noproc`, do not assume the wire signal arrives

- **Audit:** are you running an RPC over a connection where the local
  side claims a synthesised `self_pid` (no real Erlang process backing
  it)? Are you doing anything with the `Gleader` slot of an
  `rpc:call` envelope that could result in the peer sending it
  `io_request`, monitoring it, linking to it, or sending it a regular
  message expecting a reply?
- **What bit us:** when `erly_rpc::Rpc::call` lands on the peer's
  `rex` gen_server, OTP sets the worker's `group_leader` to the
  `Gleader` slot (`rpc.erl:173-200`); we default that to our
  synthesised `self_pid` so the worker has *something* to point at.
  Any subsequent peer-side `io:format(Gleader, ...)` calls
  `io.erl:1664-1685 execute_request`, which begins with
  `Mref = erlang:monitor(process, OurFakePid)` and *then* sends
  `{io_request, From, Mref, ...}` to our pid. The receive that
  follows waits for either `{io_reply, Mref, _}` or
  `{'DOWN', Mref, _, _, _}`. Two delivery shapes have been observed:
  (a) the peer emits `DOP_MONITOR_P` on the wire (the
  documented case in `erts/emulator/beam/dist.c:2340-2411`), and
  expects us to reply `DOP_MONITOR_P_EXIT { reason: noproc }`
  immediately because there's no real local process; or (b) the
  peer's ERTS synthesises the `'DOWN'` locally and skips the wire
  signal entirely -- empirically observed on OTP 28 when the
  monitor's target is an external pid the runtime considers stale
  (`bif.c:802-816` / `833-840`). Either way the `execute_request`
  returns `{error, terminated}` to the calling code. We were
  initially missing (a): the state machine surfaced the inbound
  `MONITOR_P` as a `DistEvent` and dropped it silently, so on a peer
  that took path (a) the io round trip would hang forever waiting for
  the `'DOWN'` we never sent. The remote function's *subsequent*
  `io:format/2` (no explicit Fd) writes to whatever GL the peer-side
  process has at that point -- which for code spawned by the rex
  worker is the worker's GL = the `Gleader` slot we sent. With the
  default of synthesised `self_pid` that's a dead pid and `io:format`
  blocks; the eprof/fprof entry above documents that hang. The fix
  (default `Gleader` = peer-side `user` pid) is orthogonal to this
  MONITOR_P auto-reply.
- **Mitigation:** `erly_rpc::Rpc::on_event` matches
  `DistMessage::MonitorP { to: MonitorTarget::Pid(target), .. }` when
  `target == self_pid` and enqueues a `MONITOR_P_EXIT { from:
  self_pid, to: monitorer, ref_: mref, reason: noproc }` onto an
  outbound queue. Driver loops drain via `Rpc::take_outbound` after
  every `on_event` batch and feed each message to the adapter's
  `send`. Wire shape verified against `dist.c:2407
  erts_dsig_send_m_exit(&ctx, watcher, watched, ref, am_noproc)` and
  the `MonitorPExit` encoder at
  `erly-erldist::connection.rs:1228-1244`. Unit pin:
  `erly-rpc::monitor_p_targeting_self_pid_enqueues_monitor_p_exit_noproc`.
- **Real upstream bug?** No -- the runtime behaviour is documented and
  correct. The footgun is on our side: assuming the peer's monitor
  has no consequence for a sans-io tier that exposes a pid identity
  on the wire.

### `link` / `unlink` tag fires for both pid-target and port-target; tracee type is a second discriminator

- **Audit:** when handling `link` / `unlink` / `getting_linked` / `getting_unlinked`
  trace events on a pid-tracee, are you matching on the target term type (pid vs
  port) and routing to the correct typed variant?
- **What bit us:** `erlang:link/1` accepts both pids AND ports.  When a traced PID
  calls `link(Port)`, ERTS calls `trace_proc(c_p, ..., am_link, other)` where
  `other` is the port (`bif.c:142-144`).  The same `link` tag fires; only the
  target term shape (`Pid` vs `Port`) discriminates direction.  A parser that calls
  `term_to_pid` unconditionally on the target will fail on a port-shaped value with
  a misleading decode error, not an `UnknownTraceTag`.
- **Mitigation:** `erly-trace-events` dispatches link/unlink/getting_linked/
  getting_unlinked on two axes: (1) tracee type (pid-context vs port-context)
  and (2) target term type (pid vs port) within the pid-context branch.  The four
  new variants `LinkPort`, `UnlinkPort`, `GettingLinkedPort`, `GettingUnlinkedPort`
  cover the pid-tracee/port-target combination; the existing `Link` / `Unlink` /
  `GettingLinked` / `GettingUnlinked` cover pid-tracee/pid-target; `PortLink` etc.
  cover port-tracee/pid-target (ports never link to other ports).
- **Real upstream bug?** No -- OTP docs for `erlang:link/1` do document that ports are
  accepted; the surprise is that the same trace tag fires and that naively dispatching
  on the tag alone loses the target type.

### Receive trace events fire for the after-N timeout-branch

- **Audit:** when emitting / consuming `'receive'` trace events, are
  you classifying via `erly_trace_events::ReceiveMessage` (typed
  enum) instead of pattern-matching on the raw `Term`?
- **What bit us:** ERTS emits `{trace, Pid, 'receive', timeout}` for
  both real consumption of the literal `timeout` atom AND the
  `receive ... after N -> ... end` timeout-branch. Structurally
  identical at the wire layer. Long-standing OTP behavior since
  OTP 21.0.
- **Mitigation:** `erly-trace-events::ReceiveMessage` enum
  (`Consumed` / `TimeoutBranch` / `UndiscriminatedTimeoutAtom`).
  `erly-trace-blocking` installs a bind-Node match spec
  (`[{['$1','_','_'],[],[{message,'$1'}]}]`) at trace-flag-enable
  time so the decoder can classify on
  `Node == clock_service AND Msg == atom("timeout")`.
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`
  (status `noted`; OTP doc clarification).

### Receive match-spec head is `[Node, Sender, Msg]`, not the obvious shapes

- **Audit:** writing a new receive match spec? Confirm head shape and
  that you're binding the right element.
- **What bit us:** Receive match specs match `[Node, Sender, Msg]`
  per `dbg.erl:602`. When `from` is an atom (e.g. `am_clock_service`),
  ERTS sets `args[0] = atom`, `args[1] = undefined`. So binding
  `Sender` to discriminate timeout-branch is wrong (`undefined` fires
  for ALL ERTS-internal-source messages, not just timeouts). Bind
  `Node` instead.
- **Mitigation:** documented in the `erly-trace-blocking` match-spec
  recipe and in `crates/erly-trace-blocking/src/recipe.rs`.

### `am_clock_service` has TWO source paths, not one

- **Audit:** if you condition on `Node == clock_service` for receive
  events, also condition on `Msg == atom("timeout")`.
- **What bit us:** ERTS calls `trace_receive(c_p, am_clock_service,
  ...)` from two places: (1) `msg_instrs.tab:276` for the after-N
  timeout (msg = `timeout`), (2)
  `erl_proc_sig_queue.c:2497` (`erts_proc_sig_send_monitor_time_offset_msg`)
  for `monitor(time_offset, clock_service)` notifications (msg =
  `{'CHANGE', Ref, time_offset, ..., NewOffset}`). The AND-Msg
  condition is required to discriminate.
- **Mitigation:** `erly-trace-events::parse.rs` decoder uses both
  conditions.

### `cprof:pause/0`'s "same as `start/*` would have returned" is not a guarantee

- **Audit:** are you comparing two cprof matched-function counts taken
  at different moments, or asserting one against a fixed number? Both
  are only stable if nothing loaded code in between, which on a live
  node is not something you control.
- **What bit us:** `cprof:pause/1`'s docs say the return is "the same
  as `start/*` would have returned", and an `erly-cprof-blocking`
  real-OTP test read that as a promise and asserted
  `pause_count == start_count`. It is a statement about the *pattern*,
  not the *number*. `cprof.erl:72-73` is
  `start() -> tr({'_','_','_'}, true) + tr(on_load, true)` and
  `cprof.erl:249-250` is
  `pause() -> tr({'_','_','_'}, pause) + tr(on_load, false)`, with
  `tr/2` (`cprof.erl:399-400`) delegating to
  `erlang:trace_pattern/3` -- which reports what `{'_','_','_'}`
  matched **at the moment of the call**, over the modules loaded right
  then. `start()`'s `on_load` arm then arranges for later-loaded
  modules to be instrumented too, so the number only grows. An
  `-mode interactive` node loads on first call, and the pause round
  trip can itself trigger one. Under a loaded full-workspace test run
  the two counts came out 9501 and 9534; run alone the same test sat
  at 9586 for both, six runs in a row, which is why the assertion
  survived review.
- **Mitigation:** `crates/erly-cprof-blocking/tests/realotp.rs`
  asserts `pause_count >= start_count` with the reasoning inline. The
  inequality is the real invariant: same pattern, over a loaded set
  that only grows unless something purges.
- **Real upstream bug?** No -- the prose is loose but the behaviour
  follows directly from `erlang:trace_pattern/3`'s documented
  return, and the sentence is about pattern equivalence.

---

## EPMD wire protocol

### `PORT_PLEASE2_REQ` silently caps node names at 254 chars, not 255

- **Audit:** are you encoding a `PORT_PLEASE2_REQ` (epmd query) with a
  name that is exactly 255 chars but under 1020 bytes? Does your
  validator use the same cap as `ALIVE2_REQ`?
- **What bit us:** `epmd_srv.c`'s PORT2_REQ handler does
  `name = &buf[1]` (advances past the tag byte) but then calls
  `verify_utf8(name, bsize, 0)` passing `bsize`, which is the full
  frame body size including the tag byte. `verify_utf8` counts up from
  the pointer and returns `nsz = namelen + 1` (off by one due to the
  extra byte in the `bsize` argument). The guard `255 < nsz` therefore
  fires at 255 chars, making the effective cap 254. The ALIVE2_REQ path
  (`epmd_srv.c:1378`) passes the exact `namelen` to `verify_utf8`, so
  its cap is correctly 255. A 255-char node name passes a naive
  `validate_name` check shared between the two encoders, produces a
  well-formed frame, and the daemon silently rejects it (no
  `PORT2_RESP`; the connection closes). The consumer sees an unexpected
  close rather than a typed encode-time error.
- **Mitigation (shipped):** `erly-epmd` uses separate validators:
  `validate_name_register` (char cap 255, for `ALIVE2_REQ`) and
  `validate_name_port_please` (char cap 254, for `PORT_PLEASE2_REQ`).
  `encode_port_please` now rejects 255-char names with
  `EpmdError::NameLengthExceeded { kind: Chars, len: 255, max: 254 }`
  before any bytes are written. See
  `crates/erly-epmd/src/encode.rs::validate_name_port_please`.
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`
  (status `noted`; EPMD `verify_utf8` off-by-one in `PORT2_REQ`
  handler).

---

## File formats

### `start.boot` == `start_clean.boot` byte-identity at current OTP

- **Audit:** sourcing `.boot` files from OTP for fixtures? Confirm
  they're not byte-identical to existing fixtures before adding.
- **What bit us:** OTP's `erts/start_scripts/Makefile` line 209
  installs `start.boot` as a renamed copy of `start_clean.boot` --
  both come from the same `start_clean.rel.src`. Picking both as
  separate fixtures gives no additional shape coverage.
- **Mitigation:** `crates/erly-boot-script/tests/fixtures/` ships
  `start.boot` + `no_dot_erlang.boot` only (`start_clean.boot`
  dropped); xtask source-list explains the rationale.

### `CInf`'s `source` value is a list of code points, not UTF-8 bytes

- **Audit:** decoding an Erlang `string()` out of a BEAM chunk (or any
  ETF proplist)? Are you walking it as code points, or collecting the
  elements as bytes and running `from_utf8` over the result?
- **What bit us:** compiling `/tmp/caf\u{e9}.erl` puts the single
  integer `233` in the `CInf` chunk's `source` charlist -- an Erlang
  string is a list of code points, so a path with `\u{e9}` in it does
  NOT arrive as the two UTF-8 bytes `0xC3 0xA9`. A byte-oriented
  decoder collects `233` as a lone `0xE9`, which is not valid UTF-8,
  so the *entire* path is discarded and the caller sees an empty
  filename rather than an error. Verified with
  `beam_lib:chunks(File, [compile_info])` on OTP 29.
- **Mitigation:** `erly_etf::decode_string` is the canonical walk and
  is code-point-based; `erly-beam-disasm`'s `cinf_source` and
  `erly-beam-diff`'s `extract_compile_info_string` both route through
  it. Regression coverage in `erly-beam-disasm`'s
  `source_location_file_survives_non_ascii_codepoints`.
- **Real upstream bug?** No -- Erlang strings are code-point lists by
  definition. The trap is that ASCII paths make a byte-oriented
  decoder look correct indefinitely.

### rebar3 lock has TWO top-level shapes

- **Audit:** parsing `rebar.lock`? Handle both versioned `{Vsn,
  [Deps]}` AND beta bare-list `[{Name, Source, Level}, ...]`.
- **What bit us:** rebar3's `write_lock_file/2` (line 143) writes the
  beta format when there are no hash attrs (git-only / path-only
  projects). The first impl rejected this with `NotLockfileTuple`.
- **Mitigation:** `crates/erly-project-lock/src/rebar.rs::parse_rebar_lock`
  accepts both shapes.

### rebar3 git-source format is `{git, Url, {ref, Sha}}` (nested 2-tuple)

- **Audit:** decoding rebar3 source-tuple variants? Confirm git
  variants extract from the nested `{ref|tag|branch, Inner}` shape,
  not a bare binary.
- **What bit us:** Per `rebar_git_resource.erl:55`, rebar3 always
  resolves git deps to `{ref, Sha}` (via `git rev-parse HEAD`). Bare
  binaries are not the format. Fabricated test inputs hid this.
- **Mitigation:** `crates/erly-project-lock/src/rebar.rs::parse_git_ref`
  handles all three sub-forms (`ref` / `tag` / `branch`).

### mix.lock uses keyword-list `:` syntax, not `=>`

- **Audit:** parsing mix.lock? Confirm tree-sitter walk targets
  `quoted_keyword` keys, not arrow-syntax map entries.
- **What bit us:** Per `Mix.Dep.Lock.write/2` in
  `lib/mix/lib/mix/dep/lock.ex`, mix writes `%{ "name": Tuple, ... }`
  (keyword-list colon), not `%{ "name" => Tuple }`. tree-sitter-elixir
  parses these as `map -> map_content -> keywords -> pair` with
  `quoted_keyword` keys. The first impl assumed `string` keys with
  `=>`, broke 8/12 tests.
- **Mitigation:** `crates/erly-project-lock/src/mix.rs` walks the
  correct tree-sitter shape.

### EDoc accepts bare `TODO:` at line start as `@TODO` shorthand

- **Audit:** scanning `%%`-style EDoc comments? Confirm the bare
  `TODO:` shorthand fires alongside the `@<tag>` recognition.
- **What bit us:** Per `edoc_tags.erl:142`,
  `scan_lines(("TODO:"++_)=Cs, Ss, L, As)` treats the bare `TODO:`
  prefix as equivalent to `@TODO`. The first impl missed this; it
  appears in real OTP modules.
- **Mitigation:** `crates/erly-edoc/src/scanner.rs` handles both.

### EDoc tag body greedily strips ALL leading whitespace, not one separator

- **Audit:** scanning an EDoc tag body? After the `@<tag>` separator
  (space/tab/colon), strip ALL further whitespace before body content.
- **What bit us:** Per `edoc_tags.erl::scan_tag_lines/7` lines
  197-200, OTP greedily strips all leading whitespace. Stripping just
  one character produces bodies starting with stray spaces.
- **Mitigation:** `crates/erly-edoc/src/scanner.rs::parse_tag_marker`
  matches OTP behaviour.

### `Line` chunk file index 0 is the module source, not a "no file" sentinel

- **Audit:** decoding the `Line` chunk's item stream? Does a bare
  leading `tag_i` (no preceding `tag_a`), or a `tag_a(0)`, decode to a
  valid location, or get rejected as malformed?
- **What bit us:** the wire file index is 0-based over the conceptual
  array `[primary-source | Fnames]` (`beam_disasm`'s
  `array:from_list([Source] ++ Fnames)`, `beam_disasm.erl`). Index 0 is
  the module's own source -- whose name lives in `CInf`, NOT in the
  `Line` chunk. `beam_asm.erl`'s `encode_line_items(Lines, 0)` starts
  `PrevFnameIndex` at 0, so an ordinary single-file module emits a bare
  leading `tag_i` (line in file 0), and a module whose lines return to
  the source after visiting an `-include`d file emits `tag_a(0)`. It is
  tempting (and wrong) to read `build_line_table`'s `[_|Fnames1]` strip
  (`NumFnames0 - 1`) as "index 0 is a stripped sentinel, never
  referenced" -- the strip only drops index 0 from the *emitted* fname
  binary; the wire indices still address the full source-included space.
  erly's decoder originally rejected wire 0 outright and would have
  failed to decode the `Line` chunk of essentially any normal module;
  the bug hid because the existing fixtures happened to be the rarer
  shape whose source sits in the fname dict at wire index >= 1.
- **Mitigation:** `crates/erly-beam-format/src/chunk.rs` models the file
  index as `LineFile::{Source, Named(0-based into files)}`; `files`
  excludes the source. Consumers name a `Source` entry via the `CInf`
  `source` key (see `erly-beam-disasm`'s `cinf_source`).

---

## ETS and mnesia table semantics

### The key-comparison operator depends on the table type: `ordered_set` uses `==`, `set` / `bag` use `=:=`

- **Audit:** are you matching, looking up, deleting, or de-duplicating
  by *key* in anything that models an ETS or mnesia table? Does the
  comparison branch on the table type? A single structural-equality
  path across all table types is the bug -- it is silently correct for
  `set` and `bag` and silently wrong for `ordered_set`.
- **What bit us:** the obvious mental model is that a key either is or
  is not the same key, and that Rust's `==` on a term expresses it.
  OTP instead selects the operator from `ets:info(Table, type)` --
  `lib/stdlib/src/ets.erl:3761-3764`:

  ```erlang
  KeyEquality = case ets:info(Table, type) of
                    ordered_set -> '==';
                    _ -> '=:='
                end,
  ```

  `ets.erl:690-698` words the same split for `insert/2`: a `set` or
  `bag` key "matches" while an `ordered_set` key "compares equal". The
  consequence is that in an `ordered_set` the integer `1` and the float
  `1.0` are **one key** -- writing `1.0` replaces the row stored under
  `1` (key included), deleting `1` removes a row stored under `1.0`,
  and `update_counter` with `1.0` finds and increments the row keyed
  `1` while leaving that stored key an integer. In a `set` or `bag`
  they are two independent keys and every one of those operations
  misses. It recurses into compound keys too: `{1}` and `{1.0}` are one
  `ordered_set` key. Probed against OTP 29; mnesia inherits the rule
  wholesale for its `disc_copies` replay.

  The half that does *not* branch is whole-object comparison:
  `delete_object/2` and the `bag` insert dedup use `=:=` in **every**
  table type, so an `ordered_set` holding `{t, 3.0, x}` is untouched by
  `delete_object({t, 3, x})` even though the keys compare equal. The
  natural over-correction -- routing objects through the same
  type-dependent comparison as keys -- is therefore also wrong.

  The trap has a second edge for Rust: `==`-equality cannot be a `Hash`
  key, because `1` and `1.0` must collide but hash differently. Any
  `HashMap<Term, _>` key index is structurally committed to `=:=` and
  cannot be retrofitted; the `ordered_set` side needs an ordered map
  under the standard-term-order comparator instead.
- **Mitigation:** `crates/erly-mnesia/src/directory.rs` selects the
  relation in one `same_key(table_type, ..)` helper and splits the
  replay key index into a `Matching` (hash, `=:=`) and a `Comparing`
  (ordered map under `erly_etf::compare_terms`, `==`) variant.
  `erly_etf::compare_terms` already reports `Ordering::Equal` for
  numerically equal terms, so key identity and the `ordered_set`
  traversal sort stay consistent. Pinned differentially by the
  `ordered-set-numeric-keys` fixture, which runs one DCL op sequence
  across `ordered_set` / `set` / `bag` tables and records the
  divergence.
- **Real upstream bug?** No -- documented in `ets.erl` and consistent
  with `erl_db_tree.c::cmp_key_eq`. Genuinely unintuitive, though: the
  operator is a property of the *table*, not of the terms.

---

## Documentation attributes

### Elixir 1.x rejects charlist values for `@doc` / `@moduledoc` / `@typedoc`

- **Audit:** when emitting or constructing fake Elixir source that exercises
  documentation attributes, do you produce charlist-bodied attributes
  (`@doc 'text'`)? If yes, does your fixture compile under the pinned
  `mise.toml` toolchain?
- **What bit us:** a `erly-exdoc` real-fixture `@typedoc 'A charlist alias.'`
  did not compile under Elixir 1.19.4 + OTP 28 --
  `Module.preprocess_doc_meta/4` has no function clause for charlists, and
  the compiler additionally emits a deprecation warning recommending the
  `~c""` sigil. Single-quoted strings in `@doc`-family attributes are
  syntactically valid (tree-sitter parses them as `charlist` nodes) but
  compiler-rejected. The scanner correctly classifies them as
  `AttributeBody::String`; the shape is reachable in source but unreachable
  in real codebases.
- **Mitigation:** `crates/erly-exdoc/tests/fixtures/comprehensive_exdoc.ex`
  uses only string-bodied doc attributes; charlist coverage stays in
  `tests/bodies.rs::string_body_from_charlist` (constructed-input test).

---

## Erlang abstract format

### `fun Mod:F/A` variable-module fun references are real OTP source patterns

- **Audit:** designing a typed AST for a function-reference shape?
  Confirm `module` / `name` / `arity` positions can each be a
  variable, not just an atom or integer literal.
- **What bit us:** OTP 28 `lib/stdlib/src/gen_server.erl` constructs
  `fun Mod:handle_call/3` inside its internal `server_data` record
  where `Mod` is the callback-module variable.
  `erly-erl-ast::Expr::LocalFun` originally typed `module` as
  `Option<Atom>`, which couldn't represent the variable case. Real
  OTP code reaches it.
- **Mitigation:** `crates/erly-erl-ast/src/expr.rs` widened to
  `Option<Box<Expr>>` for all three positions.

### An Erlang float literal needs a decimal point, even with an exponent

- **Audit:** rendering a float back to Erlang source? Does every
  rendering carry a `.`? A mantissa-only exponent literal (`1e16`) and
  an integer-valued float without a fraction (`1`) are both invalid
  float syntax.
- **What bit us:** `erl_scan` has no clause that enters float scanning
  from a digit run that never sees `$.`
  (`lib/stdlib/src/erl_scan.erl` `scan_fraction/7` is only reachable
  after the decimal point). So `erl_scan:string("1e16.")` is
  `{error, {1, erl_scan, {illegal, integer}}}` and
  `erl_scan:string("1.")` is `{ok, [{integer, 1, 1}, {dot, 1}], 1}` --
  the latter silently, which is the dangerous half. Rust's `Display`
  for `f64` renders `1.0` as `1` and `1e16` as
  `10000000000000000`, and its `Debug` renders `1e16` as `1e16`;
  neither is a valid Erlang float literal. A printer using either one
  turns a `{float, Anno, V}` node into `{integer, Anno, V}` (or a
  scan error) on reparse.
- **Mitigation:** render via `Display`, then append `.0` when the
  rendering carries neither `.` nor an exponent.
  `crates/erly-erl-ast/src/print.rs::Printer::push_float` and
  `crates/erly-app-resource/src/print.rs::push_float`; regression
  coverage in `erly-erl-ast`'s `float_literals_round_trip`.
- **Real upstream bug?** No -- the grammar is deliberate and
  documented; the surprise is on the Rust-formatting side.

### OTP 27+ migrated stdlib doc comments from `%% @doc` to `-doc(...)` attributes

- **Audit:** sourcing fixtures from OTP stdlib for EDoc / doc-comment
  testing? Confirm the source still uses the `%% @<tag>` format.
- **What bit us:** `lists.erl` and `gen_server.erl` from OTP 27+
  contain ZERO legacy EDoc tags. Naming them as fixtures gives the
  scanner empty input.
- **Mitigation:** `crates/erly-edoc/tests/fixtures/comprehensive_edoc.erl`
  is a hand-rolled fixture exercising the full vocabulary;
  OTP-stdlib sourcing is no longer used for this crate.

---

## Core Erlang and the compiler

### Core-Erlang optimisation folds `apply/3` and `make_fun` into direct calls; only `no_copt` preserves them

- **Audit:** building or testing analysis over Core Erlang
  (`+to_core`)? Confirm whether your input is *optimised* or
  *unoptimised* core. Code that pattern-matches `c_call erlang:apply`
  / `c_call erlang:make_fun` nodes is dead against optimised core --
  and any test fixture compiled with the default pipeline will make
  it *look* dead.
- **What bit us:** `apply(lists, reverse, [...])` with literal M/F and
  `fun lists:map/2` both survive as `c_call erlang:apply` /
  `c_call erlang:make_fun` nodes under `[to_core, binary, no_copt]`
  (the flags the `erly-core-erlang` oracle uses), but the default
  `erlc +to_core` runs `sys_core_fold` and folds them into direct
  `call 'lists':'reverse'(...)` calls. A scope doc was written
  assuming the `apply` node always survives; grounding it against the
  default pipeline first would have shown zero apply nodes and led to
  the wrong conclusion that the recovery code was unreachable.
- **Mitigation:** a downstream callgraph tool handles apply/3 + make_fun
  recovery by testing against the `no_copt` oracle corpus; tools
  building on Core Erlang must account for the same optimised-vs-
  unoptimised distinction.

### Core Erlang atoms are *always* quoted -- an unquoted word is a keyword token, not an atom

- **Audit:** emitting Core Erlang text? Does every atom you write
  carry single quotes, including the ones Erlang would leave bare
  (`ok`, `foo`, a module name, a function name)?
- **What bit us:** `erly-core-erlang`'s renderer ported Erlang's
  quoting rule (`io_lib:write_atom/1`: quote only when the name is
  not a valid unquoted atom) into a Core Erlang printer, and its
  doc comment cited `core_atom/1` as the authority while doing so.
  Core Erlang has no unquoted-atom form: `core_pp.erl`'s
  `core_atom/1` is `io_lib:write_string(atom_to_list(A), $')` with
  no bare case, and `core_scan.erl` only enters an atom on a
  leading `'` (its `scan1([$'|Cs0], ...)` clause is commented "Atom
  (always quoted)"). A bare lowercase word scans as a keyword
  token, so `core_parse` rejected every module we rendered, at the
  first function name. Nothing caught it because nothing had ever
  fed the renderer's output back to OTP.
- **Mitigation:** `crates/erly-core-erlang/src/print.rs`
  `push_atom_name` always quotes;
  `crates/erly-core-erlang/tests/round_trip_realotp.rs` renders
  every oracle fixture and requires OTP's `core_scan` /
  `core_parse` / `from_core` pipeline to compile the result, so a
  token-level divergence fails the gate rather than the next
  reader.
- **Real upstream bug?** No -- Core Erlang's grammar is
  deliberately uniform; the surprise is purely "it does not work
  like Erlang."

### `float_to_list/1` is `%.20e`, not a shortest round-trippable decimal

- **Audit:** reasoning about what `float_to_list/1` emits, or
  matching a printer that uses it? Did you check, or assume it
  behaves like `~p` / `float_to_list(F, [short])`?
- **What bit us:** a scope-doc entry deferred byte-exact float
  parity with `core_pp` on the grounds that `float_to_list/1`
  "emits the shortest round-trippable decimal (e.g. `123.45`)" and
  that matching it would need a Ryu / Grisu-style renderer in Rust.
  It emits neither: `float_to_list(123.45)` is
  `"1.23450000000000002842e+02"`. The BIF is
  `sys_double_to_chars_ext` with `SYS_DEFAULT_FLOAT_DECIMALS`
  (`erts/emulator/beam/sys.h`), which is C
  `snprintf(buf, n, "%.20e", f)` plus a decimal-comma fix-up
  (`erts/emulator/sys/unix/sys_float.c`). Shortest-decimal
  rendering is the *other* entry points: `float_to_list(F,
  [short])`, `io_lib:format("~p", [F])`. The mistaken premise made
  a ten-line change look like a project.
- **Mitigation:** `crates/erly-core-erlang/src/print.rs`
  `push_core_float` renders `{:.20e}` and rewrites the exponent to
  C's signed, two-digit-minimum form; checked byte-identical to
  `float_to_list/1` over the curated set plus twenty thousand
  random bit patterns. Note this is the Core Erlang target only --
  Erlang source literals want the shortest decimal, which is what
  `erly_etf::push_float_literal` produces.
- **Real upstream bug?** No -- documented behaviour, and `[short]`
  exists precisely for the other case.

### `beam_disasm` reverses each function's leading label/line run (after the first)

- **Audit:** differentially comparing your disassembly against
  `beam_disasm:file/1` per function? Does the leading `label`/`line`
  run at the top of each function body match in order?
- **What bit us:** `beam_disasm`'s `get_fun` accumulates a function body
  in reverse and `lists:reverse`s it, but the leading-label run it peels
  back off (`labels_r`) to hand to the *next* function is left in the
  reversed order it accumulated (`beam_disasm.erl` `get_fun` /
  `labels_r` / `get_funs`). The net effect: for every function after the
  first, the leading `{label,_},{line,_}` pair comes out flipped to
  `{line,_},{label,_}` relative to wire order. The first function's
  leading run is in wire order. A naive per-instruction differential
  flags a spurious mismatch on the second+ function.
- **Mitigation:** N/A: documented only. erly's disassembler keeps
  faithful wire order; the differential oracle
  (`crates/erly-beam-disasm/tests/disasm_oracle.rs`) compares the
  pre-`func_info` leading run order-insensitively (multiset) and the
  body in order. Candidate `docs/upstream-issues.md` entry (arguably a
  cosmetic bug in `beam_disasm` itself).

### `erl_internal:guard_bif/2` lists a phantom `is_integer/3`

- **Audit:** why does OTP's guard-BIF table accept `is_integer` at arity 3?
- **What bit us:** `erl_internal.erl:89` (OTP 29) literally has
  `guard_bif(is_integer, 3) -> true;`. There is no `is_integer/3` BIF -- it
  reads like a long-standing typo (probably meant `is_record/3` or a sibling).
  A faithful port of guard-test classification (`erly-erl-rewrite`'s
  `guard.rs`, mirroring `erl_lint:is_guard_test/1` via the `erl_internal`
  tables) therefore carries the same phantom entry, which looks like a
  transcription error on review but is correct against the source. (It cost a
  round of "is this a bug in our port?" before checking `erl_internal.erl`.)
- **Mitigation:** N/A: documented only. `crates/erly-erl-rewrite/src/guard.rs`
  keeps the entry to stay byte-faithful to `erl_internal`; it is harmless (no
  real call site produces `is_integer/3`, and over-classifying a filter as a
  guard test only leaves it un-rewritten). Candidate `docs/upstream-issues.md`
  entry (a one-line OTP typo fix).

### Inline `i`-tag operands carry arbitrary-precision bignums, not just small ints

- **Audit:** does your compact-term operand decoder assume an `i`
  (inline integer) tag always fits a machine word because "large
  integers go through `LitT`"?
- **What bit us:** the assumption is half-true. Large *literal terms*
  (`move {literal, 2^128}, {x,0}`) do route through `LitT`. But
  arithmetic-BIF operands are emitted *inline* as `i`: `X + 2^64`
  compiles to `gc_bif '+' {f,0} 1 [{x,0},{integer,18446744073709551616}]
  {x,0}` -- an inline `i` operand whose value exceeds `i64` (and `u64`).
  `beam_asm:encode/2` (`negative_to_bytes` / `to_bytes`) emits any
  integer inline; `beam_disasm:decode_int` reconstructs it with
  `build_arg` / `decode_negative` -- both are arbitrary precision, with
  no width cap. A decoder that errors (or truncates) on a wide inline
  `i` is wrong against real compiler output, not just adversarial input.
- **Mitigation:** `crates/erly-beam-disasm/src/operand.rs`
  `into_integer_operand` surfaces a wide inline `i` as
  `Operand::BigInteger(erly_etf::BigInt)` (sign + little-endian
  magnitude), reusing the canonical bignum shape rather than truncating;
  values within `i64` stay `Operand::Integer`. Pinned by the
  `disasm_corpus_bignum.beam` oracle fixture (`+/-2^64`).

### `u`-tag operands are arbitrary precision too, and C BEAM defers the overflow to `ops.tab` rather than rejecting

- **Audit:** does your compact-term decoder treat the `u` tag as "counts,
  arities, and table indices, so it always fits a machine word" and
  error out when it does not?
- **What bit us:** `u` is as arbitrary-precision on the wire as `i`, and
  the compiler emits values past `u64`. A `bs_match` command list copies
  the bit size straight from the source pattern, so
  `<<B:8, _:16#1_0000_0000_0000_0000>>` compiles to
  `{bs_match, {f,L}, {x,1}, {commands,[{ensure_exactly,18446744073709551624}, ...]}}`
  -- a `u` needing nine value bytes. That pattern is not adversarial: it
  is `erts/emulator/test/bs_match_tail_SUITE:huge_tail_3/1`, and C BEAM
  loads the module and runs the case.
- **How C BEAM handles it:** `beam_file.c` `beamreader_read_tagged`
  unpacks the value with `unpack_varint`, which refuses anything wider
  than a word; rather than failing the load it retags the operand
  `TAG_o` ("Integers (TAG_i) are the only values allowed to be negative
  or larger than a word. Indicate overflow by changing the tag to
  TAG_o"). `beamcodereader_read_next` passes `TAG_o` through valueless
  (`LoadAssert(raw_arg.size == 0 || raw_arg.tag == TAG_o)`), and the
  opcode transformation decides: `bs_test_tail2 Fail=f _Ms=xy o => jump
  Fail` in both `emu/ops.tab` and `jit/*/ops.tab` turns an unsatisfiable
  tail size into an unconditional branch to the fail label, which is why
  the case yields `function_clause`. So the *decoder* never rejects; only
  a position with no reading for the value does.
  `beam_disasm.erl` keeps the number and prints
  `{ensure_exactly,18446744073709551624}`.
- **Mitigation:** `crates/erly-beam-disasm/src/operand.rs`
  `into_untagged_operand` surfaces a wide `u` as
  `Operand::UOverflow(erly_etf::BigInt)`, following `beam_disasm.erl` in
  keeping the value. `DisasmError::IntegerTooWide` now fires only for the
  positions that genuinely cannot read a wide value (atom-table index,
  register number, label, codepoint, nested lengths and table indices)
  and names the position rather than blaming the decoder. Pinned by the
  `disasm_corpus_wide_u.beam` oracle fixture.

---

## Elixir debug-info (`Dbgi`) shapes

### `@macrocallback` is NOT a `:macrocallback` debug-info kind -- it folds into the `:callback` stream with a `MACRO-` prefixed name and arity+1

- **Audit:** decoding the Elixir `Dbgi` `specs` (absform attribute) stream
  and expecting `@macrocallback` to surface as its own `:macrocallback`
  attribute kind?
- **What bit us (verified, Elixir 1.19.4 / OTP 28.3):** `@macrocallback`
  produces NO `:macrocallback` form. Elixir's standard macro-mangling
  (macros compile to `MACRO-<name>` functions taking an extra `__CALLER__`
  argument; see `elixir_bootstrap.erl` and `lib/kernel/typespec.ex`) applies
  to callbacks too: `@macrocallback transform(Macro.t()) :: Macro.t()` is
  emitted as `{:attribute, L, :callback, {{:"MACRO-transform", 2}, ...}}` --
  `:callback` kind, name prefixed `MACRO-`, arity bumped by one for
  `__CALLER__`. A decoder that only branches on the attribute kind silently
  loses the macro/non-macro distinction.
- **Mitigation:** `erly-elixir-dbgi` detects the macro distinction from the
  name (`MACRO-` is not valid Elixir identifier syntax, so the prefix is an
  unambiguous compiler signal) and sets `Callback.is_macro`. Name and arity
  are surfaced verbatim (no demangling at this tier). The differential oracle
  tags macro callbacks `name/arity:macro` to keep the comparison honest. See
  `crates/erly-elixir-dbgi/src/parse.rs::decode_callback`.

### Elixir silently drops unused `@typep` from debug-info -- `private_type/0` absent if never referenced

- **Audit:** writing a fixture or test that exercises `@typep` round-trip
  through `erly-elixir-dbgi`? Is the `@typep` actually *used* (referenced
  from another type, spec, or callback) in the fixture source? If not, it
  will not appear in the `:elixir_v1` `Dbgi` chunk regardless of what the
  Elixir source says.
- **What bit us (verified, Elixir 1.19.4 / OTP 28):** a fixture declared
  `@typep private_type :: atom()` with no references to it. The compiler
  emitted `warning: type private_type/0 is unused` and omitted the type
  from the `:elixir_v1` `specs` section of the `Dbgi` chunk entirely.
  `erly-elixir-dbgi` correctly surfaced nothing; `erly-elixir-spec`
  correctly produced nothing. The test assertion
  ("must be present") was wrong -- it expected a type the compiler had
  legitimately erased.
- **Mitigation:** in the `erly-elixir-spec` oracle fixture
  (`crates/erly-elixir-spec/tests/fixtures/elixir_spec_sample.ex`), a
  private `@spec private_helper(private_type()) :: boolean()` / `defp`
  pair references `private_type`, keeping it in debug-info. Any fixture
  or test exercising `@typep` round-trip must include a reference chain
  that keeps the type alive through compilation. N/A in production erly
  code (the parser consumes whatever is in the Dbgi; it cannot observe
  compiler-dropped types).
- **Real upstream bug?** No -- the behaviour is intentional; the compiler
  gives a warning. The footgun is assuming source-level `@typep`
  declarations map 1-to-1 to debug-info entries.

---

## Wire formats and ETF

### `STRING_EXT` decodes as `Term::List` of `SmallInteger`s, not a typed string

- **Audit:** extracting an Erlang string from a `Term`? Walk
  `Term::List` of `SmallInteger(u8)` AND `Integer(i32)` codepoints
  (latter for non-ASCII).
- **What bit us:** Per `Term::List` doc-comment in
  `erly-etf/src/term.rs`, `STRING_EXT` (107) decodes as a list of
  `SmallInteger` for byte-for-byte parity with `binary_to_term/1`.
  Not a typed `String` variant.
- **Mitigation:** `crates/erly-boot-script/src/decoding.rs::extract_string`
  handles both shapes; pattern is reusable for any string-extraction
  decoder.

### DIST_HEADER LongAtoms flag lives in a flag-nibble at position N, not in a separate byte at offset [2]

- **Audit:** implementing or reading a `DFLAG_DIST_HDR_ATOM_CACHE`
  distribution header? Do not look for a `dist_hdr_flags` byte at
  offset `[2]` -- offset `[2]` is `NumberOfAtomCacheRefs (N)`. The
  LongAtoms bit lives in a 4-bit nibble at *position N* within the
  flag-nibble field (one nibble past the last ref's nibble),
  specifically byte `floor(N/2)` bit `(N & 1) * 4 + 0`.
- **What bit us:** `external.c` has two distinct buffer layouts in
  the encoder pipeline. `erts_encode_ext_dist_header_setup` writes
  an *internal* format at offset `[2] = dist_hdr_flags`, intended
  only for `erts_encode_ext_dist_header_finalize` to consume and
  rewrite. The finalize function then emits the *wire* format
  whose offset `[2]` is `N`, with LongAtoms folded into the
  flag-nibble area via `flgs <<= 4; flgs_buf[...] = flgs`
  (external.c:558-651). A reader who only reads the setup function
  (or the line `dist_hdr_flags = ep[2]` at finalize start, which
  is reading the *internal* format the function is about to
  consume) walks away with the wrong wire shape. Decoder side at
  line 1014-1016 confirms the wire reality:
  `flgsp[ERTS_DIST_HDR_ATOM_CACHE_FLAG_BYTE_IX(no_atoms)]` is the
  LongAtoms byte, where `BYTE_IX(N) = N >> 1`.
- **Mitigation:** `crates/erly-erldist/src/atom_cache.rs::encode_dist_header_into`
  and `decode_dist_header` document the flag-nibble layout inline
  and place LongAtoms at the post-ref nibble position; PM-level
  source-reading at commit message time is the safety net that
  caught the misread before it shipped.

### DIST_FRAG_HEADER('E') REPLACES the `131 'D'` dist-header tag -- it does not wrap it

- **Audit:** building the START fragment of a `DFLAG_FRAGMENTS`
  message? The atom-cache header (`NumberOfAtomCacheRefs`, flags,
  refs) must follow the 8-byte FragmentId DIRECTLY. Do NOT prepend
  the FragmentId to a body that already carries a `[131, 'D', N,
  ...]` dist-header prefix -- the `'E'` tag *is* the dist-header
  tag for this frame.
- **What bit us:** `erts_encode_ext_dist_header_setup`
  (`external.c:450-460`) writes `[VERSION_MAGIC, DIST_FRAG_HEADER,
  from(8)=seq, fragments(8)=frag, dist_hdr_flags, atom_cache_size,
  ...]` when `fragments > 1`, and `[VERSION_MAGIC, DIST_HEADER,
  dist_hdr_flags, atom_cache_size, ...]` otherwise -- the `'E'`
  (456) and `'D'` (458) writes are mutually exclusive at byte index
  1. The decoder confirms it (`external.c:978-995`): for a
  `DIST_FRAG_HEADER` it does `ep += 16` (past seq+frag), `ep += 2`
  (past magic+tag), then reads `no_atoms` -- so the
  `NumberOfAtomCacheRefs` byte sits at wire index 18, exactly where
  a non-fragmented `'D'` frame's `N` byte would be after its own
  2-byte prefix. The trap: it is tempting to treat the frag header
  as an *envelope* around a normal dist-header body and emit
  `131 'E' seq frag | 131 'D' N ...`. C BEAM reads the 18-byte frag
  header, expects `NumberOfAtomCacheRefs`, hits the stray `131`,
  logs "got a corrupted distribution header" and calls
  `erts_kill_dist_connection`. Worse, a symmetric decoder that
  *requires* the nested `131 'D'` makes self-round-trips pass while
  every exchange with C BEAM is silently broken -- the divergence
  hides until you test against a real node.
- **Mitigation:**
  `crates/erly-erldist/src/connection.rs::encode_fragmented` strips
  the leading `[131, 'D']` before chunking and `decode_reassembled`
  treats the reassembled body as starting at `NumberOfAtomCacheRefs`
  (no prefix to skip). Pinned by
  `connection_unit.rs::first_fragment_matches_otp_wire_format`
  (absolute wire bytes) and
  `erly-erldist-blocking/tests/realotp.rs::connect_and_rpc_call_large_fragmented_arg`
  (a >64 KiB rpc:call a real OTP-29 node must accept).

### `EXIT_TT` / `EXIT2_TT` insert TraceToken BEFORE Reason -- the other six `_TT` opcodes append it

- **Audit:** decoding or encoding a `_TT` opcode? The default
  pattern is "non-TT tuple with the trace token appended as the
  final element." This holds for `SEND_TT` (12), `REG_SEND_TT` (16),
  `SEND_SENDER_TT` (23), `PAYLOAD_EXIT_TT` (25),
  `PAYLOAD_EXIT2_TT` (27), and `ALIAS_SEND_TT` (34). It does NOT
  hold for `EXIT_TT` (13) or `EXIT2_TT` (18), whose wire shape is
  `{op, From, To, TraceToken, Reason}` -- token inserted between
  the addressing fields and the reason.
- **What bit us:** the initial Wave-1 `_TT` buildout assumed the
  universal append pattern and emitted/decoded EXIT_TT and EXIT2_TT
  with `Reason` at index `[3]` and `TraceToken` at `[4]`. Round-trip
  tests passed because both sides shared the same wrong order;
  fresh-eyes review caught the discrepancy against
  `erl_dist_protocol.md:941,949`. OTP-emitted frames would have
  been misread, and OTP would have rejected frames we emit.
- **Mitigation:** `crates/erly-erldist/src/connection.rs` Exit /
  Exit2 decode and encode arms carry inline comments noting the
  asymmetry; the matching unit tests construct the control tuple
  in spec-correct order. Cite `erl_dist_protocol.md` lines 941 and
  949 when extending these paths.
- **Real upstream bug?** No -- the OTP doc is unambiguous about the
  wire shape; the surprise is just that two of the eight `_TT`
  opcodes break the otherwise-universal append pattern.

### `spawn_request/4` BIF strips local-control options before the wire

- **Audit question:** Does this crate (or any future erpc / spawn-
  request wrapper) emit `{reply, _}`, `monitor`, `link`, or
  `reply_tag` options on the wire to match what the source-level
  Erlang call passes? If yes, that DOES NOT match OTP -- which
  strips these options locally before transmission.
- **What bit us:** The `erly-rpc` scope doc and initial
  implementation claimed `erpc:call/4` emits wire options
  `[{reply, error_only}, monitor]` and `erpc:cast/4` emits
  `[{reply, no}]`, mirroring `erpc.erl:305` and `erpc.erl:1247-
  1248`. The differential oracle showed OTP actually emits
  `[monitor]` (for `call`) and `[]` (for `cast`). Root cause:
  `erts_internal_dist_spawn_request_4` at
  `erts/emulator/beam/dist.c:5826-5984` parses the source-level
  options, sets local monitor / reply-suppression flags
  (`ERTS_ML_FLG_SPAWN_NO_SMSG` / `NO_EMSG`), and increments
  `rm_opts` (line 5959) for each consumed option; the trimmed
  list is what hits `dsig_send_spawn_request`. The peer ALWAYS
  emits a `SpawnReply` regardless of what the originator passed
  -- the originator filters at receive time using local flags.
- **Mitigation:** `crates/erly-rpc/src/state.rs::erpc_call_impl`
  emits `[monitor]` only; `erpc_cast` emits `[]`. Local-side
  filtering happens in `Rpc::on_event`'s SpawnReply arm: cast
  registers no pending so spawn_index lookup returns None and
  the reply is silently dropped; call advances `AwaitingSpawn`
  to `AwaitingExecute` on `Spawned` (the worker pid is captured
  but the pending is not resolved until the `MonitorPExit`
  arrives). Tests:
  `erpc_call_options_include_only_monitor_on_the_wire` and
  `erpc_cast_emits_spawn_request_with_empty_options_matching_otp_wire`
  pin both shapes negatively.
- **Real upstream bug?** No -- the source-vs-wire-options split is
  an erts implementation detail, not a documentation gap. The
  Erlang programmer never sees the difference; only differential
  oracles (or a tool builder reading the dist wire bytes) hits it.

### A flatmap's key order is the atom-interning order of the VM that built it, so oracle map entries churn when an unrelated probe change loads different modules

- **Audit:** does an oracle input build a map with atom keys, or does
  a decoder assume a map arrives key-sorted? Neither the rendered
  order nor `maps:to_list/1` is sorted by key text.
- **What bit us:** OTP stores a small map (flatmap) with its keys in
  standard term order, and atoms compare by *atom-table index* --
  first-interning order in that VM -- not alphabetically. Switching
  the erly-io-lib probe from `erl_parse:parse_term/1` to
  `erl_parse:parse_exprs/1` + `erl_eval:exprs/2` (needed because no
  Erlang literal denotes a port) loaded more modules into the probe
  escript, which changed when `a` / `b` / `c` were interned. Four
  committed oracle entries whose inputs were untouched regenerated
  with a different key order -- `#{b => 2,a => 1}` became
  `#{a => 1,b => 2}` -- output and args ETF shifting together. The
  fixture stays self-consistent and the differential still holds, but
  the diff looks like a rendering regression and is not one.
  Reproduce with `erl_parse:parse_term/1` on `#{zzz => 1, aaa => 2}`:
  it renders `zzz` first.
- **Mitigation:** N/A: documented only. Read such a diff as churn,
  not a divergence, once output_hex and args_etf_hex moved together;
  an entry that must pin a *specific* order should use integer keys,
  which do order by value.
- **Real upstream bug?** No -- map iteration order is explicitly
  unspecified in the `maps` documentation. The surprise is only that
  it is stable enough to commit to a fixture, and then quietly is
  not.

---

## `ei_format` term scanner (`erl_call -a`)

### Whitespace before `|` silently turns an improper list into a proper one

- **Audit:** Are you parsing the `ei_format` dialect (the `erl_call
  -a 'Mod Fun Args'` Args grammar) and treating `[H|T]` and
  `[H | T]` as the same term?
- **What bit us:** `ei`'s `plist`
  (`lib/erl_interface/src/misc/ei_format.c`) detects an improper
  tail only when the `|` is the byte immediately after the previous
  element (`after == '|'`). A space before `|` is consumed as the
  next recursion's `after` byte, defeating the check: `[1 | 2]`
  parses as the PROPER list `[1, 2]` (header + nil tail), while
  `[1|2]` (eager `|`) emits a DEGENERATE headerless byte stream
  (`int(1) ++ int(2)`, no `LIST_EXT` wrapper, no nil terminator)
  that is not a single decodable ETF term. Neither form produces a
  real improper-list term -- `ei_format` literally cannot encode
  one. This is genuinely surprising; the two visually-equivalent
  inputs diverge completely.
- **Mitigation:** `crates/erly-ei-term/src/scan.rs::plist` ports the
  `after`-tracking control flow arm-for-arm. The spaced form yields
  the proper-list `Term`; the eager form yields the semantically-
  correct improper cons `Term` (and is excluded from the
  differential oracle, since `ei`'s degenerate bytes are not a
  single term). Pinned by `crates/erly-ei-term/tests/unit.rs`
  (`list_spaced_bar_folds_to_proper`, `list_eager_bar_is_improper_cons`).
- **Real upstream bug?** No -- `erl_call` users do not write improper
  lists in practice; the behaviour is an artifact of a hand-rolled
  scanner and erl_call's "one term, rest ignored" contract.

### A float's exponent is read into the value but not consumed by the cursor

- **Audit:** Are you parsing the `ei_format` dialect and assuming a
  float literal ends where its value ends? Does your corpus put an
  exponent float inside a list, tuple, or map -- not just at top
  level?
- **What bit us:** `pdigit`
  (`lib/erl_interface/src/misc/ei_format.c:161-189`) scans an optional
  sign, digits, and at most one `.`, stopping at `e`. It then computes
  the value with `sscanf(start, "%lf", &d)` over the whole remaining
  input, which DOES consume a trailing exponent -- but `sscanf` is
  called without `%n`, so the cursor is never advanced past it. Value
  and cursor disagree. At top level that only shows up as trailing
  bytes (`1.0e5` parses to `100000.0` with `consumed == 3`). Inside a
  collection the leftover exponent digits are rescanned as the next
  element, so `[1.0e5,2]` is a **three**-element list
  `[100000.0, 5, 2]` and `[1.0e-5,2]` is `[1.0e-5, -5, 2]`. Nothing
  in the input looks like it has three elements.
- **Mitigation:** `crates/erly-ei-term/src/scan.rs::pdigit` reproduces
  it exactly -- the value is computed from the mantissa start over the
  full tail, the cursor stays at the mantissa end. Pinned by the
  differential oracle against real `ei`
  (`crates/xtask/oracles/ei-term/inputs.toml`, the two
  "rescans as a sibling element" entries; `ei`'s own bytes carry
  `LIST_EXT` with arity 3).
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`.
  The scanner silently fabricates a list element out of bytes it
  already folded into the previous one.

### The scanner recurses per nesting level with no depth guard

- **Audit:** Are you feeding `ei_x_format` / `ei_x_format_wo_ver` a
  term string you did not write yourself? Is anything bounding its
  nesting depth before it gets there?
- **What bit us:** `eiformat` (`ei_format.c:57`), `pformat` (`:60`),
  `plist` (`:61`), `ptuple` (`:62`), and `pmap` (`:67`) are mutually
  recursive C functions, and none of them counts depth. `eiformat`
  calls `plist` at `:85`, `ptuple` at `:95`, `pmap` at `:113`, and
  each of those calls back into `eiformat` (`:327`, `:374`, `:410`,
  `:421`) with work still pending afterwards -- so the nesting
  recursion is not in tail position and no compiler can flatten it.
  Depth therefore comes straight off the C stack: a string of nothing
  but `{` overflows it and the process dies. Our faithful Rust
  transcription inherited the same shape, and 40 000 bytes of `0x7B`
  aborted the process with a stack overflow -- worse than a panic,
  since `catch_unwind` cannot contain it.
- **Mitigation:** `crates/erly-ei-term/src/scan.rs::scan_term` keeps
  partially-built collections on an explicit heap frame stack instead
  of the Rust call stack, preserving the C control flow but bounding
  depth by memory. Pinned by
  `crates/erly-ei-term/tests/unit.rs::deep_unterminated_nesting_is_a_typed_error`
  and `deeply_nested_terms_fit_on_a_small_stack`. Note a fixed depth
  cap would have been the wrong mitigation: OTP's own term decoder
  (`erts/emulator/beam/external.c`, `dec_term`) is iterative over a
  `WSTACK` and imposes no depth ceiling, so a constant would trade a
  resilience bug for a parity bug.
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`.

### `>=128`-character atoms pick a different ETF tag than OTP's term encoder

- **Audit:** Are you reproducing `ei_x_encode_atom_len`'s atom-tag
  selection for atom names of 128 or more source characters?
- **What bit us:** `ei_encode_atom_len_as`
  (`lib/erl_interface/src/encode/encode_atom.c`) picks
  `ATOM_UTF8_EXT` (118, 2-byte length) over `SMALL_ATOM_UTF8_EXT`
  (119, 1-byte length) when the PRE-latin1-to-utf8 character count
  is `>= 128` (`if (len >= 256/2) offs++`), whereas OTP's own term
  encoder (and `erly-etf`'s) picks the tag by the POST-conversion
  byte length (`<= 255` -> 119). For atom names of 128..=255
  characters the two encoders pick different tags for the same atom
  value -- the wire bytes differ even though the decoded term is
  identical.
- **Mitigation:** N/A: documented only.
  `crates/erly-ei-term` produces the correct `Term::Atom` value
  (built via `Atom::from_latin1`, matching `ei`'s `ERLANG_LATIN1`
  reading and 255-byte input truncation); the byte-level tag-quirk
  for the 128+ band is documented as a deferred divergence in
  `docs/crates/erly-ei-term.md` (the value is correct; only `ei`'s
  tag choice differs, and `erl_call` atoms are short).
- **Real upstream bug?** No -- a pre-existing `ei` quirk; harmless at
  the term level (both tags decode to the same atom).

### `ei_print_term` renders high bytes in a string as `\xffffffNN`

- **Audit:** Porting `ei_print_term`'s `print_string`? Did you read
  the byte into a SIGNED `int` before the printable test?
- **What bit us:** `print_string`
  (`lib/erl_interface/src/misc/ei_printterm.c`) does `int c = *s;`
  where `s` is `char*`. On a signed-char platform (the pinned 64-bit
  reference host -- x86-64 / aarch64 Linux), a string byte `>= 0x80`
  sign-extends to a NEGATIVE `int`, so the `c >= ' '` printable test
  fails and it falls into the escape arm. `xprintf("\\x%x", c)` then
  formats the sign-extended 32-bit two's-complement: byte `0xFF`
  prints `\xffffffff`, byte `0x80` prints `\xffffff80`. The natural
  "high byte -> single latin-1 char" port is WRONG and the
  differential oracle catches it immediately (it did, on the
  `string: high byte` corpus case during initial buildout).
- **Mitigation:** `crates/erly-ei-print/src/render.rs::write_string`
  reproduces the signed read (`b as i8 as i32`); only bytes
  `0x20..=0x7F` print verbatim, `0x80..=0xFF` print `\xffffffNN`.
  Pinned by the `string_high_bytes_sign_extend` unit test and the
  oracle.
- **Real upstream bug?** No -- effectively an `ei` signed-char bug, but
  `erl_call` fidelity means reproducing it; `erl_call` users seeing a
  binary-ish charlist result already get this output today.

---

## Type-system shapes for OTP-derived values

### Use `NonZeroU32` for OTP `pos_integer()` flag arguments

- **Audit:** typing a Rust API mirror of an OTP function whose spec
  is `pos_integer()`? Use `NonZeroU32` (or wider for unbounded
  domains), not `u32`.
- **What bit us:** `LogFlag::OnLast(u32)` originally cast to `i32`
  silently truncating values > `i32::MAX`. OTP rejects 0 and
  negatives (per spec); silent truncation produced confusing
  `UnexpectedReply` errors.
- **Mitigation:** `crates/erly-sys/src/types.rs::LogFlag::OnLast`
  carries `NonZeroU32`. Pattern adopted as project idiom.

### `msacc`'s type specs do not describe the maps `msacc` returns

- **Audit:** are you deriving the msacc thread map's key set -- or any
  msacc atom -- from `msacc.erl`'s type specs, or from what the runtime
  actually emits? If a safety argument anywhere rests on "the spec says
  these are the keys", it rests on nothing.
- **What bit us (OTP 29.0.2, verified against the mirror):** two
  independent divergences in one module.

  **The `id` key is declared required and is then removed.**
  `msacc_data_thread()` and `msacc_stats_thread()` both declare
  `id := msacc_id()` -- `:=`, not `=>`, so a map without it does not
  match the type (`lib/runtime_tools/src/msacc.erl:100-102` and
  `111-115`). But `msacc:stats(type, Stats)` folds threads by type via
  `merge_threads/2`, which calls `maps:remove(id, ...)` on both the
  `msacc_stats` and the `msacc_data` branch (lines 443 and 469). The
  documented, exported, ordinary call therefore returns a value that
  violates its own declared return type.

  **`msacc_state()` declares an atom the emulator never sends.** The
  spec lists `gc_fullsweep` (line 141-143); the atom table in
  `erts/emulator/beam/erl_msacc.h:119` is `gc_full`. The declared name
  can never match a real value.

  Both are why `erly-msacc` looks the way it does:
  `crates/erly-msacc/src/types.rs:58` models `id` as `Option<u32>`, and
  `crates/erly-msacc/src/parse.rs:209-210` maps the wire atom
  `"gc_full"` onto `MsaccState::GcFullsweep` with a comment saying why.
  Neither is a workaround for a bug in erly.

  This is load-bearing rather than trivia. `erly-msacc`'s decoder was
  tightened to reject unknown thread-map keys
  (`parse.rs:93`), and the safety of that rests on the key set being
  closed and stable. It is -- but only as measured against what the
  emulator emits. Someone re-deriving the argument from `msacc.erl`'s
  specs alone would conclude that `id` is always present and that
  `gc_fullsweep` is a state to handle, and would be wrong on both.
- **Real upstream bug?** Yes, both. Recorded in
  `docs/upstream-issues.md` at status `noted`. They are Dialyzer-visible:
  a declared type that no runtime value can satisfy, and an exported
  function returning a value its own spec rejects.
- **Mitigation:** the key set and the atom set come from
  `erts/emulator/beam/erl_msacc.h` and from a live node, never from the
  spec. The closed set is stable across every OTP this workspace
  supports, checked rather than assumed: the
  `TUPLE3(hp,am_counters,am_id,am_type)` / `map->size = 3` /
  `map->keys = key` block in `erl_msacc.c` is identical at `OTP-26.0`,
  `OTP-27.0` and `OTP-28.0`, and differs at `OTP-29.0.2` only by an
  added `ASSERT(is_map(state_map))`; the `erts_msacc_states[]` table in
  `erl_msacc.h` is byte-identical at all four. So there is no
  forward-compat hazard to guard -- only the record to make.

---

## Distribution and connection lifecycle

### Rapid reconnect under the same node name races net_kernel and gets torn down

- **Audit:** does a client open a dist connection, do one RPC, drop it, and
  immediately reconnect under the **same** local node name (e.g. a CLI that
  derives its node name from a fixed seed, or a test that drives many
  one-shot connections from one process so they share a PID-derived name)?
- **What bit us:** a CLI tool (a downstream CLI tool) synthesised its
  local node name as `<name>-<pid>@host` and walked ~14
  connecting verbs from a single test process, reusing the same name.
  Measured against a healthy, well-aged peer: reconnecting under one name
  failed ~25% per reconnect with "remote node disconnected during the call",
  versus ~5% when each connection used a distinct name. The handshake
  succeeds; the peer's net_kernel then tears the connection down, because a
  fresh setup request arrives under a node name it still has in its
  connection table (the prior nodedown has not been processed yet) and the
  simultaneous-connection / already-pending resolution drops one side.
  Distinct from the separate ~5% early-life / post-handshake transient that
  affects even first connections.
- **Mitigation:** N/A: documented only. Real per-process clients get a
  fresh PID (hence a fresh name) per invocation and do not hit this; the
  trap is specific to reusing one name across rapid reconnects. Give each
  connecting invocation a unique `--name`. If a long-running client ever
  needs to reconnect under a stable name, space reconnects past the peer's
  nodedown detection or expect to retry the teardown.

## Process and concurrency semantics

### `is_process_alive(Pid)` then `Pid ! Msg` is a TOCTOU stall trap

- **Audit:** writing peer-side Erlang that does request/reply against a
  long-lived helper process? Are you `monitor`-ing before `!`, or
  guarding the send with `is_process_alive/1`?
- **What bit us:** the original `erly_companion:request_reply/2`
  guarded the send with `is_process_alive(AnchorPid)` then sent the
  message and waited on `receive ... after ?REPLY_TIMEOUT_MS`. The
  process can die between the check and the `!`; the message lands in
  a dead mailbox; the caller waits the full timeout (30s in our case)
  before getting `{error, timeout}` instead of `{error, noproc}`
  immediately. The pattern looks defensive but turns a fast-fail into
  a 30-second stall on an outcome that was knowable at send time.
  Same family of bug as the Rust `Ok(()) | Err(_) if condition`
  match-arm pitfall: control flow that *looks* careful but hides the
  fast-fail path.
- **Mitigation:**
  `crates/erly-companion-beams/companion/erly_companion.erl`
  `request_reply/2` monitors the anchor before sending and selects
  on `{anchor_reply, ok}` or `{'DOWN', MRef, process, Pid, _}`,
  demonitoring on both the success and timeout paths. The shape:
  ```erlang
  MRef = erlang:monitor(process, Pid),
  Pid ! Msg,
  receive
      {reply, R} ->
          erlang:demonitor(MRef, [flush]),
          {ok, R};
      {'DOWN', MRef, process, Pid, _} ->
          {error, noproc}
  after Timeout ->
      erlang:demonitor(MRef, [flush]),
      {error, timeout}
  end.
  ```
  Every peer-side .erl that does request/reply against a long-lived
  helper is a place this pattern can land (erly-anchor, the widened
  erly-cluster helpers, any future companion-loaded process).
  Review any `is_process_alive` followed by `!` -- the pair is the
  signature.
- **Real upstream bug?** No -- `is_process_alive/1`'s docs are correct
  about its semantics. The footgun is reaching for it as a send-time
  guard rather than monitoring; Erlang's idiomatic answer is
  `monitor`, but the racy shape is what reaches for it first.

### `erlang:process_info/1,2` `last_calls` emits bare atoms, not only `{M,F,A}`

- **Audit:** are you decoding a `last_calls` reply and expecting only
  `{M, F, A}` tuples in the list? Does your type representation admit
  `send`, `receive`, and `timeout` as first-class entries?
- **What bit us:** `erlang.erl` documents the type as `false | [mfa()]`,
  but `erl_bif_info.c` lines 2216-2221 emit the bare atoms `send`,
  `receive`, and `timeout` for the built-in pseudo-operations. Any
  process with call saving enabled that performed a send, receive, or
  timeout since `process_flag(save_calls, N)` was set will produce a
  list containing these atoms; decoding only tuples makes the whole
  reply fail.
- **Mitigation:** represent each list entry as a union type
  (`LastCall::Mfa | Send | Receive | Timeout`); in the decoder, match
  the bare atom before falling through to `decode_mfa`. See
  `crates/erly-process-info/src/types.rs` (`LastCall`) and
  `crates/erly-process-info/src/decoding.rs` (`decode_last_calls`).
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`
  (status `noted`; `process_info/2` `last_calls` spec omits the
  `send` / `receive` / `timeout` pseudo-op atoms). Sibling of the
  `time_offset` monitor-tag spec entry there.

---

## OTP behaviour and supervision semantics

### `sys:get_status/1`'s `Module` field is the behaviour, not the callback

- **Audit:** are you decoding `{status, Pid, {module, Module}, [SItem]}`
  from `sys:get_status/1` and treating `Module` as the user's callback
  module name (e.g. `my_app_worker`)? Are your constructed-input tests
  putting the callback name there, hiding the fact that real OTP
  doesn't?
- **What bit us:** the OTP spec at `lib/stdlib/src/sys.erl:299` says
  `Status :: {status, Pid, {module, Module :: module()}, [SItem]}`
  where `Module` is the second argument to `sys:handle_system_msg/6`.
  The behaviour modules (`gen_server`, `gen_statem`, `gen_event`,
  `supervisor`) all call `handle_system_msg` with their *own* module
  name. A `gen_server` started from `my_app_worker` reports
  `module = gen_server`, not `my_app_worker`. The callback module
  shows up inside `Misc` after `format_status/2` runs, when the
  callback exports it. `erly-sys`'s `SysStatus.module` rustdoc and
  scope doc both said "the callback module atom" for ages -- the
  constructed-input tests author-chose the value (e.g. `atom("mod")`),
  matching the decoder's expectation circularly; the realotp test
  loaded a real `gen_server` callback and immediately surfaced the
  divergence.
- **Mitigation:** `crates/erly-sys/src/types.rs` `SysStatus.module`
  rustdoc and `docs/crates/erly-sys.md` *Notes on design choices*
  now name the behaviour set explicitly with the spec cite. The
  realotp test in `crates/erly-sys-blocking/tests/realotp.rs`
  (`sys_blocking_suspend_resume_against_real_otp`) loads a real callback
  module and asserts on the actual `module` value -- locks the
  understanding in. Future codecs that wrap a behaviour-introspection
  BIF should run a similar realotp validation pass over the decoded
  fields before declaring the codec's claims correct.
- **Real upstream bug?** No -- the OTP behaviour is correct; the docs are
  clear if you read the spec. The footgun is for tool builders who
  read the field name (`module`) and assume "callback module."

### Supervisors trap exits; gen_servers don't

- **Audit:** building a test fixture that spawns a supervisor via
  `proc_lib:spawn_link` / `erlang:spawn_link` (or any pattern where
  a temporary parent process calls `supervisor:start_link`)? Is the
  parent staying alive after `start_link` returns, or does it
  immediately exit `normal`?
- **What bit us:** building a realotp test for the destructive
  supervisor verbs, the natural pattern is "spawn a process, have it
  call `supervisor:start_link`, return." That works for `gen_server`
  fixtures -- the gen_server doesn't trap exits, so the parent
  exiting normal doesn't propagate. It silently fails for
  supervisors: `supervisor:start_link` links the supervisor to the
  caller, supervisors trap exits, and a `{'EXIT', Parent, normal}`
  message triggers shutdown. The supervisor registers (so a
  `register/2` query confirms it exists) and then immediately shuts
  down when the spawn'd parent returns. The race window is small
  enough that some queries land on the live supervisor and some on
  the corpse.
- **Mitigation:** test fixtures that spawn a supervisor must keep
  the parent alive after `start_link` returns. The
  `start_and_block` pattern -- parent blocks in `receive after
  infinity -> ok end` after `start_link` returns -- is the right
  shape. See `crates/erly-supervisor-blocking/tests/realotp.rs`
  (`supervisor_blocking_destructive_verbs_against_real_otp`) for the
  canonical example. Production erly code that builds supervisors
  on the peer side (none yet, but the future
  `erly-cluster-mutate::application:start/1` family will) needs
  the same awareness.
- **Real upstream bug?** No -- the behaviour is documented; the
  asymmetry between gen_server (doesn't trap) and supervisor
  (traps) is by design.

### `timer:sleep(infinity)` is wrong as a supervisor child start MFA

- **Audit:** writing a `ChildSpec` for a test fixture where you
  want a long-lived worker that does nothing? Reaching for
  `{timer, sleep, [infinity]}` as the start MFA?
- **What bit us:** the supervisor's contract for the child start
  function is `{ok, Pid} | {ok, Pid, Info} | ignore | {error,
  Reason}`. The supervisor spawns the worker by *calling* the MFA
  and expects the return value to be one of those. `timer:sleep/1`
  blocks; it never returns. The supervisor process itself sits
  inside the worker's start frame, never gets to `{ok, Pid}`,
  hangs the entire start_link. Looks innocuous because there's no
  visible crash, just an unresponsive supervisor.
- **Mitigation:** test fixtures use `proc_lib:spawn_link` + an
  explicit blocking receive as the worker, returning `{ok, Pid}`
  via the start function. See
  `crates/erly-supervisor-blocking/tests/realotp.rs`'s child-spec
  construction. Future workspace code that builds child specs
  programmatically (the `erly-supervisor::start_child/2` work
  blocked on typed `ChildSpec`) should validate the MFA's return
  shape contract at construction time, not at start_link time.
- **Real upstream bug?** No -- the contract is in the docs; reaching
  for `timer:sleep` is the operator-error shape, not an upstream
  ambiguity.

### `rpc:call` retry against `start_link` is non-idempotent

- **Audit:** doing client-side retry of an RPC that registers a
  process (`start_link`, `register/2`, `gen_server:start_link`)?
  Have you considered the case where the first call succeeds on
  the peer but the reply gets lost (dist closed, timeout)?
- **What bit us:** the realotp test for the supervisor destructive
  verbs originally used a retry loop around `rpc:call(Node,
  Module, start_link, [])`. If the first call succeeded on the peer
  (process registered) but the reply got lost in transit, the retry
  fired `start_link` again -- which returned `{error,
  {already_started, Pid}}`. The first reply that came back wasn't
  the value the caller asked for. The pattern looks robust against
  transient dist failures but turns a one-shot register into a
  poison call on retry.
- **Mitigation:** the realotp test switched to `erlang:spawn` (which
  is idempotent at the RPC level -- each call spawns a fresh
  process -- and lets the test pattern-match `{ok, Pid}` vs
  `{already_started, _}` on the supervisor's known-registered name
  via `whereis/1`). General principle: process-registering RPCs
  need either (a) no retry, (b) an idempotency-key shape upstream,
  or (c) the caller observes the registry state before deciding
  whether to retry. Future client-side retry helpers in
  `erly-rpc` should classify the wrapped BIF and refuse retry on
  registering verbs by default.
- **Real upstream bug?** No -- this is a general distributed-systems
  shape, not an OTP-specific bug.

## Wire-format ref encoding

### OTP encodes ref classification via word count but normalizes trailing zeros for value identity

- **Audit:** does any code that constructs / normalises / compares `Reference`
  values touch the `ids` slice length? Does it strip trailing zeros, pad to a
  fixed length, or otherwise change the count?
- **What bit us:** `erly-symbols::Ref::new` originally stripped trailing zero
  ids before storing. OTP does treat
  `Ref::new(n, c, &[1, 2])` and `Ref::new(n, c, &[1, 2, 0, 0, 0])` as equal
  values, but it still uses the encoded word count to classify ref types:
  - **3 words**: ordinary reference (`erlang:make_ref/0`).
  - **5 words on 64-bit** (`ERTS_PID_REF_NUMBERS = ERTS_REF_NUMBERS + 2`, per
    `erts/emulator/beam/erl_term.h:775`): alias-bearing reference where
    `refn[3] | (refn[4] << 32)` encodes the alias-owner pid as a 64-bit value.
    When the owner pid is small, `refn[4]` is zero -- stripping it turns a
    valid 5-word alias-pid-ref into an invalid 4-word ref.
  - **4 words on 32-bit** (same encoding, single-word pid).
  - Magic refs follow a similar pattern with a different marker bit in
    `refn[1]`.
  When `erly-node-blocking`'s `reply_gen_call` round-tripped an OTP-allocated
  alias-pid-ref with `refn[4] = 0`, the strip produced a 4-word ref on the
  outbound wire. OTP's `erts_pid_ref_lookup` (per
  `erts/emulator/beam/erl_bif_unique.h:259-277`) rejects refs whose `len !=
  ERTS_PID_REF_NUMBERS` with `am_undefined`, and `erts_proc_sig_send_dist_altact_msg`
  drops silently at `erl_proc_sig_queue.c:2329`. Result: every `gen_server:call`
  reply timed out without error. Took several focused debugging hours plus
  capturing actual wire bytes to localize.
  Round-trip unit tests in `erly-erldist` did NOT catch this because both
  encode and decode used the same strip; erly-side symmetry hid the
  erly/OTP asymmetry.
- **Mitigation:** separate encoded shape from value identity.
  `erly-symbols::Ref::new` preserves `ids.len()` exactly and `ids()` returns
  those words verbatim, so ETF can re-encode a 5-word pid-ref as five words.
  `PartialEq`, `Hash`, and `Ord` ignore only a trailing zero suffix. This
  matches OTP 29's exact-equality `ref_common` and compound-term comparison
  in `erts/emulator/beam/utils.c`: equal refs remain one `HashMap` or
  `BTreeMap` key even if their encodings have different word counts.
  OTP's `phash2` also agrees across these equal forms; the representation-
  oriented `erts_debug:internal_hash` does not, and is not the model for
  Rust's `Hash` because Rust requires equal keys to hash equally.
- **General principle:** wire-format types whose semantics OTP encodes via
  bit-pattern or length conventions MUST be round-tripped against real OTP,
  not just against our own encoder/decoder. The asymmetric-failure pattern
  here (erly round-trip works, OTP round-trip silently drops) is exactly
  what differential testing is for.

## Native code coverage (`code:` BIFs, OTP 27+)

### `cover:stop/1` takes a *node*, not a module -- and OTP has no per-module uncover at all

- **Audit:** are you building a per-module "revert cover instrumentation"
  teardown? Did you reach for `cover:stop(Module)` or `cover:uncover/1`?
- **What bit us:** `cover:stop/1`'s spec is
  `stop(Nodes) when Nodes :: node() | [node()]`
  (`lib/tools/src/cover.erl`, the `stop/1` clauses directly below
  `stop/0`), and its first clause is `stop(Node) when is_atom(Node) ->
  stop([Node])`. A module atom is an atom, so `cover:stop(my_module)`
  type-checks and gets routed as "stop cover on a node named
  `my_module`" -- no error at the call site, no instrumentation
  reverted. `cover:uncover/1` does not exist at any arity. The
  teardown-shaped entries in the module's `-export` attribute are
  `reset/0`, `reset/1`, `flush/1`, `stop/0`, `stop/1`, and
  `local_only/0` -- and nothing *anywhere* in that export list (which
  runs to some four dozen functions, mostly the `compile*` /
  `analyse*` / `export`-`import` families) unloads a single module.
  `reset/1` zeroes a module's counters but leaves it cover-compiled.
  The only real "undo" is `cover:stop/0` (whole server, all modules) or
  reloading the original module yourself via `code:purge/1` +
  `code:load_file/1`.
- **Mitigation:** both of erly's coverage paths now route to their own
  teardowns and neither calls into OTP's `cover` at all -- the
  compiled companion's import table no longer references the `cover`
  module. The form-patch path (erly's own instrumentation, counters in
  `persistent_term`) uses `CleanupAction::CoverUncover { module,
  original_beam }` -> `erly_companion:cover_uncover/2`, which reloads
  the captured original `.beam` and erases the `{cover, Module}`
  counter ref. The native path (`code:set_coverage_mode/1`, OTP 27+)
  is node-global, so a per-module teardown was never meaningful for
  it; it uses a single `CleanupAction::SetCoverageModeNone` ->
  `code:set_coverage_mode(none)`. The companion previously shipped
  `do_action({uncover, M}) -> cover:stop(M)`, which reverted nothing
  on either path; the anchor's action set was reshaped to remove it
  (companion protocol vsn 6).
- **Real upstream bug?** No -- `stop/1` is documented as taking nodes,
  and `node()` being an alias for `atom()` means the guard cannot
  distinguish a module from a node name. Surprising, not defective.

### Elixir modules carry `:elixir_erl` debug_info, not Erlang abstract forms -- convert via the backend's `debug_info(erlang_v1, ...)` callback

- **Audit:** does your form-patch / AST path assume a module's `Dbgi`
  `abstract_code` is Erlang abstract format? Are you pointing it at Elixir
  (or Gleam-via-Elixir-tooling) beams?
- **What bit us (verified, Elixir 1.19 / OTP 28.3):** the `Dbgi` chunk is
  `{debug_info_v1, Backend, Data}`. For Erlang `Backend = erl_abstract_code`
  and `abstract_code` is the Erlang form list directly. For Elixir
  `Backend = elixir_erl` and `Data` is Elixir's own representation -- NOT
  Erlang forms, so `erly_erl_ast::parse_forms` cannot consume it. To get
  Erlang forms you must invoke the backend's documented callback:
  `Backend:debug_info(erlang_v1, Module, Data, [])` -> `{ok, Forms}`. That
  call requires the `elixir` application to be loaded -- it works on the
  target Elixir peer (where `elixir_erl` is on the code path) but NOT in a
  bare `erl`/escript. So the Elixir forms conversion is a peer-side RPC, not
  a client-side erly operation.
- **Mitigation:** `erly-cover-blocking`'s form-patch detects
  `DebugInfo::Elixir` and obtains Erlang forms via a peer-side RPC through
  the backend callback, then runs the same instrument -> print -> recompile
  flow. The converted forms recompile cleanly (verified). See
  `crates/erly-cover-blocking/src/form_patch.rs`.

### `+line_coverage` alone STRIPS `abstract_code` from `Dbgi` -- form-patch needs `+debug_info`

- **Audit:** does your form-patch / AST-rewrite path read a module's
  `abstract_code` from the `Dbgi` chunk? Are you pointing it at beams that
  might be compiled with `+line_coverage` (the native line-coverage flag) but
  WITHOUT `+debug_info`?
- **What bit us (verified OTP 28.3):** compiling with `+line_coverage` alone
  leaves the `Dbgi` `abstract_code` chunk as `no_abstract_code`. Form-patch
  coverage (`erly-cover-blocking`) reads abstract forms from `Dbgi`, so it cannot
  instrument such a module -- it surfaces `InstrumentationFailed { reason:
  "Dbgi chunk is empty" }`. The flags coexist if BOTH are passed
  (`+debug_info +line_coverage` -> abstract_code present), but `+line_coverage`
  by itself does not imply `+debug_info`. Verified:
  - `[debug_info]`               -> abstract_code present
  - `[line_coverage]`            -> abstract_code **none**
  - `[debug_info, line_coverage]`-> abstract_code present
  More broadly, the default `erlc` (no flags) also strips abstract_code, so
  production beams typically have none and form-patch cannot touch them -- this
  is a deployment reality, not just a test-fixture quirk.
- **Mitigation:** `erly-cover-blocking`'s form-patch surfaces the empty-Dbgi case
  as a typed `InstrumentationFailed` rather than fabricating coverage; its
  realotp fixtures compile the form-patch worker with `+debug_info`
  (`prepare_covworker_debug_info`), separate from the native fixtures'
  `+line_coverage` build. Consumers must point form-patch at debug_info-bearing
  beams. See `crates/erly-cover-blocking/src/form_patch.rs`.

### `code:get_coverage/2` takes a Level, not the coverage Mode -- and the module must be loaded AFTER `set_coverage_mode`

- **Audit:** are you (a) passing the `function_counters` / `line_counters`
  mode atom as the first arg to `get_coverage/2`, and (b) surveying modules
  that were already loaded before `code:set_coverage_mode/1` was called?
- **What bit us:** the native coverage path conflated two separate axes.
  `code:set_coverage_mode(Mode)` takes `Mode ::
  none | function | function_counters | line | line_counters | cover_id_line`.
  But `code:get_coverage(Level, Module)` takes `Level :: function | line`
  ONLY -- never `function_counters` / `line_counters`. Passing the counters
  mode atom as the level raises `badarg`. The granularity comes from `Level`;
  whether you get booleans or integer counts is decided by the active `Mode`.
  Verified on OTP 28.3:
  - mode `function`        + `get_coverage(function, M)` -> `[{{F,A}, boolean()}]`
  - mode `function_counters` + `get_coverage(function, M)` -> `[{{F,A}, integer()}]`
  - mode `line`            + `get_coverage(line, M)`     -> `[{Line, boolean()}]`
  - mode `line_counters`   + `get_coverage(line, M)`     -> `[{Line, integer()}]`
  The reply is a BARE proper list, not `{ok, List}`. The line-level key is a
  bare `Line :: integer()`, not `{F, A, Line}`.
  Second trap: a module is only instrumented if it is (re)loaded WHILE a
  coverage mode is active. `set_coverage_mode/1` does not retroactively
  instrument already-loaded modules. `get_coverage(function, lists)` on a
  boot-loaded `lists` raises `badarg`; over rpc this surfaces as an
  `{'EXIT', {badarg, _}}` 2-tuple, easily mis-decoded as an unexpected reply.
  Sticky stdlib modules cannot even be reloaded to instrument them
  (`code:load_file(lists)` -> `{error, sticky_directory}`). So native
  coverage realistically covers modules the consumer loads after the session
  begins -- `ModuleFilter::All` over the pre-loaded set is largely empty.
- **Mitigation:** `erly-cover-blocking`'s native path maps mode -> level
  (`function`/`line`) for `get_coverage`, decodes the bare list per-level, and
  treats per-module not-instrumented replies as `NotCovered` (skip in the
  best-effort survey, not a hard error). The not-instrumented shape depends on
  the call path:
  - **Over `rpc:call` (rex path, i.e. `ClusterCoverSession::survey`):** the rex
    server wraps the remote exception as `{badrpc, {'EXIT', {badarg, _}}}`.
    This is the shape the cluster survey sees in practice. `parse_get_coverage`
    recognises it via the `is_exit_badarg` helper.
  - **Direct-call path:** `{'EXIT', {badarg, _}}` or `{error, _}` can also
    appear. These are preserved for completeness.
  A `{badrpc, <other>}` (e.g. `{badrpc, nodedown}`) is NOT mapped to
  `NotCovered`; it surfaces as `UnexpectedReply` to avoid hiding genuine
  surprises. See `crates/erly-cover-blocking/src/native.rs::parse_get_coverage`
  and `is_exit_badarg`; the realotp suite loads a fresh module after `begin`
  rather than surveying boot-loaded stdlib.

## Rust ecosystem libraries

### `thiserror` treats any field literally named `source` as an error source

- **Audit:** are you naming a `String` (or any non-`std::error::Error`) field
  `source` in a `#[derive(Error)]` enum variant?
- **What bit us:** `thiserror`'s `#[derive(Error)]` interprets a field named
  `source` (no explicit `#[source]` attribute needed) as the error chain
  source and emits `AsDynError::as_dyn_error(self.source)`. If the field type
  is `String` (not `impl std::error::Error`), the impl fails to compile with
  a confusing trait-bound error pointing at the derive macro, not the field.
  Bit us in the chunk-1 `NodeError::HandshakeFailed` / `ConnectFailed`
  variants when the scope doc declared `source: String` -- the implementer
  worked around by renaming the field to `reason`, and the scope-doc
  declarations had to follow. Same drift surfaced in `erly-cover-blocking.md`'s
  `InstrumentationFailed` variant during the post-Wave-4 sweep.
- **Mitigation:** use `reason: String` (or similar) for descriptive-string
  slots; reserve `source` for typed `impl Error` types where the error-chain
  semantic is what you want. See `crates/erly-node-blocking/src/error.rs` for the
  pattern. Scope docs declaring `NodeError`-style variants should mirror
  this naming convention.

### Rust's `f64::from_str` returns `Ok(inf)` on overflow, not `Err`

- **Audit:** are you porting a C `strtod` / `sscanf("%lf")` path, or otherwise
  feeding `str::parse::<f64>()` output into something that refuses non-finite
  values (`EtfFloat`, ETF `NEW_FLOAT_EXT`, `ei_encode_double`)?
- **What bit us:** `"1.0e999".parse::<f64>()` is `Ok(f64::INFINITY)`, not
  `Err`. A prefix-shortening loop that treats `Err` as "shorten and retry"
  therefore accepts the whole run and hands infinity onward. In
  `erly-ei-term`'s `strtod_value` that infinity reached
  `EtfFloat::try_from(value).expect("pdigit float is finite")` and panicked --
  on the public `parse_term` API, on caller-supplied bytes, for a seven-byte
  input. The comment justifying the `expect` reasoned about which *literals*
  `pdigit` admits and never considered overflow of an admitted literal.
  C `strtod` behaves the same way (`HUGE_VAL` plus `ERANGE`, and `sscanf`
  still reports success), so the divergence is not with C -- it is with the
  assumption that a parse failure shows up as a parse failure.
- **Real upstream bug?** No -- both Rust and C document the behaviour. The
  footgun is that neither surfaces it through the `Result`.
- **Mitigation:** check finiteness explicitly at the boundary rather than
  relying on the parse to fail. `crates/erly-ei-term/src/scan.rs`
  (`strtod_value`) returns `ParseErrorKind::BadFloat`, which is parity with
  `ei`: `ei_encode_double` returns `-1` for any non-finite input
  (`lib/erl_interface/src/encode/encode_double.c`, "Erlang does not handle
  Inf and NaN").

### `Runtime::block_on` on a multi-thread tokio runtime polls the future off-worker

- **Audit:** are you driving latency-sensitive I/O -- or measuring it -- from
  `runtime.block_on(...)` on a multi-thread runtime, rather than from inside a
  spawned task? Does a benchmark you are about to draw a conclusion from do
  this?
- **What bit us:** `Runtime::block_on` runs the future on the **calling**
  thread. On a multi-thread runtime that thread is not a worker and never owns
  the tokio I/O driver, so every socket readiness event has to cross threads: a
  worker blocks in `epoll_wait`, wakes, and futex-wakes the blocked `block_on`
  thread. On the `erly-erldist-tokio` small-message round trip that is 1.93
  voluntary context switches per round trip and **58.8%** of the latency; the
  identical future reached through `tokio::spawn` on the identical runtime
  records 0.000. It is invisible to the obvious control, too -- varying
  `worker_threads` across 1, 2, 4 and 24 does not move it, because the
  `block_on` thread is not a worker at any of them.

  What it cost: ADR 0037 measured this shape, attributed the 58% to "the
  multi-thread scheduler park path itself," declined an `io_uring` backend on
  that decomposition, and promoted a whole deferred crate
  (`erly-erldist-tokio-local`) on the strength of it. ADR 0038 had to withdraw
  the decomposition and the crate. The decline survived, re-derived on a
  measured syscall share that never depended on the number.

  A separate trap in the same area, and it is *not* what misled ADR 0037.
  `/proc/self/status` reports the **thread-group leader** -- the main thread --
  because `/proc/self` resolves to `/proc/<tgid>`. It is not the calling
  thread, which is `/proc/thread-self/status`, and it is not the process total.
  Verified directly: a spawned thread that has just made 200 voluntary switches
  reads 200 from `/proc/thread-self/status` and main's 2 from
  `/proc/self/status`. For a process total, sum `/proc/self/task/*/status`.

  ADR 0037 read `/proc/self/status` and got correct numbers anyway, because
  both of its shapes drove the work from the calling thread and that thread was
  main. Its error was the inference, not the instrument. The instrument bites
  the moment a shape runs its work on a worker -- which is exactly what ADR
  0038 added -- and it then credits that shape main's idle count, making the
  `block_on` shape look like the only one that parks.
- **Real upstream bug?** No -- tokio documents that `block_on` runs the future
  on the current thread. The footgun is that the cost is invisible, the shape
  is the natural one to reach for in a benchmark or a synchronous `main`, and
  the symptom (thread parks) misattributes to the scheduler.
- **Mitigation:** spawn the driver. `docs/crates/erly-erldist-tokio.md`
  "Runtime stance" carries the guidance with both shapes side by side;
  `crates/erly-erldist-tokio/benches/dist_rtt.rs` keeps `tcp` (block_on) beside
  `tcp_spawned` so the price stays visible, and ADR 0038 carries the evidence.
  Any future runtime-level measurement in this workspace states its driver
  placement and measures the spawned shape before concluding anything about the
  scheduler.

### `bitvec` 1.0.1 panics instead of erroring on a malformed `BitSeq`, and Gleam 1.16.0 pins that version

- **Audit:** are you deserializing a hand-built, fuzzed, or otherwise
  untrusted `BitSeq` / `BitSlice` / `BitVec` through a `bitvec` that
  resolves to 1.0.x? Which lockfile decides that -- yours, or the
  pinned Gleam compiler's?
- **What bit us:** `BitSeqVisitor::assemble` in `bitvec` 1.0.1
  (`src/serdes/slice.rs:210-218`) ends with

  ```rust
  (self.func)(data, head, bits as usize).map_err(|_| todo!())
  ```

  `func` returns `Result<Out, BitSpanError<T>>`, and every way that
  can fail is reachable from the wire: a `head` index past the
  element width, a `bits` count that overruns the deserialized
  data, a region longer than `BitSlice`'s maximum. The `todo!()`
  turns each of them into a panic on the deserialization path
  rather than a `serde` error the caller can handle -- the same
  shape as the `expect` in `erly-ei-term`'s `strtod_value` above,
  in someone else's crate.
- **Real upstream bug?** Yes, and already fixed: 1.1.1 replaced the
  `todo!()` with `E::custom(format_args!("invalid BitSeq: {e:?}"))`
  (`src/serdes/slice.rs:213-225`). Nothing to file.
- **Mitigation:** N/A for erly's own code -- no erly crate depends on
  `bitvec`. It arrives only under `erly-gleam-cache`'s `gleam-core`
  dev-dependency (directly, and again through `sourcemap`), and the
  erly workspace lockfile unifies on 1.1.1, which has the fix. The
  entry is here because Gleam 1.16.0's own `Cargo.lock` pins 1.0.1,
  so the *pinned compiler binary* still aborts where it should
  return an error, and because a future `bitvec` pin in this
  workspace would silently reintroduce it. Check the resolved
  version, not the requirement, before feeding it untrusted bytes.

## Gleam codegen and module names

### Gleam applies its atom escaper to remote calls but not to the `-module` attribute

- **Audit:** are you reproducing, or asserting against, how a Gleam
  module name reaches the BEAM? Are you assuming Gleam's own output is
  always assemblable Erlang?
- **What bit us (Gleam 1.16.0, verified by building the projects):**
  Gleam mangles a module name with `module_erlang_name/1` --
  `gleam_name.replace("/", "@")`, `compiler-core/src/build.rs:414` --
  and that is the *whole* rule. Four sites emit the mangled name, and
  only one of them escapes it:
  - the `-module` attribute (`compiler-core/src/erlang.rs:162-165`,
    via `ast::Module::erlang_name`, `compiler-core/src/ast.rs:67`) --
    **unescaped**;
  - the `.erl` artefact file stem (`compiler-core/src/codegen.rs:42`,
    via `build::Module::erlang_name`, `compiler-core/src/build.rs:325`)
    -- unescaped, which is correct, it is a file name;
  - the `.cache` artefact file stem (`CacheFiles::new`,
    `compiler-core/src/build/package_loader.rs:1809-1810`) --
    unescaped, and the one site that does **not** call
    `module_erlang_name/1`: it has its own inline
    `module_name.replace("/", "@")`;
  - a remote call in another module
    (`compiler-core/src/erlang.rs:2239` for a `ModuleSelect` call,
    `module_fn_with_arguments/4` at `:2136-2147` for the other
    shapes) -- routed through `atom_string/1`
    (`compiler-core/src/erlang.rs:646`) and so through
    `escape_atom_string/1` (`:668`).

  So a single-segment module named after an Erlang reserved word
  emits `-module(div).` and erlc refuses the file. Gleam does not
  catch it: `validate_module_name/1`
  (`compiler-core/src/analyse.rs:1741`) only rejects *Gleam* keyword
  segments, and `div` / `after` / `receive` / `cond` / `rem` / `band`
  / `query` are not among them. Multi-segment names are safe, since
  `helper@div` is not a reserved word.

  Two practical traps when writing an oracle against this. First, you
  cannot build a Gleam fixture for the escaping-required case, so a
  corpus generated from the compiler cannot reach it -- do not read
  that absence as "the rule does not apply there." Second, reading
  three of those four sites back out of a build is *one* witness of
  the rule, not three: they all call `module_erlang_name/1`, so their
  agreement is true by construction and would survive the rule being
  wrong. Only the `.cache` stem is a second derivation. Our own
  `gleam_module_oracle` claimed three independent columns for a while
  on exactly this mistake.
- **Real upstream bug?** Yes -- recorded in `docs/upstream-issues.md`.
- **Mitigation:** `erly-symbols` decides quoting on the *joined* atom
  (`write_joined_atom_name` in `crates/erly-symbols/src/atom_quoting.rs`),
  so it renders `'div'` and `helper@div` correctly, which is what
  OTP's own `erl_scan` rules require and where erly and Gleam diverge
  in erly's favour. The corpus limit is stated in
  `crates/xtask/oracles/gleam-module/inputs.toml` and in
  `docs/crates/erly-symbols.md` rather than left implicit, and
  `crates/xtask/src/oracle/gleam_module.rs` records the `.cache` stem
  as a fourth column so the oracle carries a real cross-check rather
  than the same answer read three ways.

### Gleam module names are narrower than Erlang atoms, which bounds what an oracle can cover

- **Audit:** are you generating a Gleam corpus and wondering why
  uppercase / leading-digit / leading-underscore module names silently
  do not appear in the build output?
- **What bit us:** `GleamFile::iterate_files_in_directory` skips any
  source file whose path does not match
  `^([a-z][_a-z0-9]*(/|\\))*[a-z][_a-z0-9]*\.gleam$`
  (`is_gleam_path/2`,
  `compiler-core/src/build/package_loader.rs:1780`). The file is not an
  error -- it is dropped with an `InvalidSource` *warning*
  (`compiler-core/src/warning.rs:254`) and the build succeeds without
  it. A generator that reads artefacts back by name then reports "no
  artefact for input X" rather than "Gleam refused X."
- **Real upstream bug?** No -- the narrowing is deliberate and
  documented in the warning text.
- **Mitigation:** `crates/xtask/src/oracle/gleam_module.rs` validates
  every curated input against the same predicate before writing the
  project, so an out-of-range input fails generation with a message
  naming the rule instead of failing later as a missing artefact.

## Conventions

- Each entry is a level-3 heading under the relevant domain.
- Sections per entry: Audit (one-line question), What bit us, Mitigation.
- "Mitigation" cites the specific file path; "N/A: documented only"
  if the mitigation lives only in this doc or `docs/upstream-issues.md`.
- When a footgun gets resolved upstream and our mitigation is no
  longer needed, leave the entry but add a "Resolved upstream:" line
  with version + link. Do not delete -- the historical context helps
  future maintainers reading old code.
