//! Recipe types and ETF-encoding helpers.
//!
//! A `Recipe` is a declarative description of a trace session: which
//! MFA patterns to enable, which processes to flag, what limits to
//! apply. The encoding helpers turn it into the `(Module, Function,
//! Args)` triples we feed to `erly-dist` for each remote `dbg:tp` /
//! `dbg:tpl` / `dbg:p` call.
//!
//! Reference: `lib/runtime_tools/src/dbg.erl`:
//! - `tp/4`, `tpl/4` (lines ~534, ~631): pattern install.
//! - `p/2` (line ~1647): per-process flags.

use std::time::Duration;

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::trace::blocking::error::TraceClientError;

/// A declarative description of a trace session: which MFA patterns
/// to enable, which processes to flag, and what limits to apply.
#[derive(Debug, Clone)]
pub struct Recipe {
    /// MFA patterns to enable call-tracing on. An empty list means
    /// "do not enable call tracing"; the recipe might still be useful
    /// for `send` / `receive` flag tracing only.
    pub patterns: Vec<Pattern>,

    /// Process selector. Maps to `dbg:p(PidSpec, Flags)`.
    pub processes: ProcessSelector,

    /// Per-process trace flags (call, send, receive, procs, running,
    /// garbage_collection, ...). When no event flag is set (ignoring
    /// modifiers `timestamp` and `arity`) and `patterns` is
    /// non-empty, `c` (`call`) is included at encode time.
    pub flags: ProcessFlags,

    /// Hard limits. Enforced client-side: the session stops on the
    /// first to fire.
    pub limits: Limits,
}

impl Recipe {
    /// Validate invariants that must hold before trace setup starts.
    ///
    /// This rejects invalid pattern arities and raw actions, plus an empty
    /// [`ProcessSelector::Pids`] selection that would emit no `dbg:p/2`
    /// calls. Clients call this before sending any setup RPC.
    pub fn validate(&self) -> Result<(), TraceClientError> {
        self.limits.validate()?;
        for pattern in &self.patterns {
            validate_pattern(pattern)?;
        }
        if matches!(&self.processes, ProcessSelector::Pids(pids) if pids.is_empty()) {
            return Err(TraceClientError::InvalidRecipe(
                "ProcessSelector::Pids must not be empty",
            ));
        }
        Ok(())
    }
}

/// A trace pattern.
#[derive(Debug, Clone)]
pub enum Pattern {
    /// `dbg:tp(M, F, A, [{'_', [], Action}])` shape.
    Mfa {
        /// Module to match.
        module: Atom,
        /// Function to match.
        function: Atom,
        /// Arity to match.
        arity: u32,
        /// What action the match spec runs on call.
        action: PatternAction,
        /// Whether this targets exported only (`tp`) or local +
        /// exported (`tpl`).
        scope: PatternScope,
    },
    /// `dbg:tp(M, '_', '_', Action)`-style wildcard on functions.
    ModuleWildcard {
        /// Module to wildcard within.
        module: Atom,
        /// Action to run for every matching call.
        action: PatternAction,
        /// Whether wildcards over exported only (`tp`) or local +
        /// exported (`tpl`).
        scope: PatternScope,
    },
    /// `dbg:tp(M, F, '_', Action)`-style wildcard over function arities.
    ///
    /// Useful for tracing every clause / arity of a named function
    /// without enumerating arities by hand. Fills the gap between
    /// [`Pattern::Mfa`] (concrete arity) and [`Pattern::ModuleWildcard`]
    /// (function and arity both `'_'`).
    FunctionWildcard {
        /// Module to match.
        module: Atom,
        /// Function to wildcard across arities.
        function: Atom,
        /// Action to run for every matching call.
        action: PatternAction,
        /// Whether wildcards over exported only (`tp`) or local +
        /// exported (`tpl`).
        scope: PatternScope,
    },
}

/// Trace-pattern scope: whether wildcards target exported only
/// (`dbg:tp`) or also local call sites (`dbg:tpl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternScope {
    /// `dbg:tp`: only globally callable functions.
    Exported,
    /// `dbg:tpl`: both local and exported call sites.
    Local,
}

