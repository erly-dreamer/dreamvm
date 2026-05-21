//! ETF encoding for application BIF RPC envelopes.
//!
//! One public encoder per covered `application` BIF:
//!
//! - [`encode_which_applications_call`] -- `application:which_applications()`
//! - [`encode_loaded_applications_call`] -- `application:loaded_applications()`
//! - [`encode_get_all_env_call`] -- `application:get_all_env(App)`
//! - [`encode_get_all_key_call`] -- `application:get_all_key(App)`
//! - [`encode_get_application_call`] -- `application:get_application(PidOrModule)`
//! - [`encode_get_key_call`] -- `application:get_key(App, Key)`

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::keys::{ApplicationKey, known_atom};
use crate::types::PidOrModule;

pub use rizer_rpc::RpcEnvelope;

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
/// Not used by `rizer_app_runtime_live::AppRuntimeLive` itself --
/// exposed for the sans-io `rizer-cluster::app` consumer that
/// delegates here.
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
        module: known_atom("application"),
        function: known_atom("get_application"),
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
