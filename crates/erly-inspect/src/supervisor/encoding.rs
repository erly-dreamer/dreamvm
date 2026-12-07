//! ETF encoding for `supervisor` BIF RPC envelopes.
//!
//! One entry point per public `SupervisorClient` method:
//!
//! - [`encode_which_children_call`] -- `supervisor:which_children(SupRef)`
//! - [`encode_which_child_call`] -- `supervisor:which_child(SupRef, Id)`
//! - [`encode_count_children_call`] -- `supervisor:count_children(SupRef)`
//! - [`encode_get_childspec_call`] -- `supervisor:get_childspec(SupRef, Id)`
//! - [`encode_get_callback_module_call`] -- `supervisor:get_callback_module(Pid)`
//!
//! Helper constructors:
//!
//! - [`sup_local`] -- encode a locally-registered supervisor name.
//! - [`sup_pid`] -- encode a supervisor by pid.
//!
//! Every function always encodes the exact arity defined in OTP's
//! `supervisor` module. `SupRef` is an open `Term` so all five wire
//! forms (`Name :: atom()`, `{Name, Node}`, `{global, Name}`,
//! `{via, Mod, Name}`, `pid()`) compose without conversion noise.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid};

use crate::supervisor::{AutoShutdown, SupervisorTimeout};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `supervisor:which_children(SupRef)` envelope.
///
/// Returns `[{Id, Child, Type, Modules}]` where each element describes
/// one child specification and its current process state.
///
/// `SupRef` is an arbitrary `term()` per the OTP type definition
/// (`sup_ref()` -- `atom() | {Name, Node} | {global, Name} | {via, Mod, Name} | pid()`).
/// Use [`sup_local`] or [`sup_pid`] for the two most common forms.
///
/// Reference: `lib/stdlib/src/supervisor.erl::which_children/1` spec,
/// lines 777-784.
pub fn encode_which_children_call(sup_ref: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("which_children"),
        args: list1(sup_ref),
        label: "supervisor:which_children",
    }
}

/// Encode a `supervisor:which_child(SupRef, Id)` envelope.
///
/// Returns `{ok, {Id, Child, Type, Modules}}` when found or
/// `{error, not_found}` when no child has the requested identifier.
///
/// This query is available on OTP 28 and later.
pub fn encode_which_child_call(sup_ref: Term, id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("which_child"),
        args: list2(sup_ref, id),
        label: "supervisor:which_child",
    }
}

/// Encode `supervisor:check_childspecs(ChildSpecs)`.
pub fn encode_check_childspecs_call(child_specs: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("check_childspecs"),
        args: list1(child_specs),
        label: "supervisor:check_childspecs",
    }
}

/// Encode `supervisor:check_childspecs(ChildSpecs, AutoShutdown)`.
pub fn encode_check_childspecs_with_auto_shutdown_call(
    child_specs: Term,
    auto_shutdown: AutoShutdown,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("check_childspecs"),
        args: list2(
            child_specs,
            Term::Atom(Atom::known(auto_shutdown.atom_name())),
        ),
        label: "supervisor:check_childspecs",
    }
}

/// Encode a `supervisor:count_children(SupRef)` envelope.
///
/// Returns a proplist `[{specs,N}, {active,N}, {supervisors,N}, {workers,N}]`
/// with the four guaranteed counter keys.
///
/// Reference: `lib/stdlib/src/supervisor.erl::count_children/1` spec,
/// lines 822-830.
pub fn encode_count_children_call(sup_ref: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("count_children"),
        args: list1(sup_ref),
        label: "supervisor:count_children",
    }
}

