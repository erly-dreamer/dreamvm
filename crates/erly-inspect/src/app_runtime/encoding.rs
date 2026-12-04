//! ETF encoding for `application` RPC request envelopes.
//!
//! One public encoder per covered `application` module function:
//!
//! - [`encode_which_applications_call`] for `application:which_applications()`
//! - [`encode_which_applications_with_timeout_call`] for `application:which_applications(Timeout)`
//! - [`encode_loaded_applications_call`] for `application:loaded_applications()`
//! - [`encode_get_all_env_call`] for `application:get_all_env(App)`
//! - [`encode_get_all_key_call`] for `application:get_all_key(App)`
//! - [`encode_get_application_call`] for `application:get_application(PidOrModule)`
//! - [`encode_get_key_call`] for `application:get_key(App, Key)`

use erly_etf::Term;
use erly_symbols::Atom;

use crate::app_runtime::keys::ApplicationKey;
use crate::app_runtime::types::{
    AppEnv, AppTimeout, AppsArg, PidOrModule, RestartType, SetEnvOpts, StartMode,
};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode an `application:which_applications()` envelope.
///
/// No args; reply is a list of `{Name, Description, Vsn}` 3-tuples.
///
/// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
/// lines 710-716.
pub fn encode_which_applications_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("which_applications"),
        args: Term::Nil,
        label: "application:which_applications",
    }
}

/// Encode an `application:which_applications(Timeout)` envelope.
///
/// Passes `Timeout` to the `application_controller` gen_server call as its
/// internal deadline (distinct from the RPC wire layer's timeout).
/// Use [`AppTimeout::Millis`] to set an explicit millisecond bound or
/// [`AppTimeout::Infinity`] to remove the AC's internal 5 000 ms default.
///
/// The reply shape is identical to `which_applications/0`:
/// a list of `{Name, Description, Vsn}` 3-tuples.
///
/// Reference: `lib/kernel/src/application.erl::which_applications/1` spec,
/// lines 729-738.
pub fn encode_which_applications_with_timeout_call(timeout: AppTimeout) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("which_applications"),
        args: list1(timeout.to_term()),
        label: "application:which_applications/1",
    }
}

/// Encode an `application:loaded_applications()` envelope.
///
/// No args; reply is a list of `{Name, Description, Vsn}` 3-tuples
/// (identical wire shape to `which_applications/0`, per the OTP spec
/// at `lib/kernel/src/application.erl:746-749`).
///
/// Reference: `lib/kernel/src/application.erl::loaded_applications/0`
/// spec, lines 746-752.
pub fn encode_loaded_applications_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("loaded_applications"),
        args: Term::Nil,
        label: "application:loaded_applications",
    }
}

/// Encode an `application:get_all_env(App)` envelope.
///
/// Reply is a list of `{atom(), term()}` 2-tuples (the full env proplist).
/// `[]` when the controller has no stored entries for the application;
/// entries are not tied to loaded state (`set_env/3,4` inserts without
/// a loaded check).
///
/// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
/// lines 948-953.
pub fn encode_get_all_env_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("get_all_env"),
        args: list1(Term::Atom(app)),
        label: "application:get_all_env",
    }
}

/// Encode an `application:get_all_key(App)` envelope.
///
/// Reply is `undefined` (atom) or `{ok, [{Key, Val},...]}`.
///
/// Reference: `lib/kernel/src/application.erl::get_all_key/1` spec,
/// lines 996-1002.
pub fn encode_get_all_key_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("get_all_key"),
        args: list1(Term::Atom(app)),
        label: "application:get_all_key",
    }
}

/// Encode an `application:get_application(PidOrModule)` envelope.
///
/// OTP accepts either a `pid()` (the application the process belongs to, via
/// its group leader) or a `module()` atom (the application that declared the
/// module in its `.app` resource).
///
/// Reply is `undefined` (atom) or `{ok, AppName}` for both forms.
///
/// Reference: `lib/kernel/src/application.erl::get_application/1` spec and
/// clauses, lines 1017-1029.
pub fn encode_get_application_call(arg: PidOrModule) -> RpcEnvelope {
    let arg_term = match arg {
        PidOrModule::Pid(pid) => Term::Pid(pid),
        PidOrModule::Module(module) => Term::Atom(module),
    };
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("get_application"),
        args: list1(arg_term),
        label: "application:get_application",
    }
}

