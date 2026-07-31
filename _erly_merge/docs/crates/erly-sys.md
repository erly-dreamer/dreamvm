# erly-sys

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default;
`sys:get_status/1`, `sys:get_state/1`, `sys:log/2`,
`sys:statistics/2`, `sys:suspend/1`, `sys:resume/1`,
`sys:no_debug/1`, and `sys:change_code/4` have been part of
stdlib since well before our supported floor; `sys:terminate/2`
since OTP 18.0; `sys:remove/2` since a version predating our
floor -- no version asymmetry within range)

## What this crate is

The sans-io codec for the OTP `sys` module: query BIFs plus the
in-domain mutation surface (process suspension, termination,
debug-function lifecycle, hot-code-swap).

Query:

- `sys:get_status/1` -- the status tuple for an OTP-behaviour
  process (gen_server / gen_statem / gen_event / bare sys
  process): pid, behaviour module (`gen_server` etc., NOT the
  user's callback -- see *Notes on design choices* for the
  asymmetry), process dictionary, sys-state, parent, debug
  options, and the module-specific `Misc` payload.
- `sys:get_state/1` -- the state of the callback module, opaque
  `term()` (gen_server's callback state, gen_statem's
  `{CurrentState, Data}` tuple, gen_event's per-handler list).
- `sys:log/2` -- enable / disable / fetch the bounded log of
  system events the target process has recorded via
  `handle_debug/4`. The `get` flag returns the recorded events.
- `sys:trace/2,3` -- enable or disable printing system events,
  optionally with an explicit timeout.
- `sys:get_log/1` -- extract recorded events from the opaque
  debug structure returned by `get_status`; its argument is not
  a process name.
- `sys:statistics/2` -- enable / disable / fetch the per-process
  message + reduction counters the target's system-msg loop
  maintains. The `get` flag returns the typed statistics tuple.

Mutation (see *Destructive verbs* below for full detail):

- `sys:suspend/1` / `sys:resume/1` -- pause / resume normal
  mailbox processing.
- `sys:terminate/2` -- order the target process to exit.
- `sys:no_debug/1` -- cancel all debugging for the target.
- `sys:change_code/4` -- hot-code-swap via
  `Module:system_code_change/4`.
- `sys:remove/2` -- remove a previously-installed debug function
  by `FuncId`.

This crate owns the wire encoders (including `name_local` and
`name_pid` name helpers), the reply decoders, the typed reply shapes,
and the codec error type. Pure functions over `erly_etf::Term`; no
I/O, no connection management, no `Adapter`.

Two caller profiles compose against this surface:

- **Blocking**: `erly-sys-blocking::SysClient` owns a
  `erly-erldist-blocking` adapter, calls these encoders, drives
  the RPC round trip, and feeds the reply through these decoders.
  Tool builders that want a synchronous client use that crate.
- **Sans-io**: `erly-cluster` may delegate to these encoders
  when its session earns sys verbs. Not wired at v0.1 -- the
  codec ships ready for that delegation when cluster's surface
  widens.

ADR 0017 is the sans-io / -blocking split this crate follows: each
live-node BIF-query wrapper ships as a codec at layer 4 + a blocking
client at layer 5.

This pair fills a real gap in the live-node coverage. The
existing eight BIF-query pairs (`erly-supervisor`, `erly-pg`,
`erly-global`, `erly-persistent-term`, `erly-process-info`,
`erly-system-info`, `erly-app-runtime`, `erly-net-kernel`)
all probe registries or VM state. None of them probe the
gen_server-callback inhabitants themselves -- yet that is the
canonical "what is this stuck process actually doing" question
operators ask. `sys:get_status/1` + `sys:get_state/1` are the
only OTP-supported answers; `sys:log/2` + `sys:statistics/2`
round out the in-process diagnostics.

References:

- `~/github/erlang/otp/lib/stdlib/src/sys.erl`:
  - `name()` type definition lines 102-104
  - `system_event()` type definition lines 163-176
  - `get_status/1` spec lines 296-305; reply construction in
    `get_status/5` lines 1005-1016
  - `get_state/1` spec lines 336-345
  - `log/2` spec lines 570-577; reply construction in
    `debug_cmd({log, get}, ...)` line 1042
  - `statistics/2` spec lines 639-652
  - `send_system_msg/2,3` lines 748-762 (the underlying
    `gen:call(Name, system, Request)` mechanism; for our
    purposes we RPC `sys:Func(Args)` against the remote node
    and let `sys` itself drive the system-message exchange)

## Scope

### Crate-wide shape

```text
// Encoders -- one per BIF plus two name helpers.
pub fn encode_get_status_call(name: Term) -> RpcEnvelope;
pub fn encode_get_status_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_get_state_call(name: Term) -> RpcEnvelope;
pub fn encode_get_state_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_log_call(name: Term, flag: LogFlag) -> RpcEnvelope;
pub fn encode_log_with_timeout_call(name: Term, flag: LogFlag, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_trace_call(name: Term, flag: TraceFlag) -> RpcEnvelope;
pub fn encode_trace_with_timeout_call(name: Term, flag: TraceFlag, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_get_log_call(debug: Term) -> RpcEnvelope;
pub fn encode_statistics_call(name: Term, flag: StatisticsFlag) -> RpcEnvelope;
pub fn encode_statistics_with_timeout_call(name: Term, flag: StatisticsFlag, timeout: SysTimeout) -> RpcEnvelope;

// Destructive verbs.
pub fn encode_suspend_call(name: Term) -> RpcEnvelope;
pub fn encode_suspend_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_resume_call(name: Term) -> RpcEnvelope;
pub fn encode_resume_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_terminate_call(name: Term, reason: Term) -> RpcEnvelope;
pub fn encode_terminate_with_timeout_call(name: Term, reason: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_no_debug_call(name: Term) -> RpcEnvelope;
pub fn encode_no_debug_with_timeout_call(name: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_change_code_call(name: Term, module: Atom, old_vsn: Term, extra: Term) -> RpcEnvelope;
pub fn encode_change_code_with_timeout_call(name: Term, module: Atom, old_vsn: Term, extra: Term, timeout: SysTimeout) -> RpcEnvelope;
pub fn encode_remove_call(name: Term, func_or_func_id: Term) -> RpcEnvelope;
pub fn encode_remove_with_timeout_call(name: Term, func_or_func_id: Term, timeout: SysTimeout) -> RpcEnvelope;

pub fn name_local(name: Atom) -> Term;   // bare atom form
pub fn name_pid(pid: Pid) -> Term;       // pid form

pub struct RpcEnvelope {
    pub module: Atom,
    pub function: Atom,
    pub args: Term,            // proper list or Nil
    pub label: &'static str,   // diagnostic; not on the wire
}

// Typed flag arguments.
pub enum LogFlag {
    On,                    // 'true'
    OnLast(NonZeroU32),    // {'true', N}; N must be positive (OTP pos_integer())
    Off,                   // 'false'
    Get,                   // 'get'
    Print,                 // 'print'
}

pub enum StatisticsFlag {
    On,   // 'true'
    Off,  // 'false'
    Get,  // 'get'
}

pub enum TraceFlag { On, Off }
pub enum SysTimeout { Millis(u64), Infinity }

// Typed reply shapes.
pub struct SysStatus {
    pub pid: Pid,
    pub module: Atom,        // behaviour (gen_server etc.), NOT callback
    pub pdict: Term,         // [{Key, Value}]; application-defined, out-of-domain
    pub sys_state: SysState,
    pub parent: Pid,
    pub debug: Term,         // [dbg_opt()]; -opaque in OTP, out-of-domain
    pub misc: Term,          // callback-module-specific, out-of-domain
}

pub enum SysState { Running, Suspended }

pub enum LogReply {
    Ok,                      // ok atom (true/{true,N}/false/print)
    Events(Vec<Term>),       // {ok, [system_event()]} (get flag)
}

pub enum StatisticsReply {
    Ok,                      // ok atom (true/false)
    NoStatistics,            // {ok, no_statistics} (get with stats off)
    Stats(Box<Statistics>),  // {ok, [StatTuple]} (get with stats on)
}

pub struct DateTime {
    pub year: u16,
    pub month: u8,    // 1-12
    pub day: u8,      // 1-31
    pub hour: u8,     // 0-23
    pub minute: u8,   // 0-59
    pub second: u8,   // 0-59
}

pub fn decode_datetime(term: &Term) -> Result<DateTime, TermDescription>;

pub struct Statistics {
    pub start_time: DateTime,    // {{Y,Mo,D},{H,Mi,S}}; calendar:datetime()
    pub current_time: DateTime,  // {{Y,Mo,D},{H,Mi,S}}; calendar:datetime()
    pub reductions: u64,
    pub messages_in: u64,
    pub messages_out: u64,
}

// Decoders -- one per BIF.
pub fn parse_get_status_reply(
    term: Term, call: &'static str,
) -> Result<SysStatus, SysError>;

pub fn parse_get_state_reply(
    term: Term, call: &'static str,
) -> Result<Term, SysError>;

pub fn parse_log_reply(
    term: Term, call: &'static str,
) -> Result<LogReply, SysError>;

pub fn parse_trace_reply(
    term: Term, call: &'static str,
) -> Result<(), SysError>;

pub fn parse_get_log_reply(
    term: Term, call: &'static str,
) -> Result<Vec<Term>, SysError>;

pub fn parse_statistics_reply(
    term: Term, call: &'static str,
) -> Result<StatisticsReply, SysError>;

// Destructive verbs.
pub fn parse_suspend_reply(term: Term, call: &'static str) -> Result<(), SysError>;
pub fn parse_resume_reply(term: Term, call: &'static str) -> Result<(), SysError>;
pub fn parse_terminate_reply(term: Term, call: &'static str) -> Result<(), SysError>;
pub fn parse_no_debug_reply(term: Term, call: &'static str) -> Result<(), SysError>;
pub fn parse_change_code_reply(term: Term, call: &'static str) -> Result<(), SysError>;
pub fn parse_remove_reply(term: Term, call: &'static str) -> Result<(), SysError>;
```

### Name representation

`name() :: pid() | atom() | {global, term()} | {via, module(), term()}`
per `sys.erl` line 102-104. Encoders take `Term` directly so all
four wire forms compose without conversion noise. `name_local(atom)`
and `name_pid(pid)` are ergonomic helpers for the two most common
forms. No `SysName` enum -- the open-Term approach matches
`SupRef = Term` in `erly-supervisor` and `Group = Term` in
`erly-pg`, and avoids boxing all four variants for no benefit at
v0.1.

### Peer and transport timeouts

Every surfaced `sys` process operation has a `_with_timeout` encoder
and client method matching OTP's explicit timeout arity. `SysTimeout`
controls how long the target-side `sys` call waits for its system
message response. The blocking or Tokio client's RPC timeout separately
controls the complete distribution round trip. Either deadline can
expire first, and callers should configure both deliberately for slow
or congested targets.

### `get_status` reply shape

OTP returns `{status, Pid, {module, Module}, [SItem]}` where the
`[SItem]` list is constructed by `sys:get_status/5` (lines
1005-1016) as the fixed positional 5-list:

`[PDict, SysState, Parent, Debug, Misc]`

The decoder:

- pulls the outer 4-tuple shape (`status`, pid, `{module, atom}`,
  list);
- decodes the 5-element items list by position;
- maps `SysState` atom (`running` -> `Running`, `suspended` ->
  `Suspended`); any other atom surfaces as `DecodeStatus`;
- preserves `pdict`, `debug`, and `misc` as opaque `Term` (no deep
  parsing at v0.1 -- shapes vary across OTP behaviours and
  callback-module `format_status/2` overrides).

If a callback module exports `format_status/2`, `Misc` is replaced
by the formatted version (sys.erl lines 1007-1014); the decoder
treats both raw and formatted shapes as opaque `Term`. Order of
the items list is OTP-guaranteed by `sys:get_status/5`'s
construction; the position-based decode trusts the call path.

### `get_state` reply shape

`sys:get_state/1` (lines 338-345) calls `send_system_msg(Name,
get_state)` and pattern-matches the reply: `{ok, State} -> State`
on success; `{error, Reason} -> error(Reason)` on failure.

The decoder returns the raw `Term` payload as-is; no shape
constraint. `State` is opaque at v0.1 -- `gen_server` returns the
callback state, `gen_statem` returns `{CurrentState, Data}`,
`gen_event` returns a list of `{Module, Id, HandlerState}` tuples.
Tool builders pattern-match on the shape they expect.

`State :: term()` includes `{badrpc, Reason}`. Legacy rex also
uses that exact tuple for remote call failures, so the two meanings
cannot be distinguished from the reply term. `parse_get_state_reply`
therefore preserves the tuple as state. Transport failures detected
before a reply exists, such as local timeout or a closed distribution
connection, remain typed client errors. Other `sys` decoders continue
to lift `{badrpc, Reason}` into `SysError::BadRpc`.

### `log` reply shape

`sys:log/2` returns either `ok` (for `true`, `{true, N}`, `false`,
or `print` flags) or `{ok, [system_event()]}` (for the `get`
flag). The decoder maps:

- bare `ok` atom -> `LogReply::Ok`
- `{ok, List}` 2-tuple -> `LogReply::Events(decoded list)`
- anything else -> `UnexpectedReply`

`system_event()` is a heterogeneous union per the `sys.erl` type
definition (lines 163-176) including arbitrary `term()` shapes.
Events are returned as `Vec<Term>` opaque at v0.1; callers
pattern-match on the `{in, _}` / `{out, _, _}` / etc. shapes they
care about.

### `statistics` reply shape

`sys:statistics/2` returns either `ok` (for `true` or `false`
flags) or `{ok, Statistics}` (for the `get` flag), where
`Statistics` is `[StatTuple] | no_statistics`.

The decoder maps:

- bare `ok` atom -> `StatisticsReply::Ok`
- `{ok, no_statistics}` -> `StatisticsReply::NoStatistics`
- `{ok, List}` -> `StatisticsReply::Stats(typed)` where the typed
  shape extracts the five guaranteed keys (`start_time`,
  `current_time`, `reductions`, `messages_in`, `messages_out`)
- anything else -> `UnexpectedReply`

All five stat keys are guaranteed by the `sys.erl` type
definition. Unknown extra keys are silently tolerated (future OTP
versions could add new counters and rejecting them would be
brittle; same call as `count_children` in `erly-supervisor`).
Missing required keys surface as `MissingStatisticsKey`.

`start_time` and `current_time` are `file:date_time()` =
`{{Year, Month, Day}, {Hour, Minute, Second}}` per
`calendar.erl`'s `datetime()` / `date()` / `time()` types.
Decoded as typed `DateTime` values by `decode_datetime`; shape
and range violations surface as `DecodeStatistics`.

### Destructive verbs

`sys:suspend/1` and `sys:resume/1` are mutating: they change the
target sys-behaviour process's state on the peer node. They live
in this crate alongside the read-only verbs rather than in a
sibling `-control` crate -- mixing read + mutate is the canonical
workspace decision, and future tier-based crate feature flags
carve out a read-only-by-construction subset when a caller
surfaces who needs that property.

`suspend(name)` halts normal mailbox handling on the target until
a matching `resume(name)` lands. The peer process keeps responding
to system messages (introspection, terminate); user-facing
mailbox traffic queues. There is no built-in dead-man's-switch:
if the caller crashes between `suspend` and `resume`, the peer
process stays suspended. Composers that want recovery should pair
this with their own monitoring -- `erly-node-blocking`'s `monitor` /
`MonitorDown` mechanism or `erly-anchor`'s linked-anchor pattern are
the two precedents.

Both verbs return the bare atom `ok` on success; the typed
result is `Result<(), SysError>`. `UnexpectedReply` covers the
non-`ok` reply (and any non-atom shape) per the no-fabrication
discipline.

Encoders: `encode_suspend_call(name) -> RpcEnvelope`,
`encode_resume_call(name) -> RpcEnvelope`.

Decoders: `parse_suspend_reply(term, call) -> Result<(), SysError>`,
`parse_resume_reply(term, call) -> Result<(), SysError>`.

### Additional destructive verbs: terminate, no_debug, change_code, remove

Four more mutation BIFs from the same module, same codec shape (encode
args, RPC round trip, parse typed reply), closing the "BIF codec
mutation gap" backlog entry for this crate:

- **`sys:terminate(Name, Reason)`.** Orders the target process to exit
  with `Reason`. `Reason` is an arbitrary `term()`; termination is
  asynchronous (OTP returns `ok` once the message is delivered, not
  once the process has actually exited). No fun is involved, so this
  crosses the RPC wire cleanly. Reference: `sys.erl::terminate/2`
  spec, lines 547-551.
- **`sys:no_debug(Name)`.** Cancels all debugging for the target
  process (any function installed via `install/2,3`, plus state set
  up by `log` / `trace` / `statistics`). No fun in the call itself.
  Reference: `sys.erl::no_debug/1` spec, lines 673-676.
- **`sys:change_code(Name, Module, OldVsn, Extra)`.** Hot-code-swap
  via `Module:system_code_change/4` on the peer; the target must
  already be suspended for the peer to accept it (OTP does not
  enforce this from the caller side). `old_vsn` and `extra` are
  arbitrary `term()`s, not funs. Reference: `sys.erl::change_code/4`
  spec, lines 517-524.
- **`sys:remove(Name, FuncOrFuncId)`.** Removes a previously-installed
  debug function. OTP's spec is `Func | FuncId` where `Func ::
  dbg_fun()` -- a Rust caller cannot construct a genuine `dbg_fun()`
  closure to cross the wire (same blocker as `install` /
  `replace_state`, below), so `func_or_func_id` in practice carries
  the `FuncId` chosen at install time (`FuncId :: term()`, sys.erl
  line 691) rather than the fun itself. The encoder does not
  constrain the shape; OTP structurally matches whatever value was
  installed. Reference: `sys.erl::remove/2` spec, lines 724-730.

`terminate`, `no_debug`, and `remove` all return the bare atom `ok`;
typed result `Result<(), SysError>` via the shared
`parse_bare_ok_reply` helper, same discipline as `suspend` / `resume`.

`change_code` returns `ok | {error, Reason}` where `Reason :: term()`
is not a closed set (`Module:system_code_change/4` can return an
arbitrary error term, unlike `supervisor`'s child-mutation failures
which close over a fixed atom set). `ok` decodes to `Ok(())`;
`{error, Reason}` decodes to `Err(SysError::ChangeCodeFailed)`
carrying the reason verbatim.

Encoders: `encode_terminate_call(name, reason) -> RpcEnvelope`,
`encode_no_debug_call(name) -> RpcEnvelope`,
`encode_change_code_call(name, module, old_vsn, extra) -> RpcEnvelope`,
`encode_remove_call(name, func_or_func_id) -> RpcEnvelope`.

Decoders: `parse_terminate_reply`, `parse_no_debug_reply`,
`parse_remove_reply` (all `Result<(), SysError>`),
`parse_change_code_reply(term, call) -> Result<(), SysError>`.

### Error type

```text
pub enum SysError {
    BadRpc              { call: &'static str, reason: Box<Term> },
    UnexpectedReply     { call: &'static str, term: Box<Term> },
    DecodeStatus        { call: &'static str, got: TermDescription },
    DecodeStatistics    { call: &'static str, got: TermDescription },
    MissingStatisticsKey { call: &'static str, key: &'static str },
    ChangeCodeFailed    { call: &'static str, reason: Box<Term> },
}
```

Except for opaque `get_state` replies, `BadRpc` retains the peer's owned
reason term verbatim.

The blocking wrapping (`erly-sys-blocking::SysClientError`) re-surfaces all
six variants verbatim and adds five blocking-only variants
(`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
`From<SysError>` lets blocking methods `?`-propagate.

`TermDescription` is defined in `erly-etf` and re-exported from
this crate; it carries a lightweight shape description for error
messages without cloning sub-trees.

The former `RpcEncode` variant is gone: `Rpc::new` is infallible
(`LocalCaller::creation` is `NonZeroU32`; ADR 0012), so the encode
path cannot fail.

### Behavioural guarantees

1. **Pure functions.** Encoders and decoders are pure; same input
   always produces same output. No interior mutability, no I/O,
   no `Adapter`.
2. **Positional decode of `get_status` items.** The 5-element
   items list is decoded by position per `sys:get_status/5`'s
   construction (`[PDict, SysState, Parent, Debug, Misc]`). A
   list of any other length surfaces as `DecodeStatus`.
3. **`pdict`, `debug`, `misc`, and `state` are opaque.**
   Returned as `Term` without deep parsing; callers pattern-
   match the shape they need. `pdict` is application-defined
   and cannot be typed by a generic codec; `debug` is
   `-opaque` in OTP (`sys.erl` line 178); `misc` is
   callback-module-specific with no stable sub-shape. `state`
   is opaque because it varies across gen_server / gen_statem
   / gen_event callbacks. `start_time` and `current_time` in
   `Statistics` are decoded as typed `DateTime` values.
4. **Unknown statistics keys tolerated.** `parse_statistics_reply`
   skips unknown keys; only missing required keys surface as
   `MissingStatisticsKey`.
5. **Flag enums are total.** `LogFlag` and `StatisticsFlag` cover
   exactly the OTP-defined flag values; no escape hatch for
   arbitrary atom flags. If OTP adds a new flag value, the enum
   gains a variant deliberately.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom`, `Pid` (from `erly-symbols`) -- the identity types this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Blocking drive loop.** `SysClient`, `connect`, `peer`, `close`, and
  the four blocking-only error variants live in `erly-sys-blocking`.
  ADR 0017 split that surface out so the sans-io property is
  preserved by construction.
- **`sys:suspend/2` and `sys:resume/2` timeout overloads.**
  The `erly-rpc` layer enforces its own per-call timeout
  (`DEFAULT_RPC_TIMEOUT`); a per-BIF timeout overload would be
  a second timeout knob. Speculative ergonomics; the RPC-tier
  timeout is sufficient.
- **`sys:trace/2,3` and `sys:log_to_file/2,3`.** Both are
  side-effecting (printing to standard_io / writing to a file on
  the *callee* node). Out of domain for the query + lifecycle
  verbs covered here; the result is `ok` regardless of effect,
  so even a "fire and forget" wrapper would not surface useful
  state to the caller.
- **Salsa, async, logging.** ADRs 0002 / 0003 / foundation rule.
  Sans-io foundation tier; no runtime, no log calls.
- **Typed parsing of `pdict` (process dictionary entries).**
  `pdict` is literally `erlang:get()` -- the raw process
  dictionary of the target gen_server process. Keys and values
  are entirely application-defined; there is no OTP-stable schema
  for these entries. A "typed decoder" would either be a
  reflection of the callback module's internal conventions or a
  no-op passthrough. Out of domain: the shape is not part of the
  `sys` protocol contract and cannot be decoded without knowledge
  of the specific callback module's internals.
- **Typed parsing of `debug` ([dbg_opt()]).** `dbg_opt()` is
  declared `-opaque` in `sys.erl` (line 178). OTP explicitly
  hides the internal representation of debug options; the opaque
  declaration means OTP reserves the right to change the internal
  shape without notice. Decoding it would couple erly to an
  internal OTP implementation detail, not a public contract. Out
  of domain: OTP's `-opaque` declaration is a stability boundary
  we must respect (`sys.erl` line 178).
- **Typed parsing of `misc` (callback-module-specific state
  payload).** When a callback module does not export
  `format_status/2`, `Misc` is the raw callback state -- any
  term the callback chooses. When the callback does export
  `format_status/2`, `Misc` is whatever that function returns;
  the conventional `[{header,_},{data,_}]` shape is a gen_server
  recommendation (gen_server.erl lines 3097-3102), not an OTP
  contract. No stable sub-shape exists across behaviour families
  and callback modules. Out of domain: the field is
  callback-module-specific by design and has no OTP-stable
  schema.

### Deferred (with engineering reason)

- **`sys:replace_state/2,3`.** `StateFun :: fun((State) -> NewState)`
  is executed against the target process's state on the peer
  (`sys.erl` lines 416-419 spec / 420-424 impl for the 2-arity form;
  505-509 spec / 510-514 impl for the 3-arity timeout form). A Rust
  caller cannot construct a genuine Erlang closure to send as this
  argument -- the same fun-serialization blocker documented for
  `global:register_name/3`'s `Resolve` fun (see
  `docs/crates/erly-global.md`). *Engineering reason:* funs cannot
  cross the dist wire from a non-BEAM caller. *Trigger:* a future
  ETF extension or workspace-level fun-marshalling primitive that
  lets a Rust caller construct a callable remote closure -- none
  exists today.
- **`sys:install/2,3`.** `FuncSpec :: {Func, FuncState} | {FuncId,
  Func, FuncState}` requires `Func :: dbg_fun()` in every clause
  (`sys.erl` lines 689-694 spec / 695-697 impl for the 2-arity form;
  712-718 spec / 719-722 impl for the 3-arity timeout form) -- there
  is no fun-free path to install a debug function. Same
  fun-serialization blocker as `replace_state`. *Engineering
  reason:* funs cannot cross the dist wire. *Trigger:* same as
  `replace_state`.
- **Partial differential oracle: `log/2` and `statistics/2` write+read
  cycles.** The committed ADR-0008 differential oracle covers the query
  BIFs (`get_status/1`, `get_state/1`) and the idempotent-mutation BIFs
  (`suspend/1`, `resume/1`, `no_debug/1`, `terminate/2`, `change_code/4`)
  under `crates/erly-sys/tests/fixtures/sys_oracle.toml`, regenerated
  via `cargo xtask gen-sys-oracle`. The remaining write-then-read
  BIFs are deferred: `log/2` enable+get and `statistics/2` enable+get
  require setup-then-read fixture orchestration (mutate the peer's
  debug/statistics state, then issue the read BIF, then capture the
  reply) that the xtask oracle framework does not yet support. Each
  scenario in the framework today is one BIF call against a fresh peer
  process; the write+read cycles need a two-step session against the
  same peer process with state mutation in between.
  *Engineering reason:* the xtask oracle framework captures one
  rpc:call reply per scenario and has no notion of multi-step sessions
  over a shared peer process. *Trigger:* the xtask oracle framework
  gains write-BIF fixture setup, or a wire-shape divergence the
  hand-built unit tests cannot catch.
- **Typed `system_event()` decoding for `LogReply::Events`.** OTP
  defines a 12-variant union plus `term()` escape hatch; events
  carry `Msg`, `State`, `From`, etc. as embedded opaque terms.
  *Engineering reason:* the union is wide and carries opaque
  embedded terms; a typed decoder would carry significant
  maintenance surface for a shape that varies across callback
  modules.
## Definition of done for v0.1

- All query encoders (`get_status`, `get_state`, `log`,
  `statistics`) and mutation encoders (`suspend`, `resume`,
  `terminate`, `no_debug`, `change_code`, `remove`) return
  correctly-shaped `RpcEnvelope`s per the OTP source citations
  above.
- Matching decoders implemented for all ten calls.
- `name_local` and `name_pid` helpers produce the expected wire
  terms.
- `LogFlag` and `StatisticsFlag` enums round-trip to the correct
  OTP atoms / tuples.
- Encoder unit tests pin the module / function / args shape
  (`tests/encoding.rs`).
- Decoder unit tests cover: `get_status` (happy path, suspended
  state, missing items, wrong status atom, malformed module
  pair, non-pid pid field, list of wrong length); `get_state`
  (raw term passthrough, edge case of `{ok, _}` shape that
  should NOT be unwrapped because rex returns the bare value,
  and lossless `{badrpc, Reason}` state passthrough);
  `log` (bare ok, get with empty events, get with multiple
  events, get with non-list payload); `statistics` (bare ok,
  get with no_statistics, get with full proplist, each required
  key missing, unknown extra key tolerated); `suspend` / `resume`
  / `terminate` / `no_debug` / `remove` (bare ok, non-ok atom);
  `change_code` (bare ok, `{error, Reason}` preserves the reason
  term, unrecognised shape); `badrpc` detection for every
  closed-shape decoder above.
- Differential oracle: committed for the query and idempotent-mutation
  BIFs (`get_status`, `get_state`, `suspend`, `resume`, `no_debug`,
  `terminate`, `change_code`) at
  `crates/erly-sys/tests/fixtures/sys_oracle.toml`; regenerated via
  `cargo xtask gen-sys-oracle`. The Rust oracle test lives at
  `crates/erly-sys/tests/oracle.rs`. The `log/2` and `statistics/2`
  write+read cycles remain deferred under the framework limitation
  documented in *Out of scope: Deferred*.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`;
  same-layer DAG over `erly-rpc` per ADR 0009 (no
  `erly-erldist` dep -- the sans-io codec does not need it).
- All five workspace gates green.
- Scope-doc Status set to `ready`; roadmap at-a-glance row
  reflects the post-split pair and ADR 0017 reference.

## Trust model

Per-format crate tier. The decoders trust their input is the
bytes of a real OTP reply (delivered by an authenticated peer,
via a verified-cookie dist channel). Malformed bytes surface as
`SysError::UnexpectedReply`, `DecodeStatus`, `DecodeStatistics`,
or `MissingStatisticsKey`, not panics. No DoS hardening, no
adversarial-input expectations.

## Performance budget

- **Workload.** Encoder + decoder calls are microseconds of work
  each; blocking callers serialise many calls per session but the
  BIF round-trip dominates total cost. `get_status` on a busy
  process with a large `Misc` payload returns a deeper term;
  decoding cost stays linear in the wire size and we do not
  walk or clone the opaque `PDict`, `Debug`, and `Misc` sub-trees.
  The decoder moves those terms from its owned reply allocation.
  `log(get)` likewise moves opaque events from the owned event list.
  `change_code` moves its arbitrary failure reason from the owned
  reply tuple.
- **Budget.** "Don't be embarrassing." No bench earned.
- **Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is
  a workload that issues hundreds of `get_status` calls per
  second across a node's process table, or a caller that needs
  sub-microsecond decode latency.

## Test strategy

- **Unit tests of encoders** (`tests/encoding.rs`): call
  `encode_*_call` and assert the `(module, function, args)`
  shape directly. Each `LogFlag` / `StatisticsFlag` variant
  round-trips to the correct OTP atom or tuple. Sans-io.
- **Unit tests of decoders** (`tests/decoding.rs`): construct
  reply `Term` values directly and call `parse_*_reply`
  functions; assert typed results and per-error-variant shape.
  Sans-io; no `Adapter`, no `SysClient`.
- **Blocking-driven invariants** (in `erly-sys-blocking::tests::
  lifecycle` / `reply_unwrapping`): mock-adapter tests cover
  lifecycle invariants and reply-shape envelopes for each BIF.
- **Real-OTP integration** (in `erly-sys-blocking::tests::realotp`):
  end-to-end against an `OtpFixture` ephemeral node querying
  one of the kernel's gen_servers (e.g. `code_server`, which is
  always present and has a non-trivial state). The blocking-side
  integration test is the live differential; it does not
  substitute for the committed oracle that ADR 0008 + ADR 0017
  require on this codec crate. ADR 0016 (adapter-crate carve-out)
  applies to `erly-sys-blocking`, not to this crate.
- **Differential oracle** (`tests/oracle.rs` driving the committed
  `tests/fixtures/sys_oracle.toml`): decodes real OTP `rpc:call`
  reply bytes (captured by `cargo xtask gen-sys-oracle` against the
  pinned OTP via an escript probe) and feeds them through every
  query / idempotent-mutation decoder. Covers `get_status` named /
  pid-targeted / suspended, `get_state`, `suspend`, `resume` after
  suspend, `no_debug` after `log_on`, `terminate` with `normal`,
  `change_code` on a suspended target. The `log/2` and `statistics/2`
  write+read cycles remain deferred under the framework limitation
  documented in *Out of scope: Deferred*.

## Runtime stance

`Send` (no interior mutability, no non-`Send` fields); `Sync`
(pure functions). Sans-io per ADR 0002 -- this crate is
foundation-tier for the `sys` codec.

## Open questions

1. **Typed `Misc` decoding when `format_status/2` returns the
   conventional `[{header,_},{data,_}]` proplist.** gen_server's
   default `format_status/2` (when the callback module overrides
   it the OTP-recommended way) returns a list of section pairs.
   A small helper that recognises this convention and surfaces
   `Vec<(Atom, Term)>` would let callers walk the formatted
   sections without re-implementing the pattern. Speculative
   ergonomics; the raw `Term` is available now.
2. **Cluster delegation.** `erly-cluster` does not currently
   expose sys verbs; the codec ships ready for that delegation
   when cluster's surface widens.

## Notes on design choices

- **`SysStatus.module` is the behaviour, not the callback.** The
  `module` field in OTP's `{status, Pid, {module, Module}, [SItem]}`
  reply is the *behaviour* module that implements the
  sys-message contract -- `gen_server`, `gen_statem`,
  `gen_event`, `supervisor`, or a bare module that exports
  `system_continue/3` + `system_terminate/4`. It is NOT the
  user's callback module: a `gen_server` started from
  `my_app_worker` reports `module = gen_server`. OTP source:
  `lib/stdlib/src/sys.erl:299` (the spec line where `Module`
  resolves to the second argument of `sys:handle_system_msg/6`,
  which the behaviour modules call with their own name). The
  user's callback module sits inside `Misc` after
  `format_status/2` runs, when the callback exports it. Surfaced
  by the realotp test in `erly-sys-blocking`; documented here so
  callers walking the type don't reach for `SysStatus.module`
  expecting their callback name.
- **`Name = Term`, not an enum.** All four `name()` forms are
  open; an enum would need a `Via(Term, Term)` arm and still
  accept arbitrary inner terms. Open `Term` is simpler and
  consistent with `SupRef = Term` in `erly-supervisor` and
  `Group = Term` in `erly-pg`. The two helpers (`name_local`,
  `name_pid`) cover the most common forms with named entry
  points.
- **Typed flag enums for `LogFlag` / `StatisticsFlag`.**
  Unlike the `name()` argument (open by OTP design), the
  flag arguments are closed unions per the OTP spec. A typed
  enum gives callers a total surface and prevents the
  classic mistake of passing the wrong atom (e.g. `enable`
  vs `true`). Encoder constructs the wire term from the
  enum variant.
- **`LogFlag::OnLast(NonZeroU32)`.** OTP's `pos_integer()`
  rules out 0 (sys.erl line 572 guard `1 =< N`); `NonZeroU32`
  encodes that constraint at the type level so a `0` cannot
  even be constructed. The encoder picks the narrowest ETF
  integer shape that fits (`SmallInteger`, `Integer`, or
  `BigInt`) so the full `u32` range round-trips without
  panicking. OTP's practical N is single/double-digit
  (default 10), so the `BigInt` arm rarely fires.
- **`StatisticsReply::Stats(Box<Statistics>)`.** The Box keeps
  the enum's variants size-balanced (clippy's
  `large_enum_variant` lint). `Statistics` is 248 bytes; `Ok`
  and `NoStatistics` are zero-sized. Boxing the heavy variant
  keeps the enum cheap to move and pattern-match through.
  Field access auto-derefs through Box, so caller code is
  unaffected.
- **Positional decode of `get_status` items list.** OTP's
  `sys:get_status/5` constructs `[PDict, SysState, Parent,
  Debug, Misc]` in fixed positional order. The spec types
  `[SItem]` as a heterogeneous union which would suggest
  shape-discriminated decoding, but the actual call path
  guarantees position. We trust the call-path guarantee --
  same call as the typed decode of `count_children`'s
  proplist where OTP guarantees the four keys.
- **`get_state` returns raw `Term`.** The state varies wildly
  across behaviours (gen_server / gen_statem / gen_event) and
  across callback modules within each behaviour; typed
  decoding without committed fixtures from each shape is
  premature. The opaque `Term` is the safe starting point. It
  also avoids stealing the valid `{badrpc, Reason}` state shape
  for legacy rex error interpretation.
- **`remove`'s `func_or_func_id` argument is `Term`, not a typed
  `FuncId`.** OTP's union type is `Func | FuncId` and both are
  wire terms; the encoder has no way to distinguish "the caller
  meant FuncId" from "the caller meant Func" (nor should it --
  OTP itself does structural matching, not tagged dispatch). A
  Rust caller cannot construct a genuine `Func` (a `dbg_fun()`
  closure), so in practice only the `FuncId` half of the union is
  reachable from this client; that constraint lives in the doc
  comment, not the type, matching the `Name = Term` precedent
  below rather than introducing a `FuncId`-only newtype that
  would just re-wrap `Term`.
- **`SysError::ChangeCodeFailed` carries `Box<Term>`, not a typed
  reason enum.** Unlike `supervisor::ChildMutationFailed` (a
  closed `ChildMutationReason` enum over OTP's documented atom
  set), `sys:change_code`'s `Reason` is `term()` with no closed
  set in the spec -- `Module:system_code_change/4` on the peer
  can return anything. Modelling an open union as a fixed enum
  would either need an `Other(Term)` escape hatch (no better than
  just carrying the term) or reject legitimate callback-defined
  reasons. `Box<Term>` verbatim is the honest representation.
- **No `erly-erldist` dep.** The sans-io codec needs only
  `erly-symbols`, `erly-etf`, and `erly-rpc`. Same-layer
  DAG over `erly-rpc` per ADR 0009. The blocking sibling pulls
  in the dist stack.