/// Match-spec action carried by a [`Pattern`].
///
/// The named variants encode explicit single-clause match specs of
/// the form `[{'_', [], Body}]` rather than dbg's shorthand atoms.
/// See `encode_action` for the rationale.
#[derive(Debug, Clone)]
pub enum PatternAction {
    /// `[{'_', [], []}]`: bare call event, no extra metadata.
    Default,
    /// `[{'_', [], [{return_trace}]}]`: call event plus a follow-on
    /// `return_from` event carrying the return value.
    ReturnTrace,
    /// `[{'_', [], [{exception_trace}]}]`: call event plus a
    /// follow-on `return_from` (on normal return) or `exception_from`
    /// (when the call raises). Strict superset of `ReturnTrace`.
    ExceptionTrace,
    /// User-supplied raw match spec as an ETF term. Accepts a non-empty
    /// proper list or one of dbg's built-in aliases: `c`, `x`, `cx`,
    /// `caller_trace`, `exception_trace`, or `caller_exception_trace`.
    /// The term is encoded and forwarded verbatim.
    Raw(Term),
}

/// Process selector: maps to the first argument of `dbg:p/2`.
#[derive(Debug, Clone)]
pub enum ProcessSelector {
    /// Atom `all`.
    All,
    /// Atom `existing`.
    Existing,
    /// Atom `new`.
    New,
    /// A non-empty list of pids. Each pid is included as a separate
    /// `dbg:p(Pid, Flags)` call (this matches what redbug does for
    /// per-pid sets and avoids surprising aggregate semantics). An empty
    /// list is rejected by [`Recipe::validate`].
    Pids(Vec<Pid>),
}

/// Per-process trace flag set; maps to the second argument of
/// `dbg:p/2`. When no event flag (`call`, `send`, `recv`, `procs`,
/// `running`, `garbage_collection`) is set and `Recipe::patterns` is
/// non-empty, `c` (`call`) is included at encode time; `timestamp` and
/// `arity` are modifiers and do not suppress this default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessFlags {
    /// `c`: enable call tracing for the selected processes.
    pub call: bool,
    /// `s`: emit `send` events for messages sent.
    pub send: bool,
    /// `r`: emit `receive` events for messages received.
    pub recv: bool,
    /// `p`: emit `spawn` / `link` / `exit` events.
    pub procs: bool,
    /// `running`: emit `in` / `out` events for scheduling.
    pub running: bool,
    /// `garbage_collection`: emit GC start/end events.
    pub garbage_collection: bool,
    /// `timestamp`: attach a timestamp tuple to every event.
    pub timestamp: bool,
    /// `arity`: call events carry the arity instead of the arguments.
    pub arity: bool,
}

impl ProcessFlags {
    /// Encode the flag set as the list expected by `dbg:p/2`.
    pub fn to_term(self, patterns_present: bool) -> Term {
        let mut atoms: Vec<Term> = Vec::new();
        if self.call {
            atoms.push(atom_term("c"));
        } else if patterns_present && !self.has_event_flags() {
            // No event flag set + non-empty patterns adds `c`
            // (`timestamp` and `arity` are modifiers only).
            atoms.push(atom_term("c"));
        }
        if self.send {
            atoms.push(atom_term("s"));
        }
        if self.recv {
            atoms.push(atom_term("r"));
        }
        if self.procs {
            atoms.push(atom_term("p"));
        }
        if self.running {
            atoms.push(atom_term("running"));
        }
        if self.garbage_collection {
            atoms.push(atom_term("garbage_collection"));
        }
        if self.timestamp {
            atoms.push(atom_term("timestamp"));
        }
        if self.arity {
            atoms.push(atom_term("arity"));
        }
        list_or_nil(atoms)
    }

    fn has_event_flags(self) -> bool {
        self.call || self.send || self.recv || self.procs || self.running || self.garbage_collection
    }
}

/// Bounded-session limits. Enforced client-side: when a limit fires,
/// local event delivery stops and `next_event` returns `Ok(None)` with
/// the firing limit recorded as the session's stop reason. Remote `dbg`
/// session teardown is not part of the limit transition: it runs when
/// `TraceSession::stop`
/// is called or the session is dropped.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Maximum number of trace events before auto-stop. `None` is
    /// unbounded; not recommended.
    pub max_events: Option<u64>,
    /// Wall-clock cap. `None` is unbounded.
    pub max_duration: Option<Duration>,
    /// Maximum timeout per `next_event` read. Each read is tightened
    /// to the remaining `max_duration`. `None` leaves reads unbounded
    /// only when `max_duration` is also `None`; otherwise the remaining
    /// duration supplies the timeout. `read_timeout` MUST NOT exceed
    /// `max_duration` when both are set (see [`Limits::validate`]).
    ///
    /// The same value also bounds the tracer-stream TCP connect during
    /// session setup, as one budget across every resolved address (see
    /// `tracer_client`'s `connect_timeout`); DNS resolution of the peer
    /// hostname stays outside that bound.
    pub read_timeout: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_events: None,
            max_duration: None,
            read_timeout: Some(Duration::from_secs(5)),
        }
    }
}