/// Encode an `application:get_key(App, Key)` envelope.
///
/// Reply is `undefined` (atom) or `{ok, Value}`.
///
/// Reference: `lib/kernel/src/application.erl::get_key/2` spec,
/// lines 972-978.
pub fn encode_get_key_call(app: Atom, key: ApplicationKey) -> RpcEnvelope {
    let key_atom = Term::Atom(Atom::known(key.atom_name()));
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("get_key"),
        args: list2(Term::Atom(app), key_atom),
        label: "application:get_key",
    }
}

// ---------------------------------------------------------------------------
// Mutation encoders: load / unload / start / stop / ensure_started / permit
// ---------------------------------------------------------------------------
//
// These functions share the `'ok' | {'error', Reason}` reply shape decoded by
// `parse_mutation_reply`. `load/1` only covers the `Application :: atom()`
// form of `AppDescr`: the raw `application_spec()` tuple form, the `load/2`
// distributed-nodes variant, and `takeover/2` are left out, all three
// hinging on either a disproportionate one-off type (the full `.app`
// resource tuple, or the `Nodes :: [node() | tuple_of(node())]`
// priority-group union) for a rarely used legacy path.

/// Encode an `application:load(Application)` envelope.
///
/// Loads the application specification (from the `Application.app` resource
/// file found on the remote node's code path) into the application
/// controller. Does not start the application; pair with [`encode_start_call`]
/// or use [`encode_ensure_all_started_call`] to load-then-start dependencies.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::load/1` spec, lines 210-213;
/// clause at lines 215-216.
pub fn encode_load_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("load"),
        args: list1(Term::Atom(app)),
        label: "application:load",
    }
}

/// Encode an `application:unload(Application)` envelope.
///
/// Unloads the application specification (and any included applications'
/// specifications). Does not purge object code.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::unload/1` spec, lines
/// 289-291; clause at lines 293-294.
pub fn encode_unload_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("unload"),
        args: list1(Term::Atom(app)),
        label: "application:unload",
    }
}

/// Encode an `application:start(Application)` envelope.
///
/// Loads `Application` (if not already loaded) and starts it with the
/// default `temporary` restart type.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::start/1` spec, lines
/// 485-487; clause at lines 489-490.
pub fn encode_start_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("start"),
        args: list1(Term::Atom(app)),
        label: "application:start",
    }
}

/// Encode an `application:start(Application, RestartType)` envelope.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::start/2` spec, lines
/// 538-541; clause at lines 543.
pub fn encode_start_with_type_call(app: Atom, restart_type: RestartType) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("start"),
        args: list2(Term::Atom(app), restart_type_term(restart_type)),
        label: "application:start/2",
    }
}

/// Encode an `application:stop(Application)` envelope.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::stop/1` spec, lines 702-704;
/// clause at lines 706-707.
pub fn encode_stop_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("stop"),
        args: list1(Term::Atom(app)),
        label: "application:stop",
    }
}

/// Encode an `application:ensure_started(Application)` envelope.
///
/// Equivalent to [`encode_start_call`] except the reply is `ok` (not
/// `{error, {already_started, Application}}`) when the application is
/// already running.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::ensure_started/1` spec,
/// lines 566-568; clause at lines 570-571.
pub fn encode_ensure_started_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("ensure_started"),
        args: list1(Term::Atom(app)),
        label: "application:ensure_started",
    }
}

/// Encode an `application:ensure_started(Application, RestartType)` envelope.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::ensure_started/2` spec,
/// lines 578-581; clause at lines 583.
pub fn encode_ensure_started_with_type_call(app: Atom, restart_type: RestartType) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("ensure_started"),
        args: list2(Term::Atom(app), restart_type_term(restart_type)),
        label: "application:ensure_started/2",
    }
}

/// Encode an `application:permit(Application, Permission)` envelope.
///
/// Changes whether `Application` is permitted to run at the current node.
/// The application must already be loaded (via [`encode_load_call`]) for
/// this to have effect.
///
/// Reply is `ok | {error, Reason}`.
///
/// Reference: `lib/kernel/src/application.erl::permit/2` spec, lines
/// 659-662; clause at lines 664-677.
pub fn encode_permit_call(app: Atom, permission: bool) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("permit"),
        args: list2(Term::Atom(app), bool_term(permission)),
        label: "application:permit",
    }
}

// ---------------------------------------------------------------------------
// ensure_all_started
// ---------------------------------------------------------------------------