/// Encode a `supervisor:get_childspec(SupRef, Id)` envelope.
///
/// Returns `{ok, ChildSpec}` when found or `{error, not_found}` when the
/// id does not exist. The decoder maps `{error, not_found}` to `Ok(None)`
/// and `{ok, Spec}` to `Ok(Some(Term))`.
///
/// `Id` is an arbitrary `term()` (`child_id() :: term()` per the OTP
/// type definition).
///
/// Reference: `lib/stdlib/src/supervisor.erl::get_childspec/2` spec,
/// lines 752-758.
pub fn encode_get_childspec_call(sup_ref: Term, id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("get_childspec"),
        args: list2(sup_ref, id),
        label: "supervisor:get_childspec",
    }
}

/// Encode a `supervisor:get_callback_module(Pid)` envelope.
///
/// Returns the supervisor's callback module as a bare `atom()` -- OTP's
/// spec is `get_callback_module(Pid) -> Module when Module :: atom()`
/// (`lib/stdlib/src/supervisor.erl:917-929`); there is no `{ok, _}`
/// wrapper. The remote function is itself a thin wrapper over
/// `sys:get_status/1`, so the RPC runs that introspection on the peer
/// and returns just the module atom.
///
/// Unlike the `which_children` / `count_children` queries, this one takes
/// a `pid()` (not a `sup_ref()`): the OTP spec is `Pid :: pid()`, so the
/// argument is typed `Pid` here rather than an open `Term`. Obtain the
/// supervisor pid from `which_children` on a parent or `erlang:whereis/1`.
pub fn encode_get_callback_module_call(pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("get_callback_module"),
        args: list1(Term::Pid(pid)),
        label: "supervisor:get_callback_module",
    }
}

/// Encode a `supervisor:start_child(SupRef, ChildSpecOrArgs)` envelope.
///
/// **Destructive.** Dynamically adds a child spec and starts the corresponding
/// child process, or (for `simple_one_for_one` supervisors) appends extra args
/// to the existing child spec's start args and starts a new child.
///
/// `child_spec_or_args` is an arbitrary `Term`:
/// - For regular supervisors: a child spec (map form `#{id => ..., start => ...}`
///   since OTP-18, or the legacy 6-tuple form for backward compat).
/// - For `simple_one_for_one` supervisors: a list of extra args `[term()]`.
///
/// The caller is responsible for constructing the spec or arg list as a `Term`.
/// For the typed map-form builder see [`encode_start_child_call_typed`].
///
/// Returns `{ok, Child} | {ok, Child, Info} | {error, already_present} |
/// {error, {already_started, Child}} | {error, Reason :: term()}`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::start_child/2` spec,
/// lines 644-651.
pub fn encode_start_child_call(sup_ref: Term, child_spec_or_args: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("start_child"),
        args: list2(sup_ref, child_spec_or_args),
        label: "supervisor:start_child",
    }
}

/// Encode a `supervisor:start_child(SupRef, ChildSpec)` envelope from a typed
/// [`crate::supervisor::child_spec::ChildSpec`].
///
/// Encodes `spec` via [`crate::supervisor::child_spec::ChildSpec::encode`] (map form) and passes the result
/// through [`encode_start_child_call`]. This is the typed companion to
/// `encode_start_child_call`; both emit the same RPC envelope shape --
/// the distinction is the builder vs raw-`Term` spec construction.
///
/// Map-form only for v0.1 (canonical since OTP-18; the same form
/// `get_childspec/2` returns). The raw-Term path remains available for the
/// legacy 6-tuple or for `simple_one_for_one` extra-arg lists.
///
/// Reference: `lib/stdlib/src/supervisor.erl::start_child/2` spec,
/// lines 644-651; `child_spec()` type lines 410-421.
pub fn encode_start_child_call_typed(
    sup_ref: Term,
    spec: &crate::supervisor::child_spec::ChildSpec,
) -> RpcEnvelope {
    encode_start_child_call(sup_ref, spec.encode())
}

