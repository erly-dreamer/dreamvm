//! Decoding of application BIF RPC replies.
//!
//! Entry points:
//! - [`parse_which_applications_reply`]: decodes `which_applications()` list.
//! - [`parse_get_all_env_reply`]: decodes `get_all_env(App)` proplist.
//! - [`parse_get_all_key_reply`]: decodes `get_all_key(App)` -- `undefined | {ok, [...]}`
//! - [`parse_get_application_reply`]: decodes `get_application(Pid)` -- `undefined | {ok, Atom}`
//! - [`parse_get_key_reply`]: decodes `get_key(App, Key)` -- `undefined | {ok, Value}`

use rizer_etf::{
    Term, decode_string, describe_term, expect_atom, expect_list_ref, expect_tuple_ref,
};
use rizer_rpc::is_badrpc;
use rizer_symbols::Atom;

use crate::error::{AppRuntimeError, ErrorKey};
use crate::keys::ApplicationKey;
use crate::types::{
    AppKeys, ApplicationEntry, ApplicationKeyValue, IntegerOrInfinity, ModCallback, StartPhase,
};

// ---------------------------------------------------------------------------
// which_applications
// ---------------------------------------------------------------------------

/// Parse the reply from `application:which_applications/0`.
///
/// Reply is a list of `{Name, Description, Vsn}` 3-tuples. `Description` and
/// `Vsn` arrive as charlists or binaries.
///
/// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
/// lines 710-716.
pub fn parse_which_applications_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<ApplicationEntry>, AppRuntimeError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::WhichApplications,
        got,
    };
    let elems = expect_list_ref(&term).map_err(map_err)?;
    let mut entries = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 3).map_err(map_err)?;
        let name = expect_atom(&tup[0]).map_err(map_err)?;
        let description = decode_string(&tup[1]).map_err(map_err)?;
        let version = decode_string(&tup[2]).map_err(map_err)?;
        entries.push(ApplicationEntry {
            name,
            description,
            version,
        });
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// get_all_env
// ---------------------------------------------------------------------------

/// Parse the reply from `application:get_all_env(App)`.
///
/// Reply is a list of `{atom(), term()}` 2-tuples. Returns `[]` for
/// unknown / unloaded applications; the BIF does not distinguish.
///
/// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
/// lines 948-953.
pub fn parse_get_all_env_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<(Atom, Term)>, AppRuntimeError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::GetAllEnv,
        got,
    };
    let elems = expect_list_ref(&term).map_err(map_err)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2).map_err(map_err)?;
        let key = expect_atom(&tup[0]).map_err(map_err)?;
        let val = tup[1].clone();
        pairs.push((key, val));
    }
    Ok(pairs)
}

// ---------------------------------------------------------------------------
// get_all_key
// ---------------------------------------------------------------------------

/// Parse the reply from `application:get_all_key(App)`.
///
/// `undefined` -> `Ok(None)`.
/// `{ok, [{Key, Val},...]}` -> `Ok(Some(AppKeys))`.
///
/// Reference: `lib/kernel/src/application.erl::get_all_key/1` spec,
/// lines 996-1002.
pub fn parse_get_all_key_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<AppKeys>, AppRuntimeError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        _ => {}
    }
    // Expect {ok, [{Key, Val}, ...]}
    let tup = match &term {
        Term::Tuple(t) if t.len() == 2 => t,
        other => {
            return Err(AppRuntimeError::DecodeKey {
                call,
                key: ErrorKey::GetAllKeyShape,
                got: describe_term(other),
            });
        }
    };
    match &tup[0] {
        Term::Atom(a) if a.as_str() == "ok" => {}
        other => {
            return Err(AppRuntimeError::DecodeKey {
                call,
                key: ErrorKey::GetAllKeyShape,
                got: describe_term(other),
            });
        }
    }
    // Now tup[1] should be the key-value list.
    let kv_list = match &tup[1] {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        other => {
            return Err(AppRuntimeError::DecodeKey {
                call,
                key: ErrorKey::GetAllKeyShape,
                got: describe_term(other),
            });
        }
    };
    let mut keys = AppKeys::default();
    for entry in kv_list {
        let pair = expect_tuple_ref(entry, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: ErrorKey::GetAllKeyShape,
            got,
        })?;
        let key_atom = match &pair[0] {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKeyShape,
                    got: describe_term(other),
                });
            }
        };
        let val = pair[1].clone();
        match key_atom.as_str() {
            "description" => {
                let s = decode_string(&val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Description),
                    got,
                })?;
                keys.description = Some(s);
            }
            "vsn" => {
                let s = decode_string(&val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Vsn),
                    got,
                })?;
                keys.vsn = Some(s);
            }
            "id" => {
                let s = decode_string(&val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Id),
                    got,
                })?;
                keys.id = Some(s);
            }
            "modules" => {
                let atoms =
                    decode_atom_list(&val, ErrorKey::GetAllKey(ApplicationKey::Modules), call)?;
                keys.modules = Some(atoms);
            }
            "maxP" => {
                let ioi = decode_integer_or_infinity(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::MaxP),
                    call,
                )?;
                keys.max_p = Some(ioi);
            }
            "maxT" => {
                let ioi = decode_integer_or_infinity(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::MaxT),
                    call,
                )?;
                keys.max_t = Some(ioi);
            }
            "registered" => {
                let atoms =
                    decode_atom_list(&val, ErrorKey::GetAllKey(ApplicationKey::Registered), call)?;
                keys.registered = Some(atoms);
            }
            "included_applications" => {
                let atoms = decode_atom_list(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::IncludedApplications),
                    call,
                )?;
                keys.included_applications = Some(atoms);
            }
            "optional_applications" => {
                let atoms = decode_atom_list(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::OptionalApplications),
                    call,
                )?;
                keys.optional_applications = Some(atoms);
            }
            "applications" => {
                let atoms = decode_atom_list(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::Applications),
                    call,
                )?;
                keys.applications = Some(atoms);
            }
            "env" => {
                let pairs =
                    decode_env_proplist(&val, ErrorKey::GetAllKey(ApplicationKey::Env), call)?;
                keys.env = Some(pairs);
            }
            "mod" => {
                let cb = decode_mod_callback(&val, ErrorKey::GetAllKey(ApplicationKey::Mod), call)?;
                keys.mod_callback = Some(cb);
            }
            "start_phases" => {
                let sp = decode_start_phases(
                    &val,
                    ErrorKey::GetAllKey(ApplicationKey::StartPhases),
                    call,
                )?;
                keys.start_phases = Some(sp);
            }
            _ => {
                // Vendor / long-tail key: preserve in `other`.
                keys.other.push((key_atom, val));
            }
        }
    }
    Ok(Some(keys))
}