impl Limits {
    /// Validate cross-field invariants.
    ///
    /// Returns `InvalidRecipe` when `read_timeout` exceeds
    /// `max_duration` (a quiet stream cannot block the iterator past
    /// the wall-clock cap), when `read_timeout` is zero (`None` is
    /// "no timeout"; `Some(zero)` is not, and std's
    /// `TcpStream::set_read_timeout` rejects a zero duration outright),
    /// or when `max_events` is `Some(0)`: the reader delivers an event
    /// and then honors the stop decision, so a zero cap would still
    /// admit one event.
    pub fn validate(&self) -> Result<(), TraceClientError> {
        if let (Some(max_dur), Some(rt)) = (self.max_duration, self.read_timeout)
            && rt > max_dur
        {
            return Err(TraceClientError::InvalidRecipe(
                "Limits::read_timeout must not exceed Limits::max_duration",
            ));
        }
        if self.read_timeout.is_some_and(|rt| rt.is_zero()) {
            return Err(TraceClientError::InvalidRecipe(
                "Limits::read_timeout of zero is rejected by TcpStream::set_read_timeout; \
                 use None for unbounded reads",
            ));
        }
        if self.max_events == Some(0) {
            return Err(TraceClientError::InvalidRecipe(
                "Limits::max_events of zero admits no events; use a positive cap",
            ));
        }
        Ok(())
    }
}

pub use crate::deps::erly_rpc::RpcEnvelope;

/// Encode all RPC envelopes a recipe needs, in dispatch order:
///
/// 1. One `dbg:tp` / `dbg:tpl` call per pattern.
/// 2. One `dbg:p` call per process selector entry.
///
/// `dbg:tracer/2` is encoded separately by [`encode_tracer_call`]
/// because it depends on the trace-port spec returned by the prior
/// `dbg:trace_port` round trip.
pub fn encode_recipe_envelopes(recipe: &Recipe) -> Result<Vec<RpcEnvelope>, TraceClientError> {
    recipe.validate()?;
    let mut out = Vec::with_capacity(recipe.patterns.len() + 1);

    let dbg = Atom::known("dbg");
    for pat in &recipe.patterns {
        out.push(encode_pattern(dbg.clone(), pat)?);
    }

    let flags_term = recipe.flags.to_term(!recipe.patterns.is_empty());
    match &recipe.processes {
        ProcessSelector::All => out.push(p_envelope(dbg.clone(), atom_term("all"), &flags_term)),
        ProcessSelector::Existing => {
            out.push(p_envelope(dbg.clone(), atom_term("existing"), &flags_term))
        }
        ProcessSelector::New => out.push(p_envelope(dbg.clone(), atom_term("new"), &flags_term)),
        ProcessSelector::Pids(pids) => {
            for pid in pids {
                out.push(p_envelope(dbg.clone(), Term::Pid(pid.clone()), &flags_term));
            }
        }
    }

    Ok(out)
}

/// Encode the `dbg:tracer(port, PortFun)` call.
///
/// `port_fun` is the Term returned by a prior
/// `dbg:trace_port(ip, 0)` RPC call. `dbg:tracer/2` invokes it on the
/// remote node to actually open the IP-port driver and start
/// listening.
pub fn encode_tracer_call(port_fun: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("dbg"),
        function: Atom::known("tracer"),
        args: list_or_nil(vec![atom_term("port"), port_fun]),
        label: "dbg:tracer",
    }
}

/// Encode the `dbg:trace_port(ip, 0)` call: the first round trip
/// used to obtain the port-spec fun.
///
/// Wire shape: `dbg:trace_port(ip, 0)` returns a fun the remote node
/// can call to open a fresh trace-ip-driver port.
pub fn encode_trace_port_spec_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("dbg"),
        function: Atom::known("trace_port"),
        args: list_or_nil(vec![atom_term("ip"), Term::SmallInteger(0)]),
        label: "dbg:trace_port",
    }
}

