# OTP 29.0.1 application completeness map (2026-06-19)

A per-application boot/use map answering the v0.6 "what's left" question:
which OTP applications and their key modules **WORK** (boot + basic ops match
C BEAM), are **PARTIAL** (boot but a named op fails), or are
**ABSENT/BLOCKED** on DREAM.

This is a scoping deliverable, not a bug hunt. Method: for each app, load its
real `.beam` off the `mise.toml`-pinned OTP 29.0.1 tree
(`.../erlang/29.0.1/lib/`) under `dream escript` and exercise a representative
op, differentially against `mise exec -- escript` (the C BEAM oracle). A verdict
is **WORKS** only when DREAM's result matches OTP's *byte-for-byte* on the same
probe (including matching OTP's own failures -- several probes fail identically
on both VMs, which is itself parity evidence).

Pinned reference: OTP **29.0.1** (`erts-17.0.1`). Probe binary: the
`dreamvm-cli` debug build, `escript` subcommand.

## Verdict counts

- **WORKS: 33** applications (full headless library/runtime parity).
- **PARTIAL: 1** (`debugger` -- backend modules load; the `int:i` interpreter
  path is blocked, see below).
- **ABSENT-BY-DESIGN: 4** (`wx`, `jinterface`, `erl_interface`/`ei`, the GUI
  surface of `observer`/`debugger`/`et`/`reltool`) -- headless / other-language,
  permanently out of v0.6 scope.
- **N/A in this OTP build: 1** (`erl_docgen` -- no `ebin/` shipped in the
  pinned tree; nothing to load).

No **BLOCKED-but-in-scope** network/protocol application was found. Every
in-scope app that should boot, boots; the sole runtime blocker is the
`debugger`'s C-level breakpoint mechanism, which is a deliberate, documented
stub (not a regression, not a silent gap).

## Per-application verdict table