/// Encode an `application:ensure_all_started(Applications)` envelope.
///
/// Starts `Applications` and every not-yet-started dependency, in `serial`
/// mode with the default `temporary` restart type. Missing optional
/// dependencies are skipped; a missing required dependency fails the call
/// (peer behaviour per `lib/kernel/src/application.erl::ensure_all_started/3`,
/// `enqueue_or_start/6`).
///
/// Reply is `{ok, Started} | {error, {AppName, Reason}}`.
///
/// Reference: `lib/kernel/src/application.erl::ensure_all_started/1` spec,
/// lines 300-303; clause at lines 304-305.
pub fn encode_ensure_all_started_call(apps: AppsArg) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("ensure_all_started"),
        args: list1(apps_arg_term(apps)),
        label: "application:ensure_all_started",
    }
}

/// Encode an `application:ensure_all_started(Applications, Type)` envelope.
///
/// Reply is `{ok, Started} | {error, {AppName, Reason}}`.
///
/// Reference: `lib/kernel/src/application.erl::ensure_all_started/2` spec,
/// lines 310-314; clause at lines 315-316.
pub fn encode_ensure_all_started_with_type_call(
    apps: AppsArg,
    restart_type: RestartType,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("ensure_all_started"),
        args: list2(apps_arg_term(apps), restart_type_term(restart_type)),
        label: "application:ensure_all_started/2",
    }
}

/// Encode an `application:ensure_all_started(Applications, Type, Mode)`
/// envelope.
///
/// OTP-26.0+. On an older peer this surfaces as a `{badrpc, {'EXIT',
/// {undef, _}}}` envelope via [`is_badrpc`](erly_dist::rpc::is_badrpc), not a
/// decode error.
///
/// Reply is `{ok, Started} | {error, {AppName, Reason}}`.
///
/// Reference: `lib/kernel/src/application.erl::ensure_all_started/3` spec,
/// lines 344-349; clause at lines 350-352.
pub fn encode_ensure_all_started_with_mode_call(
    apps: AppsArg,
    restart_type: RestartType,
    mode: StartMode,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("ensure_all_started"),
        args: list3(
            apps_arg_term(apps),
            restart_type_term(restart_type),
            Term::Atom(Atom::known(mode.atom_name())),
        ),
        label: "application:ensure_all_started/3",
    }
}

// ---------------------------------------------------------------------------
// set_env / unset_env
// ---------------------------------------------------------------------------

/// Encode an `application:set_env(Config)` envelope.
///
/// Sets the environment for multiple applications in one call. Reply is a
/// bare `ok`: OTP's `set_env/1,2` spec type has no `{error, _}` arm --
/// validation failures raise `erlang:error({badarg, Msg}, ...)`, which
/// `rpc:call/4` wraps in a `{badrpc, {'EXIT', ...}}` envelope. Decode with
/// `parse_ok_reply`, which checks `is_badrpc` first.
///
/// Reference: `lib/kernel/src/application.erl::set_env/1` spec, lines
/// 762-765; clause at lines 767-768.
pub fn encode_set_env_call(config: Vec<AppEnv>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("set_env"),
        args: list1(app_env_config_term(config)),
        label: "application:set_env",
    }
}

/// Encode an `application:set_env(Config, Opts)` envelope.
///
/// Reply is a bare `ok` (see [`encode_set_env_call`] for the error-path
/// note).
///
/// Reference: `lib/kernel/src/application.erl::set_env/2` spec, lines
/// 799-803; clause at lines 805-809.
pub fn encode_set_env_with_opts_call(config: Vec<AppEnv>, opts: SetEnvOpts) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("set_env"),
        args: list2(app_env_config_term(config), set_env_opts_term(opts)),
        label: "application:set_env/2",
    }
}

/// Encode an `application:set_env(Application, Par, Val)` envelope.
///
/// Sets one configuration parameter for one application. Reply is a bare
/// `ok` -- the spec type has no `{error, _}` arm. Decode with
/// `parse_ok_reply`.
///
/// Reference: `lib/kernel/src/application.erl::set_env/3` spec, lines
/// 812-815; clause at lines 817-818.
pub fn encode_set_env_kv_call(app: Atom, key: Atom, val: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("set_env"),
        args: list3(Term::Atom(app), Term::Atom(key), val),
        label: "application:set_env/3",
    }
}