/// Encode the `dbg:trace_port_control(Node, get_listen_port)` call:
/// asks the remote dbg server which TCP port the trace-ip driver is
/// listening on.
///
/// `node` is the remote node atom (the `peer.name` of the established
/// dist connection); the call is invoked over RPC against that same
/// node, but `dbg:trace_port_control/2` is keyed on the node where the
/// trace port lives.
pub fn encode_trace_port_control_call(node: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("dbg"),
        function: Atom::known("trace_port_control"),
        args: list_or_nil(vec![Term::Atom(node), atom_term("get_listen_port")]),
        label: "dbg:trace_port_control",
    }
}

/// Encode the `dbg:session_destroy(DbgServer)` cleanup call.
///
/// `dbg_server` is the pid the peer's `dbg:tracer/2` returned as
/// `{ok, DbgServer}`: the dbg server that recorded our tracer and
/// owns the trace session holding every pattern this client installed.
/// Destroying that session releases all of its trace settings,
/// including the `dbg:tpe` receive discriminator, and stops the dbg
/// server. Targeting the acknowledged pid keeps teardown on our own
/// dbg instance even if the peer's registered default dbg server was
/// replaced in the meantime; `dbg:stop/0` would resolve whatever the
/// calling rpc worker sees, which on a remote worker is always the
/// default registered server. References: `lib/runtime_tools/src/dbg.erl`
/// (`stop/0` delegating to `session_destroy/1`, `tracer/2` replying
/// `{ok, self()}`).
pub fn encode_session_destroy_call(dbg_server: &Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("dbg"),
        function: Atom::known("session_destroy"),
        args: list_or_nil(vec![Term::Pid(dbg_server.clone())]),
        label: "dbg:session_destroy",
    }
}

/// Encode the `dbg:tpe('receive', MatchSpec)` call that installs the
/// node-discriminator match spec on the traced dbg session.
///
/// This match spec rewrites every `'receive'` trace event produced by
/// that session to include the Node atom as the match-spec result:
///
/// ```erlang
/// dbg:tpe('receive',
///     [{ ['$1', '_', '_'], [], [{message, '$1'}] }])
/// ```
///
/// Head pattern `['$1', '_', '_']` captures `[Node, Sender, Msg]`
/// per `dbg.erl` (`tpe/2` docs), binding `'$1'` to Node. The body
/// action `{message, '$1'}` appends Node as the match-spec result of
/// the trace tuple: `{trace, Pid, 'receive', Msg, Node}`.
///
/// For the after-N timeout branch, ERTS passes `am_clock_service` as
/// the from-arg; Node surfaces as the atom `clock_service`. For real
/// message consumption, Node is the actual node atom (e.g.
/// `nonode@nohost` or `node@host`). Callers distinguish the two
/// cases by checking `Node == clock_service AND Msg == timeout` (the
/// AND-Msg condition rules out `time_offset` monitor messages which
/// also originate from clock_service but carry a 5-tuple `'CHANGE'`
/// message, not a bare `timeout` atom).
///
/// The call must go through `dbg:tpe/2`, not the legacy
/// `erlang:trace_pattern/3`: since OTP 27 dbg installs patterns on
/// its own trace session, and the legacy three-arity call stages the
/// event pattern on the unrelated default session where the tracer
/// never sees it. `dbg:tpe/2` routes through the dbg server and
/// affects every node its tracer covers. It is idempotent:
/// installing the same spec twice is harmless.
pub fn encode_receive_match_spec_call() -> RpcEnvelope {
    // Match spec: [{ ['$1', '_', '_'], [], [{message, '$1'}] }]
    let wildcard = atom_term("_");
    let dollar_1 = atom_term("$1");

    // Head pattern: list ['$1', '_', '_'] -- binds Node (args[0])
    let head = list_or_nil(vec![dollar_1.clone(), wildcard.clone(), wildcard]);

    // Guard: [] (none)
    let guard = Term::Nil;

    // Body: [{message, '$1'}]
    let message_action = Term::Tuple(vec![atom_term("message"), dollar_1]);
    let body = list_or_nil(vec![message_action]);

    // One match-spec clause: {Head, Guard, Body}
    let clause = Term::Tuple(vec![head, guard, body]);
    let match_spec = list_or_nil(vec![clause]);

    RpcEnvelope {
        module: Atom::known("dbg"),
        function: Atom::known("tpe"),
        args: list_or_nil(vec![atom_term("receive"), match_spec]),
        label: "dbg:tpe",
    }
}

