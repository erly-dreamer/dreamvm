//! ETF encoding for application BIF RPC envelopes.
//!
//! One entry point per public `AppRuntimeLive` method:
//!
//! - [`encode_which_applications_call`] -- `application:which_applications()`
//! - [`encode_get_all_env_call`] -- `application:get_all_env(App)`
//! - [`encode_get_all_key_call`] -- `application:get_all_key(App)`
//! - [`encode_get_application_call`] -- `application:get_application(Pid)`
//! - [`encode_get_key_call`] -- `application:get_key(App, Key)`

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

use crate::keys::{ApplicationKey, known_atom};

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`application`).
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Call arguments as a proper Erlang list (or `Term::Nil` for no args).
    pub args: Term,
    /// A short label used in error messages.
    pub label: &'static str,
}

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
        module: known_atom("application"),
        function: known_atom("which_applications"),
        args: Term::Nil,
        label: "application:which_applications",
    }
}

/// Encode an `application:loaded_applications()` envelope.
///
/// No args; reply is a list of `{Name, Description, Vsn}` 3-tuples
/// (identical wire shape to `which_applications/0`, per the OTP spec
/// at `lib/kernel/src/application.erl:746-749`).
///
/// Not used by [`AppRuntimeLive`] itself -- exposed for the sans-io
/// `rizer-cluster::app` consumer that delegates here.
///
/// [`AppRuntimeLive`]: crate::AppRuntimeLive
pub fn encode_loaded_applications_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("application"),
        function: known_atom("loaded_applications"),
        args: Term::Nil,
        label: "application:loaded_applications",
    }
}

/// Encode an `application:get_all_env(App)` envelope.
///
/// Reply is a list of `{atom(), term()}` 2-tuples (the full env proplist).
/// Returns `[]` when the application is not loaded; the BIF does not
/// distinguish "not loaded" from "no env".
///
/// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
/// lines 948-953.
pub fn encode_get_all_env_call(app: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("application"),
        function: known_atom("get_all_env"),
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
        module: known_atom("application"),
        function: known_atom("get_all_key"),
        args: list1(Term::Atom(app)),
        label: "application:get_all_key",
    }
}

/// Encode an `application:get_application(Pid)` envelope.
///
/// Reply is `undefined` (atom) or `{ok, AppName}`.
///
/// Reference: `lib/kernel/src/application.erl::get_application/1` spec,
/// lines 1017-1024.
pub fn encode_get_application_call(pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("application"),
        function: known_atom("get_application"),
        args: list1(Term::Pid(pid)),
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
    let key_atom = Term::Atom(known_atom(key.atom_name()));
    RpcEnvelope {
        module: known_atom("application"),
        function: known_atom("get_key"),
        args: Term::List {
            elements: vec![Term::Atom(app), key_atom],
            tail: Box::new(Term::Nil),
        },
        label: "application:get_key",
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