/// Encode a `supervisor:restart_child(SupRef, Id)` envelope.
///
/// **Destructive.** Restarts a previously-stopped (or permanent-failed)
/// child by id. Returns `{ok, Pid} | {ok, Pid, Info} | {ok, undefined} |
/// {error, running | restarting | not_found | simple_one_for_one | term()}`.
/// `{ok, undefined}` is the success form when the child's start function
/// returns `ignore`.
/// `simple_one_for_one` fires for any `restart_child` call against a
/// `simple_one_for_one` supervisor (`supervisor.erl:1113-1114`). The
/// `term()` arm carries an arbitrary start-link failure.
///
/// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`.
pub fn encode_restart_child_call(sup_ref: Term, id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("restart_child"),
        args: list2(sup_ref, id),
        label: "supervisor:restart_child",
    }
}

/// Encode a `supervisor:terminate_child(SupRef, Id)` envelope.
///
/// **Destructive.** Terminates a running child by id. Returns
/// `ok | {error, not_found | simple_one_for_one}`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::terminate_child/2`.
pub fn encode_terminate_child_call(sup_ref: Term, id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("terminate_child"),
        args: list2(sup_ref, id),
        label: "supervisor:terminate_child",
    }
}

/// Encode a `supervisor:delete_child(SupRef, Id)` envelope.
///
/// **Destructive.** Removes a child spec from the supervisor. The
/// child must be stopped first via `terminate_child`. Returns
/// `ok | {error, running | restarting | not_found |
/// simple_one_for_one}`.
///
/// Reference: `lib/stdlib/src/supervisor.erl::delete_child/2`.
pub fn encode_delete_child_call(sup_ref: Term, id: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("delete_child"),
        args: list2(sup_ref, id),
        label: "supervisor:delete_child",
    }
}

/// Encode `supervisor:stop(SupRef)`.
///
/// **Destructive.** Synchronously stops the supervisor and its process tree
/// with reason `normal` and timeout `infinity`. The reply is the atom `ok`.
///
/// This operation is available on OTP 29 and later.
pub fn encode_stop_call(sup_ref: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("stop"),
        args: list1(sup_ref),
        label: "supervisor:stop",
    }
}

/// Encode `supervisor:stop(SupRef, Reason, Timeout)`.
///
/// **Destructive.** Synchronously stops the supervisor and its process tree.
/// `reason` is preserved as the arbitrary Erlang term accepted by OTP.
/// `timeout` is encoded as a non-negative millisecond integer or `infinity`.
/// The reply is the atom `ok`.
///
/// This operation is available on OTP 29 and later.
pub fn encode_stop_with_reason_call(
    sup_ref: Term,
    reason: Term,
    timeout: SupervisorTimeout,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("supervisor"),
        function: Atom::known("stop"),
        args: list3(sup_ref, reason, encode_timeout(timeout)),
        label: "supervisor:stop",
    }
}

// ---------------------------------------------------------------------------
// Ergonomic sup_ref helpers
// ---------------------------------------------------------------------------

/// Encode a locally-registered supervisor name as an atom.
///
/// This is the most common form: a supervisor registered via
/// `supervisor:start_link({local, MyName}, ...)` is addressed as
/// the bare atom `my_name`.
pub fn sup_local(name: Atom) -> Term {
    Term::Atom(name)
}

/// Encode a supervisor pid directly.
///
/// Used when a supervisor was started without a registered name, or when
/// the pid was obtained from `which_children` on a parent supervisor.
pub fn sup_pid(pid: Pid) -> Term {
    Term::Pid(pid)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build a one-element proper list.
fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Build a two-element proper list.
fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

/// Build a three-element proper list.
fn list3(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

fn encode_timeout(timeout: SupervisorTimeout) -> Term {
    match timeout {
        SupervisorTimeout::Infinity => Term::Atom(Atom::known("infinity")),
        SupervisorTimeout::Millis(value) if value <= i32::MAX as u64 => Term::Integer(value as i32),
        SupervisorTimeout::Millis(value) => {
            let mut remaining = value;
            let mut digits = Vec::new();
            while remaining != 0 {
                digits.push((remaining & 0xff) as u8);
                remaining >>= 8;
            }
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }
    }
}