fn encode_pattern(dbg: Atom, pat: &Pattern) -> Result<RpcEnvelope, TraceClientError> {
    let (function_atom, args, label) = match pat {
        Pattern::Mfa {
            module,
            function,
            arity,
            action,
            scope,
        } => {
            // OTP caps function arity at 255 (erl_term.h: "arity and number
            // of free variables are both limited to 255"). Values above 255
            // are not valid BEAM function arities.
            let arity_u8 = u8::try_from(*arity).map_err(|_| {
                TraceClientError::InvalidRecipe(
                    "Pattern::Mfa arity must be 0..=255 (OTP function arity cap)",
                )
            })?;
            let action_term = encode_action(action)?;
            let func_atom = match scope {
                PatternScope::Exported => Atom::known("tp"),
                PatternScope::Local => Atom::known("tpl"),
            };
            let label: &'static str = match scope {
                PatternScope::Exported => "dbg:tp",
                PatternScope::Local => "dbg:tpl",
            };
            (
                func_atom,
                list_or_nil(vec![
                    Term::Atom(module.clone()),
                    Term::Atom(function.clone()),
                    integer_term(arity_u8),
                    action_term,
                ]),
                label,
            )
        }
        Pattern::ModuleWildcard {
            module,
            action,
            scope,
        } => {
            let action_term = encode_action(action)?;
            let func_atom = match scope {
                PatternScope::Exported => Atom::known("tp"),
                PatternScope::Local => Atom::known("tpl"),
            };
            let label: &'static str = match scope {
                PatternScope::Exported => "dbg:tp",
                PatternScope::Local => "dbg:tpl",
            };
            (
                func_atom,
                list_or_nil(vec![
                    Term::Atom(module.clone()),
                    atom_term("_"),
                    atom_term("_"),
                    action_term,
                ]),
                label,
            )
        }
        Pattern::FunctionWildcard {
            module,
            function,
            action,
            scope,
        } => {
            let action_term = encode_action(action)?;
            let func_atom = match scope {
                PatternScope::Exported => Atom::known("tp"),
                PatternScope::Local => Atom::known("tpl"),
            };
            let label: &'static str = match scope {
                PatternScope::Exported => "dbg:tp",
                PatternScope::Local => "dbg:tpl",
            };
            (
                func_atom,
                list_or_nil(vec![
                    Term::Atom(module.clone()),
                    Term::Atom(function.clone()),
                    atom_term("_"),
                    action_term,
                ]),
                label,
            )
        }
    };
    Ok(RpcEnvelope {
        module: dbg,
        function: function_atom,
        args,
        label,
    })
}

fn validate_pattern(pattern: &Pattern) -> Result<(), TraceClientError> {
    let action = match pattern {
        Pattern::Mfa { arity, action, .. } => {
            if u8::try_from(*arity).is_err() {
                return Err(TraceClientError::InvalidRecipe(
                    "Pattern::Mfa arity must be 0..=255 (OTP function arity cap)",
                ));
            }
            action
        }
        Pattern::ModuleWildcard { action, .. } | Pattern::FunctionWildcard { action, .. } => action,
    };
    validate_action(action)
}

fn validate_action(action: &PatternAction) -> Result<(), TraceClientError> {
    if let PatternAction::Raw(term) = action
        && !is_valid_match_spec_arg(term)
    {
        return Err(TraceClientError::InvalidRecipe(
            "Pattern::Raw must be a proper list \
             or a dbg built-in alias (c, x, cx, caller_trace, exception_trace, \
             caller_exception_trace)",
        ));
    }
    Ok(())
}

fn p_envelope(dbg: Atom, selector: Term, flags: &Term) -> RpcEnvelope {
    RpcEnvelope {
        module: dbg,
        function: Atom::known("p"),
        args: list_or_nil(vec![selector, flags.clone()]),
        label: "dbg:p",
    }
}