/// Encode an `application:set_env(Application, Par, Val, Opts)` envelope.
///
/// `Opts` is always sent as the proplist form (`[{timeout, _} | {persistent,
/// _}]`), which matches the `is_list(Opts)` clause at
/// `application.erl:854-855` regardless of which of the three arity-4
/// clauses the sugar-form caller-facing OTP API would otherwise pick --
/// the RPC caller does not go through that sugar, it targets the proplist
/// clause directly.
///
/// Reply is a bare `ok` (see [`encode_set_env_kv_call`] for the error-path
/// note).
///
/// Reference: `lib/kernel/src/application.erl::set_env/4` spec, lines
/// 844-848; clauses at lines 850-855.
pub fn encode_set_env_kv_with_opts_call(
    app: Atom,
    key: Atom,
    val: Term,
    opts: SetEnvOpts,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("set_env"),
        args: Term::List {
            elements: vec![
                Term::Atom(app),
                Term::Atom(key),
                val,
                set_env_opts_term(opts),
            ],
            tail: Box::new(Term::Nil),
        },
        label: "application:set_env/4",
    }
}

/// Encode an `application:unset_env(Application, Par)` envelope.
///
/// Removes a configuration parameter. Reply is a bare `ok` -- the spec type
/// has no `{error, _}` arm. Decode with `parse_ok_reply`.
///
/// Reference: `lib/kernel/src/application.erl::unset_env/2` spec, lines
/// 858-860; clause at lines 862-863.
pub fn encode_unset_env_call(app: Atom, key: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("unset_env"),
        args: list2(Term::Atom(app), Term::Atom(key)),
        label: "application:unset_env",
    }
}

/// Encode an `application:unset_env(Application, Par, Opts)` envelope.
///
/// `Opts` is always sent as the proplist form, same reasoning as
/// [`encode_set_env_kv_with_opts_call`].
///
/// Reply is a bare `ok` (see [`encode_unset_env_call`] for the error-path
/// note).
///
/// Reference: `lib/kernel/src/application.erl::unset_env/3` spec, lines
/// 884-887; clauses at lines 889-894.
pub fn encode_unset_env_with_opts_call(app: Atom, key: Atom, opts: SetEnvOpts) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("application"),
        function: Atom::known("unset_env"),
        args: list3(Term::Atom(app), Term::Atom(key), set_env_opts_term(opts)),
        label: "application:unset_env/3",
    }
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

/// The atom `true` or `false`.
fn bool_term(b: bool) -> Term {
    Term::Atom(Atom::known(if b { "true" } else { "false" }))
}

/// The wire atom for a [`RestartType`].
fn restart_type_term(restart_type: RestartType) -> Term {
    Term::Atom(Atom::known(restart_type.atom_name()))
}

/// The wire term for an [`AppsArg`]: a bare atom or a proper list of atoms.
fn apps_arg_term(apps: AppsArg) -> Term {
    match apps {
        AppsArg::One(app) => Term::Atom(app),
        AppsArg::Many(apps) => proper_list(apps.into_iter().map(Term::Atom).collect()),
    }
}

/// Build a proper list term, canonicalising the empty case to `Term::Nil`
/// rather than an empty `Term::List` -- both encode identically on the wire
/// (the writer collapses an empty proper list to `NIL_EXT` either way), and
/// `Term::Nil` is the canonical empty-list shape this crate's own encoders
/// hand back. (Inbound replies are a separate matter: the decoders accept
/// either a canonical `Term::Nil` or an empty proper `Term::List`.)
fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// The wire term for a `[{atom(), term()}]` proplist.
fn proplist_term(pairs: Vec<(Atom, Term)>) -> Term {
    proper_list(
        pairs
            .into_iter()
            .map(|(k, v)| Term::Tuple(vec![Term::Atom(k), v]))
            .collect(),
    )
}

/// The wire term for a [`SetEnvOpts`]: `[{timeout, T}, {persistent, B}]`
/// with absent fields omitted.
fn set_env_opts_term(opts: SetEnvOpts) -> Term {
    if opts.timeout.is_none() && opts.persistent.is_none() {
        return Term::Nil;
    }
    let mut pairs = Vec::with_capacity(2);
    if let Some(timeout) = opts.timeout {
        pairs.push((Atom::known("timeout"), timeout.to_term()));
    }
    if let Some(persistent) = opts.persistent {
        pairs.push((Atom::known("persistent"), bool_term(persistent)));
    }
    proplist_term(pairs)
}

/// The wire term for the `Config` list in `set_env/1,2`:
/// `[{Application, [{Par, Val}]}]`.
fn app_env_config_term(config: Vec<AppEnv>) -> Term {
    proper_list(
        config
            .into_iter()
            .map(|entry| {
                Term::Tuple(vec![
                    Term::Atom(entry.application),
                    proplist_term(entry.env),
                ])
            })
            .collect(),
    )
}