// ---------------------------------------------------------------------------
// get_application
// ---------------------------------------------------------------------------

/// Parse the reply from `application:get_application(Pid)`.
///
/// `undefined` -> `Ok(None)`.
/// `{ok, Name}` -> `Ok(Some(Name))`.
///
/// Reference: `lib/kernel/src/application.erl::get_application/1` spec,
/// lines 1017-1024.
pub fn parse_get_application_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<Atom>, AppRuntimeError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        _ => {}
    }
    match &term {
        Term::Tuple(t) if t.len() == 2 => {
            if !matches!(&t[0], Term::Atom(a) if a.as_str() == "ok") {
                return Err(AppRuntimeError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                });
            }
            match &t[1] {
                Term::Atom(a) => Ok(Some(a.clone())),
                other => Err(AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetApplication,
                    got: describe_term(other),
                }),
            }
        }
        _ => Err(AppRuntimeError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// get_key
// ---------------------------------------------------------------------------

/// Parse the reply from `application:get_key(App, Key)`.
///
/// `undefined` -> `Ok(None)`.
/// `{ok, Value}` -> `Ok(Some(ApplicationKeyValue))` decoded per key.
///
/// Reference: `lib/kernel/src/application.erl::get_key/2` spec,
/// lines 972-978.
pub fn parse_get_key_reply(
    term: Term,
    key: ApplicationKey,
    call: &'static str,
) -> Result<Option<ApplicationKeyValue>, AppRuntimeError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        _ => {}
    }
    // Expect {ok, Value}
    let inner = match &term {
        Term::Tuple(t) if t.len() == 2 => {
            if !matches!(&t[0], Term::Atom(a) if a.as_str() == "ok") {
                return Err(AppRuntimeError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                });
            }
            t[1].clone()
        }
        _ => {
            return Err(AppRuntimeError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };
    let val = decode_key_value(inner, key, call)?;
    Ok(Some(val))
}

// ---------------------------------------------------------------------------
// Per-key value decoder
// ---------------------------------------------------------------------------

/// Decode a raw term to the appropriate `ApplicationKeyValue` arm.
pub(crate) fn decode_key_value(
    val: Term,
    key: ApplicationKey,
    call: &'static str,
) -> Result<ApplicationKeyValue, AppRuntimeError> {
    let err_key = ErrorKey::GetKey(key);
    match key {
        ApplicationKey::Description | ApplicationKey::Vsn | ApplicationKey::Id => {
            let s = decode_string(&val).map_err(|got| AppRuntimeError::DecodeKey {
                call,
                key: err_key,
                got,
            })?;
            Ok(ApplicationKeyValue::String(s))
        }
        ApplicationKey::Modules
        | ApplicationKey::Registered
        | ApplicationKey::IncludedApplications
        | ApplicationKey::OptionalApplications
        | ApplicationKey::Applications => {
            let atoms = decode_atom_list(&val, err_key, call)?;
            Ok(ApplicationKeyValue::AtomList(atoms))
        }
        ApplicationKey::MaxP | ApplicationKey::MaxT => {
            let ioi = decode_integer_or_infinity(&val, err_key, call)?;
            Ok(ApplicationKeyValue::IntegerOrInfinity(ioi))
        }
        ApplicationKey::Env => {
            let pairs = decode_env_proplist(&val, err_key, call)?;
            Ok(ApplicationKeyValue::Env(pairs))
        }
        ApplicationKey::Mod => {
            let cb = decode_mod_callback(&val, err_key, call)?;
            Ok(ApplicationKeyValue::Mod(cb))
        }
        ApplicationKey::StartPhases => {
            let sp = decode_start_phases(&val, err_key, call)?;
            Ok(ApplicationKeyValue::StartPhases(sp))
        }
    }
}