/// Encode a [`PatternAction`] into the match-spec list expected by
/// `dbg:tp/4`.
///
/// We deliberately emit explicit match-spec lists rather than dbg's
/// shorthand atoms (`c`, `x`, `cx`). dbg's atoms have surprising
/// expansions: per `dbg.erl:2789-2811` (pinned OTP 29),
///
/// - `c` -> `[{'_',[],[{message,{caller_line}}]}]` (caller_trace)
/// - `x` -> `[{'_',[],[{exception_trace}]}]`
/// - `cx` -> caller_line + exception_trace combined
///
/// None of those map cleanly to "just a call event with no extra
/// metadata," which is what callers expect from `Default`.
/// Encoding the literal match spec removes the ambiguity.
fn encode_action(action: &PatternAction) -> Result<Term, TraceClientError> {
    validate_action(action)?;
    match action {
        PatternAction::Default => Ok(match_spec_with_body(Vec::new())),
        PatternAction::ReturnTrace => Ok(match_spec_with_body(vec![Term::Tuple(vec![atom_term(
            "return_trace",
        )])])),
        PatternAction::ExceptionTrace => {
            Ok(match_spec_with_body(vec![Term::Tuple(vec![atom_term(
                "exception_trace",
            )])]))
        }
        PatternAction::Raw(term) => Ok(term.clone()),
    }
}

/// Build `[{'_', [], <body>}]`: the canonical single-clause match
/// spec used by all three named [`PatternAction`] variants.
fn match_spec_with_body(body: Vec<Term>) -> Term {
    list_or_nil(vec![Term::Tuple(vec![
        atom_term("_"),    // head pattern: match any args
        Term::Nil,         // guards: none
        list_or_nil(body), // body: action calls
    ])])
}

/// Return `true` if `t` is a valid `Pattern::Raw` argument: either an atom
/// registered by `dbg.erl:new_pattern_table/0` or a proper list, empty
/// lists included.
///
/// List members are forwarded verbatim; their match-spec semantics are
/// validated by the peer (`dbg:tp/4` rejects malformed clauses with
/// `{error, Reasons}`, which surfaces as `RemoteRefused`). Only the local
/// carrier shape is checked here. The empty list is a valid match spec,
/// not a no-op: `erlang:trace_pattern/3` treats `[]` as `true` (tracing
/// enabled, any match specification removed; `lib/kernel/src/trace.erl`
/// MatchSpec docs), and dbg's lint accepts it explicitly
/// (`lib/runtime_tools/src/dbg.erl` `lint_tp([])`). `Term::Nil` and a
/// constructed `Term::List` with no elements and a `Nil` tail encode to
/// the same `NIL_EXT` wire form, so both representations are accepted.
fn is_valid_match_spec_arg(t: &Term) -> bool {
    match t {
        Term::Nil => true,
        Term::Atom(atom) => matches!(
            atom.as_str(),
            "c" | "x" | "cx" | "caller_trace" | "exception_trace" | "caller_exception_trace"
        ),
        Term::List { tail, .. } => matches!(tail.as_ref(), Term::Nil),
        _ => false,
    }
}

/// Whether `t` is a zero-argument fun term (`EXPORT_EXT` or `NEW_FUN_EXT`
/// with arity 0), the documented shape of `dbg:trace_port/2`'s result.
/// The remote tracer invokes the factory with no arguments to open the
/// trace-ip-driver port (`lib/runtime_tools/src/dbg.erl`, `trace_port/2`
/// and `tracer/2`), so a fun of any other arity cannot be the factory.
pub fn is_zero_arg_fun(t: &Term) -> bool {
    match t {
        Term::Export(fun) => fun.arity == 0,
        Term::NewFun(fun) => fun.arity == 0,
        _ => false,
    }
}

/// Whether `label` names a pattern-setup call whose `{ok, ...}` list may
/// carry `{saved, Id}` entries. OTP reserves `saved` for pattern setup
/// (`lib/runtime_tools/src/dbg.erl` pattern save/restore paths); the
/// `dbg:p` process-flag reply lists `{matched, _}` entries only.
pub fn accepts_saved_entries(label: &str) -> bool {
    label != "dbg:p"
}

/// Build a small atom term from a statically-known string.
///
/// Delegates to [`Atom::known`], which panics if the input exceeds
/// OTP's 255-character atom cap. All literals used internally are
/// well under that limit, so this is a programmer-error guard, not
/// a runtime concern.
pub(crate) fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// Build either `Term::Nil` for empty input or a proper list with
/// a `Nil` tail otherwise.
pub(crate) fn list_or_nil(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Encode a pattern arity as a `SmallInteger`.
///
/// Takes `u8` so the type system enforces the 0..=255 range; the
/// caller uses `u8::try_from` to convert and surface an `InvalidRecipe`
/// error before this function is ever reached with an out-of-range value.
fn integer_term(n: u8) -> Term {
    Term::SmallInteger(n)
}
