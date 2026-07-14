//! ETF encoding for application BIF RPC envelopes.
//!
//! One public encoder per covered `application` BIF:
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

use crate::keys::ApplicationKey;
use crate::types::{AppTimeout, PidOrModule};

pub use erly_rpc::RpcEnvelope;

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
/// Returns `[]` when the application is not loaded; the BIF does not
/// distinguish "not loaded" from "no env".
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