// ---------------------------------------------------------------------------
// Shape decoders
// ---------------------------------------------------------------------------

/// Decode an atom list: `[atom()]`.
fn decode_atom_list(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Vec<Atom>, AppRuntimeError> {
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    };
    let elems = expect_list_ref(t).map_err(map_err)?;
    let mut atoms = Vec::with_capacity(elems.len());
    for e in elems {
        atoms.push(expect_atom(e).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?);
    }
    Ok(atoms)
}

/// Decode `integer() | infinity`.
fn decode_integer_or_infinity(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<IntegerOrInfinity, AppRuntimeError> {
    match t {
        Term::Atom(a) if a.as_str() == "infinity" => Ok(IntegerOrInfinity::Infinity),
        Term::SmallInteger(n) => Ok(IntegerOrInfinity::Integer(*n as i64)),
        Term::Integer(n) => Ok(IntegerOrInfinity::Integer(*n as i64)),
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

/// Decode an env proplist: `[{atom(), term()}]`.
fn decode_env_proplist(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Vec<(Atom, Term)>, AppRuntimeError> {
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    };
    let elems = expect_list_ref(t).map_err(map_err)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let k = expect_atom(&tup[0]).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let v = tup[1].clone();
        pairs.push((k, v));
    }
    Ok(pairs)
}

/// Decode the `mod` spec key: `[] | {atom(), [term()]}`.
///
/// `[]` (Nil) -> `None` (library application).
/// `{Module, [Args]}` -> `Some(ModCallback)`.
fn decode_mod_callback(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Option<ModCallback>, AppRuntimeError> {
    match t {
        Term::Nil => Ok(None),
        Term::Tuple(elems) if elems.len() == 2 => {
            let module = expect_atom(&elems[0]).map_err(|got| AppRuntimeError::DecodeKey {
                call,
                key: key.clone(),
                got,
            })?;
            let args = match &elems[1] {
                Term::Nil => Vec::new(),
                Term::List { elements, .. } => elements.clone(),
                other => {
                    return Err(AppRuntimeError::DecodeKey {
                        call,
                        key,
                        got: describe_term(other),
                    });
                }
            };
            Ok(Some(ModCallback { module, args }))
        }
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

/// Decode the `start_phases` spec key: `undefined | [{atom(), [term()]}]`.
///
/// Atom `undefined` -> `None`.
/// List -> `Some(Vec<StartPhase>)`.
fn decode_start_phases(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Option<Vec<StartPhase>>, AppRuntimeError> {
    match t {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        _ => {}
    }
    let elems = expect_list_ref(t).map_err(|got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    })?;
    let mut phases = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let phase = expect_atom(&tup[0]).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let args = match &tup[1] {
            Term::Nil => Vec::new(),
            Term::List { elements, .. } => elements.clone(),
            other => {
                return Err(AppRuntimeError::DecodeKey {
                    call,
                    key,
                    got: describe_term(other),
                });
            }
        };
        phases.push(StartPhase { phase, args });
    }
    Ok(Some(phases))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn atom_term(s: &str) -> Term {
        Term::Atom(atom(s))
    }

    fn badrpc(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("badrpc"), reason])
    }

    fn exit_tuple(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("EXIT"), reason])
    }

    // ---- parse_which_applications_reply ----

    #[test]
    fn which_applications_badrpc_nodedown_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_which_applications_reply(term, "application:which_applications");
        assert!(
            matches!(
                result,
                Err(AppRuntimeError::BadRpc {
                    call: "application:which_applications",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn which_applications_badrpc_exit_tuple_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) =
            parse_which_applications_reply(term, "application:which_applications")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    // ---- parse_get_all_env_reply ----

    #[test]
    fn get_all_env_badrpc_nodedown_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_get_all_env_reply(term, "application:get_all_env");
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_all_env_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("undef"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) =
            parse_get_all_env_reply(term, "application:get_all_env")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    // ---- parse_get_all_key_reply ----

    #[test]
    fn get_all_key_badrpc_nodedown_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_get_all_key_reply(term, "application:get_all_key");
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_all_key_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("badarg"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) =
            parse_get_all_key_reply(term, "application:get_all_key")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    // ---- parse_get_application_reply ----

    #[test]
    fn get_application_badrpc_nodedown_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_get_application_reply(term, "application:get_application");
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_application_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) =
            parse_get_application_reply(term, "application:get_application")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    // ---- parse_get_key_reply ----

    #[test]
    fn get_key_badrpc_nodedown_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_get_key_reply(
            term,
            crate::keys::ApplicationKey::Description,
            "application:get_key",
        );
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_key_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("undef"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) = parse_get_key_reply(
            term,
            crate::keys::ApplicationKey::Description,
            "application:get_key",
        ) else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }
}