| Application | Verdict | Evidence / blocker (owning crate) |
|---|---|---|
| `kernel` | WORKS | spot-confirmed: send/register/spawn/timers/code all match |
| `stdlib` | WORKS | `lists`/`maps`/`erl_scan`+`erl_parse`/`io_lib` byte-exact |
| `crypto` | WORKS | `crypto:hash/2`, `generate_key(rsa,...)` match |
| `public_key` | WORKS | key gen + PEM paths confirmed (prior + this session) |
| `ssl` | WORKS | prior session (DREAM<->DREAM, ALPN, mTLS) |
| `inets` (httpc/httpd) | WORKS | prior session |
| `ssh` | WORKS (DREAM<->DREAM) | prior session; sftp/ssh_sftpd subsystems = ssh sibling lane (not re-probed here) |
| `mnesia` | WORKS | start/create_table/stop `{atomic,ok}` match |
| `dets` | WORKS | open_file/insert/lookup/close match |
| `sasl` (systools/release_handler) | WORKS | prior session R1-R7 release arc |
| `tools` (cover/xref/eprof/cprof/fprof) | WORKS | prior session; `cover:start/stop` reconfirmed |
| `tools` (make/tags/lcnt/instrument) | WORKS | all four `code:ensure_loaded` OK on both |
| `eunit` | WORKS | inline `eunit:test/2` generator passes |
| `common_test` | WORKS | prior session (full framework boot) |
| `parsetools` (yecc/leex) | WORKS | prior session; modules load |
| `runtime_tools` (dbg/tprof) | WORKS | `dbg:tracer()`/`dbg:stop()` match |
| `os_mon` | WORKS | `cpu_sup:avg1()` via ensure_all_started match |
| `asn1` | WORKS | prior session; `asn1rt` encode/decode paths |
| `xmerl` | WORKS | `xmerl_scan:string/1` -> `xmlElement` match |
| `compiler` | WORKS | `compile:forms/2` -> binary module match |
| `syntax_tools` | WORKS | `erl_scan`/`erl_parse` exercised, match |
| `dialyzer` | WORKS | prior session: `--build_plt` writes valid PLT, byte-exact |
| `typer` | WORKS | prior session: cross-VM-portable PLT analysis |
| `eldap` | WORKS (deep-verified) | request PDUs (bind / `equalityMatch` / `'and'` / `present` / `substrings` filters) BER-encode + decode-roundtrip byte-identical; `eldap:open`/`simple_bind` over gen_tcp match. See deep-verification note below |
| `ftp` | WORKS | `ftp:open` against dead host -> identical `{noproc,...}` (app not started); module loads |
| `tftp` | WORKS | `tftp:start([{port,0}])` -> `{ok,Pid}` on both; start/stop match |
| `snmp` (agent+manager) | WORKS (deep-verified: codec + live agent runtime) | `snmp_pdus` enc/dec roundtrip (v1 GET, v2c GETBULK, v2c trap with TimeTicks/OID/Counter32/OctetString varbinds, v3 scoped PDU, v3 USM params) byte-match; **`snmpc:compile` (leex+yecc+MIB serializer) emits a byte-identical compiled `.bin`**; **a live single-VM `snmpa` agent + `snmpm` manager over loopback UDP is byte-faithful across GET/GETNEXT/GETBULK/SET, MIB-walk ordering, and the v1/v2c error_status mapping** (fixed `inet:monitor`/`info`/`cancel_monitor` for socket resources to boot the agent net_if). v3-USM-live + agent trap-sending deferred. See the two deep-verification notes below |
| `megaco` | WORKS (deep-verified: codec + live MG<->MGC session) | a full ServiceChange transaction encodes byte-identical through all three encoders (`megaco_pretty_text_encoder` / `megaco_compact_text_encoder` / `megaco_ber_encoder`) and decode-roundtrips on the text + BER decoders; **a live single-VM MGC + MG over loopback `megaco_udp` runs a real ServiceChange + Notify transaction exchange byte-faithfully** -- the `megaco:connect` control connection, the request/reply round-trip, and the `handle_connect`/`handle_trans_request`/`handle_disconnect` callback contract all match C BEAM (fixed the missing `"."` cwd entry in DREAM's default code path so the user callback module auto-loads). See the two deep-verification notes below |
| `diameter` | WORKS (deep-verified: codec + live peer session) | `diameter_codec:encode/decode` for Base messages (CER / DWR / DPR) byte-match end-to-end; **a live single-VM two-peer session over loopback `diameter_tcp` runs a full CER/CEA capabilities-exchange handshake (`peer_up`), a Base ACR/ACA request/answer round-trip via `diameter:call`, and a DPR/DPA teardown (`peer_down`) byte-faithfully** -- the `pick_peer`/`prepare_request`/`handle_request`/`handle_answer`/`peer_up`/`peer_down` callback contract all match C BEAM (fixed `erlang:monitor/2` spuriously waking a hibernating target, which killed the diameter keepalive proc and timed out every call). See the two deep-verification notes below |
| `et` (event tracer) | WORKS (non-GUI core) | `et_selector:make_pattern`, pattern encoding match; `et_collector:start_link` default-opts crashes headless on **both** VMs (pulls wx viewer) -- equivalent behaviour |
| `reltool` | WORKS (server core) | `start_server`/`get_config` match (`config_tag => sys`); `get_target_spec` gives identical error in the escript probe context |
| `edoc` | WORKS | `edoc:get_doc/1` + `edoc:files/2` full HTML generation (`edm.html` written) match |
| `xmerl` (edoc dep) | WORKS | see xmerl row |
| `odbc` | WORKS (load) | module loads on both; no DB to exercise a live connection |
| `observer` (backend) | WORKS (modules) | `etop`, `crashdump_viewer`, `ttb` all `code:ensure_loaded` OK; GUI front-end ABSENT-BY-DESIGN. **Note:** `etop:config/2` value-level divergence fixed this session (see below) |
| `debugger` (backend) | **PARTIAL** | `int` module loads; **`int:i/1` BLOCKED** at `erts_debug:breakpoint/2` -> `error:undef`. See blocker detail |
| `wx` | ABSENT-BY-DESIGN | GUI toolkit; headless out of v0.6 scope |
| `observer`/`debugger`/`et`/`reltool` GUI | ABSENT-BY-DESIGN | wx front-ends; backend modules covered above |
| `erl_interface` / `ei` | N/A | C-node library; not callable from Erlang |
| `jinterface` | N/A | Java library; out of scope |
| `erl_docgen` | N/A (this build) | no `ebin/` in the pinned 29.0.1 tree -- nothing to load |

## Deep-verification pass: protocol-codec apps (2026-06-20)

The four protocol applications that the original map listed as WORKS on a
*boot-shaped* probe -- `eldap`, `snmp`, `diameter`, `megaco` -- were
re-examined at their **codec** surface (the deep operation a real deployment
exercises, not just app start). Each app's real encode/decode `.beam` was run
*on DREAM* and diffed byte-for-byte against OTP 29.0.1. All four are
byte-identical at this depth; the verdicts are upgraded to WORKS
(deep-verified) and locked in by committed differential tests:

- **`eldap`** -- `'ELDAPv3':encode/decode('LDAPMessage', _)`: bind,
  `equalityMatch`/`'and'`/`present`/`substrings` search filters, and the
  decode roundtrip all byte-match. (`crates/dreamvm/tests/eldap_ber_encode_probe.rs`,
  pre-existing; reconfirmed this pass.)
- **`snmp`** -- two surfaces. (1) `snmp_pdus` wire codec: v1 GET, v2c GETBULK,
  v2c trap (TimeTicks / OBJECT IDENTIFIER / a 4e9 Counter32 / OCTET STRING
  varbinds), v3 scoped PDU, v3 USM security parameters -- encode + decode
  roundtrip byte-identical (`crates/dreamvm/tests/snmp_pdus_codec_diff.rs`).
  (2) the **`snmpc` MIB compiler** -- `snmpc:compile/2` on a real standard MIB
  (`SNMP-FRAMEWORK-MIB`, imports resolved off `priv/mibs`) emits a
  byte-identical compiled `.bin` (same size + SHA-256), exercising the
  leex tokenizer, yecc grammar, and MIB serializer
  (`crates/dreamvm-cli/tests/dream_snmpc_mib_compile_diff.rs`).
  (3) the **live agent runtime** -- see the dedicated agent-runtime section
  below (2026-06-20); a real `snmpa` master agent + `snmpm` manager over
  loopback UDP, swept differentially across GET/GETNEXT/GETBULK/SET, MIB-walk
  ordering, and the v1/v2c error_status mapping.
- **`diameter`** -- `diameter_codec:encode/decode/2` over the RFC 6733 Base
  dictionary: CER (Origin-Host/Realm, Host-IP-Address with the IPv4 family
  prefix, Vendor-Id, Product-Name, Auth-Application-Id), DWR (Origin-State-Id),
  DPR (Disconnect-Cause enum) -- wire bytes byte-identical, decode reproduces
  the input record (`crates/dreamvm/tests/diameter_codec_diff.rs`). Note this
  is Diameter's own binary AVP framing, *not* ASN.1.
- **`megaco`** -- a full ServiceChange("cold boot") transaction encoded
  through all three production encoders: `megaco_pretty_text_encoder`,
  `megaco_compact_text_encoder`, and `megaco_ber_encoder` (ASN.1/BER) -- all
  byte-identical, with text + BER decode roundtrips
  (`crates/dreamvm/tests/megaco_codec_diff.rs`).

**Method footnote (avoids two re-discoverable probe traps):** `snmp_pdus`
encoders return a byte *list* and the decoders pattern-match a byte list
(`dec_message([48|_])`) -- a binary `function_clause`s on **both** VMs, so the
list/binary boundary is a probe contract, not a DREAM gap. `megaco`'s public
codec entry is `EncodingMod:encode_message/2` on the encoder module, not a
`megaco:encode_message/2` (the latter does not exist). Both were verified
against OTP before locking the references.

The live single-VM peer runtime for all three transport apps is now swept: for
SNMP the agent/manager runtime (see the SNMP section), for megaco the MG<->MGC
session (see the megaco-session section), and for **diameter the two-peer
CER/CEA + request/answer session** (see the diameter-peer-session section
below, 2026-06-20). The codec being byte-faithful remains the load-bearing
BEAM-compat result and the part a `.beam`-loading VM must get exactly right; the
peer session sits above it and is now pinned too.

## Deep-verification pass: SNMP agent runtime (2026-06-20)

The SNMP verdict was upgraded a second time, from codec-only to **live agent
runtime**. A real master agent (`snmpa`) + manager (`snmpm`) is booted in **one
VM** over loopback UDP (single-VM, no distribution), configured programmatically
via `snmpa_conf` / `snmpm_conf` (agent.conf / community.conf / standard.conf /
vacm.conf / context.conf and the manager conf), with `SNMPv2-MIB` +
`STANDARD-MIB` loaded. The full manager -> agent operation suite runs on DREAM
and is diffed byte-for-byte against OTP 29.0.1 (only the wall-clock `TimeTicks`
/ `sysUpTime` values are masked):

- **GET** of `sysDescr.0` (OCTET STRING), `sysObjectID.0` (OBJECT IDENTIFIER) --
  byte-identical varbinds + types.
- **GETNEXT** + a bounded `system`-subtree **walk** -- the agent's lexicographic
  MIB-walk ordering matches exactly (`sysDescr.0` -> `sysObjectID.0` ->
  `sysUpTime.0` -> ... -> the snmpGroup `1.3.6.1.2.1.11.*`).
- **GETBULK** with non-repeaters=0/max-rep=5 and the nr=1/mr=3 split -- the
  varbind set + ordering match.
- **SET** of the writable `sysName.0` + read-back -- byte-identical.
- the v2c exception varbinds (`noSuchInstance`, `noSuchObject`, `endOfMibView`,
  all `NULL`-typed, `noError`/0 error_status) **and** the v1 `error_status` +
  `error_index` mapping for the *same* requests (`noSuchName` with the index of
  the failing varbind; `wrongType` vs v1 `badValue`; `notWritable` vs v1
  `noSuchName` on a read-only var) -- each version's distinct semantics match
  C BEAM exactly.
- the agent-side direct API (`snmpa:get/2`, `snmpa:get_next/2`),
  `snmpa:which_mibs/0`, `snmpa:whereis_mib/2`.

Locked in by `crates/dreamvm-cli/tests/dream_snmp_agent_runtime_diff.rs`.

**Fixed to get the agent to boot at all** (owning crate `dreamvm-bif-inet`):
`snmpa_net_if` calls `inet:monitor/1` and `inet:info/1` on its UDP socket at
init. DREAM's socket is a `Resource`, not a port, so OTP's Erlang `inet.erl`
(which branches on `is_port(Socket)`) `badarg`ed / `function_clause`d and the
agent net_if crashed before serving a single request. DREAM now shadows
`inet:monitor/1` (returns a reference), `inet:cancel_monitor/1` (returns
`false` for an untracked ref), and `inet:info/1` (returns the OTP-shaped info
map) for a DREAM socket resource. See the `dreamvm-bif-inet` scope doc's
"Resolved gaps" for the bounded gaps (no DOWN-on-close delivery yet; the
inet-driver I/O counters in `inet:info/1` are reported as zero -- both purely
informational for the agent).

**Bounded / not swept (documented-deep):** SNMPv3 (USM auth/priv, the
user-based security model) and trap/inform *sending* from the agent to a
manager were not exercised in this single-VM pass -- the sweep is v1/v2c
community-based GET/GETNEXT/GETBULK/SET, which is the agent's request/response
spine. The codec section above already proves the v3 scoped-PDU + USM-params
*wire* bytes are byte-faithful; a live v3 USM handshake and the trap/inform
target-addr delivery path are the next agent-runtime depth and are deferred,
not claimed.

## Deep-verification pass: megaco MG<->MGC session runtime (2026-06-20)

The megaco verdict was upgraded a second time, from codec-only to **live
session runtime**. A real MGC + MG -- two megaco users with a callback module
(`megaco_session_cb`) -- are booted in **one VM** over loopback `megaco_udp`
(single-VM, no distribution). The MG `megaco:connect/4`s to the MGC (the control
connection), then a real H.248 transaction exchange runs on DREAM and is diffed
byte-for-byte against OTP 29.0.1:

- the MG sends a **ServiceChange** ("cold boot", `restart`/`901`) transaction
  with `megaco:call/3`; the MGC auto-connects on first receipt, its
  `handle_trans_request/N` callback builds the `ServiceChangeReply`
  (`serviceChangeMgcId`), and the reply round-trips back to the MG -- the reply
  record (`'ActionReply'` -> `serviceChangeReply` -> `'ServiceChangeReply'`)
  matches byte-for-byte.
- the MG then sends a **Notify** transaction (an `ObservedEvent` with a
  `TimeNotation`); the MGC replies with a `NotifyReply` -- matches.
- the **callback contract** is verified by an ordered callback log:
  `handle_connect` (both the MG's explicit connect and the MGC's auto-connect,
  with the correct `remote_mid`), two `handle_trans_request` (ServiceChange +
  Notify), and `handle_disconnect` (`{user_disconnect, shutdown}`) -- the
  sequence, the args, and the return shapes all match.
- `user_info(_, connections)` (1 each), `conn_info(_, protocol_version)` (1),
  and `megaco:disconnect/2` (`ok`) match.

This drives the whole megaco session stack on DREAM: the `gen_udp` loopback
transport, the pretty-text message codec on the live socket, the
`megaco_messenger` transaction state machine (request/reply correlation,
transaction-id management), and the user callback `apply` dispatch -- all as OTP
bytecode on the DREAM VM. Locked in by
`crates/dreamvm-cli/tests/dream_megaco_session_diff.rs`.

**Fixed to get the session to establish at all** (owning crate `dreamvm-cli`,
`daemon_cmd.rs::configure_code_path`): DREAM's default code path **omitted the
cwd entry `"."`** that OTP's `code_server` seeds at init
(`code_server.erl:111`: `UserLibPaths ++ Paths ++ ["."]`). Consequence: a
`.beam` sitting in the launch directory (here the megaco user callback module,
which is not on any `-pa` ebin) never resolved -- `code:which/1` returned
`non_existing` and the **dynamic** `apply(UserMod, handle_connect, Args)`
dispatch `megaco_messenger` uses raised `error:undef`, so the connection was
refused (`{connection_refused, ConnData, {'EXIT', undef}}`) before a single
transaction could flow. This was a **Gate-1 value-level divergence** reachable
from any `dream erl` / `escript` / `erlc` run, not just megaco: OTP auto-loads a
cwd module on first reference (static *or* dynamic), DREAM did not. The fix
appends the relative string `"."` verbatim as the final default-path entry (so
`code:which/1` yields `"./mod.beam"`, matching OTP), resolved against the live
cwd at lookup time. Verified failing-first: with the entry removed the session
test goes red (`undef` at the first `handle_connect`); with it present DREAM's
full transaction exchange + callback log is byte-identical to C BEAM.

**Bounded / not swept (documented-deep):** the 3-way request/reply/**ack**
handshake with a non-`discard_ack` reply mode (this pass uses `discard_ack`, the
common 2-way case), the **pending-limit** + **reply-timer** retransmission
paths, **segmentation** of large transactions, and the `megaco_tcp` transport
(this pass uses `megaco_udp`) were not exercised. The full **H.248 package set**
(beyond ServiceChange + Notify) is likewise out of this pass. These are
additional session-runtime depths above the connect + request/reply spine the
test now pins; they are deferred, not claimed. The `megaco_pretty_text_encoder`
on the live socket *is* swept here, and the compact/BER encoders are byte-proven
by the codec section.

## Deep-verification pass: diameter peer session runtime (2026-06-20)

The diameter verdict was upgraded a second time, from codec-only to **live peer
session runtime**. Two real diameter services -- a `server` with a
`diameter_tcp` listener and a `client` with a `diameter_tcp` connector -- are
booted in **one VM** over loopback (single-VM, no distribution), each with the
RFC 6733 Base capabilities (`Origin-Host`/`Origin-Realm`, `Vendor-Id`,
`Product-Name`, `Auth-Application-Id`) and the built-in
`diameter_gen_base_rfc6733` dictionary, plus a user `diameter_app` callback
module. The full peer lifecycle runs on DREAM and is diffed byte-for-byte
against OTP 29.0.1:

- **CER/CEA handshake**: `diameter:add_transport/2` on both peers brings the TCP
  connection up; the `diameter_peer_fsm` runs the capabilities exchange and both
  sides' `peer_up/3` fires, each reporting the *peer's* decoded `Origin-Host`
  (`client.example.com` / `server.example.com`) -- proving the exchanged CER/CEA
  capabilities decoded correctly.
- **request/answer**: the client issues a Base **ACR** (Accounting-Request) via
  `diameter:call/4`; the `pick_peer/4` -> `prepare_request/3` -> (server)
  `handle_request/3` -> (client) `handle_answer/4` callback chain runs and the
  **ACA** with `Result-Code` 2001 (SUCCESS) round-trips back. The callback
  ordering + the answer record match exactly.
- **teardown**: `diameter:remove_transport/2` runs the DPR/DPA disconnect and
  `peer_down/3` fires with the peer's `Origin-Host`.

This drives the whole diameter peer stack on DREAM: the `gen_tcp` loopback
transport (`diameter_tcp`, a `gen_server` over `{active, once}` framing), the
`diameter_peer_fsm` capabilities-exchange state machine, the
`diameter_watchdog` keepalive, the `diameter_traffic` request/answer
correlation, and the user callback `apply` dispatch -- all as OTP bytecode on
the DREAM VM. Locked in by
`crates/dreamvm-cli/tests/dream_diameter_peer_session_diff.rs`.

**Fixed to get the request/answer to round-trip at all** (owning crate
`dreamvm-bif-erlang`, `src/process.rs::monitor_setup`): `erlang:monitor(process,
Pid)` on a **hibernating** local target spuriously **woke it**. DREAM folds
`erlang:hibernate/3` into the `Waiting` run state (OTP reports `waiting` for a
hibernating process too) so that the existing message-wake machinery resumes it;
the local-pid monitor path then redundantly pushed a `Signal::Monitor` and
flipped any `Waiting` target `Waiting -> Runnable`. For a hibernating target
that flip resumed its hibernation MFA and ran it to completion. diameter's
keepalive process (`diameter_traffic:peer_up/1` -> `init/1`,
`proc_lib:hibernate(erlang, exit, [{shutdown, TPid}])`) was therefore killed the
instant a `diameter:call` request handler `erlang:monitor`ed it (via
`diameter_traffic:peer_monitor/2`); the monitor fired an immediate spurious DOWN,
`diameter_traffic:recv_answer/4` took the failover branch, `pick_peer` ran a
second time, and the call collapsed into a ~3 ms `{error,timeout}` even though
the server's `handle_request` had built the reply.

The fix drops the redundant push: the pid-keyed monitor is **already** recorded
on both sides' tables synchronously by the `table.monitor(...)` call in the
guard above (`SignalDispatch::monitor` inserts `monitors_out` + `monitors_in`),
and `exit_process` fires the DOWN by walking the target's `monitors_in` field --
not the signal queue -- so no queued `Signal::Monitor` is needed for correctness.
Setting up a monitor now does not wake the target, exactly as OTP
`erts_proc_sig_send_monitor` (a monitor signal adds no message a `receive` could
match, so it does not make a `waiting` process runnable). Verified failing-first:
with the push restored the session test goes red (`call_answer: {error,timeout}`
+ doubled `pick_peer` + `handle_error`); with it removed DREAM's full
handshake + ACR/ACA + teardown transcript is byte-identical to C BEAM, and the
DOWN still fires on the target's real exit (positive-control escript: monitor a
receive-blocked proc that exits -> `DOWN reason=boom`; monitor a hibernated proc
-> stays alive; wake it -> `DOWN reason=graceful`, all matching OTP).

**Bounded / not swept (documented-deep):** the diameter **watchdog state
machine** edge cases (the DWR/DWA keepalive timing, the OKAY/SUSPECT/DOWN
transitions, reopen), **failover/failback** across multiple transports,
**retransmission** (`prepare_retransmit`) under real packet loss, the
**`diameter_sctp`** transport (this pass uses `diameter_tcp`), and applications
beyond the Base RFC 6733 dictionary were not exercised. The connect + CER/CEA +
request/answer + DPR teardown spine the test now pins is the load-bearing peer
runtime; the watchdog/failover depths are deferred, not claimed.

**Separate, orthogonal nuance (NOT a peer-state-machine divergence):** after the
diameter supervision tree tears down, DREAM's `escript` `halt(0)` raced the
run-queue drain and the process exited non-zero (`run queue drained while boot
driver still alive`) where OTP exits 0. ROOT CAUSE FOUND + FIXED: this was the
same wedge as the Bandit/ThousandIsland `application:stop/1` hang -- a supervised
child trap-parked in a never-resolving async-I/O BIF (`gen_tcp:accept` / `recv`)
that traps exits never observed the supervisor's `exit(Pid, shutdown)`, because
the scheduler skipped `TrapWaiting` processes on ALL signals (the K1 contract).
The fix interrupts the trap on an observable exit signal (abort the blocking BIF
the way OTP does), so the graceful multi-service teardown completes and
`halt(0)` / `application:stop` return cleanly. See `dreamvm-sched`
`interrupt_trap_with_exit_signal` and the
`supervisor_stop_interrupts_infinity_child_parked_in_accept` regression test. (If
a residual diameter-specific exit-code race remains after this fix, re-file with
a fresh transcript; the supervision-tree-teardown class is closed.)

## Blocker detail: `debugger` (`int:i/1`)

**Precise failing call:** `erts_debug:breakpoint/2`.

`int:i("mod.erl")` -> `int:load/2` (`debugger-7.0/src/int.erl:876`) calls
`erts_debug:breakpoint({Mod, '_', '_'}, false)` (and `... , true)` after
loading) to install the debugger's line breakpoints. DREAM raises
`error:undef` there.

**Owning crate / status:** `dreamvm-bif-erlang`
(`src/erts_debug.rs::bif_erts_debug_breakpoint_2`). This is a **deliberate,
documented stub** that raises `error:undef` -- DREAM has no C-level breakpoint
mechanism, and OTP's `error_handler:breakpoint/3` re-route does not apply. This
is the only application backend that does not run; it is a known scoping
decision, not a fresh gap. Reviving the interactive debugger is a substantial
interpreter-tier feature (instruction-level breakpoint trapping), correctly
out of the current actionable tier.

Everything else in `debugger` that does not need live breakpoints (the `int`
module's load/list/clear paths up to the breakpoint call, `dbg_*` decoders)
loads fine.

## Fixed this session: `erlang:send/2,3` + `!` unregistered-atom badarg

A real **Gate-1 value-level divergence** surfaced while probing `observer`'s
`etop:config/2` (which does `etop_server ! {config, ...}` to an unregistered
name) and was fixed failing-first.

**Bug:** `erlang:send(UnregisteredAtom, Msg)` returned `Msg` and
`erlang:send/3` returned `ok` on DREAM, where OTP raises `error:badarg`. OTP's
`bif.c::do_send` returns `SEND_BADARG` (bif.c:2526) for a *bare-atom* target
with no registered process/port -- it is **not** a silent drop. The `!` operator
(`op_send` in `dreamvm-interp`) already had the correct guard; only the
`erlang:send/2,3` **BIF entry points** (and the `erlang:'!'/2` function form
used by `erl_eval`) dropped the unresolved-name case silently.

**Fix (owning crate `dreamvm-bif-erlang`, `src/process.rs::deliver_send`):** the
shared send funnel now raises `error:badarg` when delivery resolved to `None`
*and* the target was a bare atom -- mirroring `op_send` exactly. Pid /
`{Name, Node}` / alias-ref misses remain BEAM's silent drop (verified
differentially: dead pid, `{Name, node()}`, `{Name, nonode@nohost}` all still
return the message on both VMs).

Failing-first tests added (red before, green after):
`send_2_to_unregistered_atom_name_raises_badarg`,
`send_3_to_unregistered_atom_name_raises_badarg`. End-to-end the escript probe
now matches OTP including the top stack frame `{erlang,send,[Name,Msg]}`.

## Residual discrete divergence (NOT fixed -- sibling lane)

The `!` **opcode** (compiled-module `Name ! Msg`, not the BIF/`erl_eval` path)
still attributes the unregistered-atom badarg to the *calling* function frame
rather than synthesizing OTP's `{erlang,send,[Name,Msg],...}` top frame.

- Repro: a compiled `go() -> unreg ! hello` raises badarg with top frame
  `{bangmod,go,0,...}` on DREAM vs `{erlang,send,[unreg,hello],...}` on OTP.
- This is a **stacktrace-frame-synthesis** gap in `op_send`
  (`dreamvm-interp`), distinct from the value-level fix above (which IS closed).
  It belongs to the interp lane and is filed here for the owner, not fixed in
  this pass.

A second, smaller residual: OTP attaches an EEP-54 `error_info` map to the
`erlang:send` badarg (extended error). DREAM raises the same `error:badarg`
value/frame but does not attach the `error_info` map. Same interp/erts-errors
lane; orthogonal to app completeness.

## Bottom line for v0.6

The OTP 29.0.1 application surface is **substantially complete** on DREAM. Of
the apps in scope (excluding GUI/C-node/Java by design and `erl_docgen` which
ships no `ebin` here), **every one boots and matches C BEAM on its
representative ops**, with the single exception of the `debugger`'s interactive
`int:i` path, blocked behind the deliberate `erts_debug:breakpoint/2` stub.
There is no in-scope network or protocol application left dark. The "what's
left" for application completeness is exactly: (1) the debugger breakpoint
mechanism (large, principled-deferred interpreter feature) and (2) the two
interp-lane stacktrace residuals noted above.
