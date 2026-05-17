//! Decoding of application BIF RPC replies.
//!
//! Entry points:
//! - [`parse_which_applications_reply`]: decodes `which_applications()` list.
//! - [`parse_get_all_env_reply`]: decodes `get_all_env(App)` proplist.
//! - [`parse_get_all_key_reply`]: decodes `get_all_key(App)` -- `undefined | {ok, [...]}`
//! - [`parse_get_application_reply`]: decodes `get_application(Pid)` -- `undefined | {ok, Atom}`
//! - [`parse_get_key_reply`]: decodes `get_key(App, Key)` -- `undefined | {ok, Value}`

use rizer_etf::{Term, describe_term};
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
    let elems = expect_list_ref(&term, ErrorKey::WhichApplications, call)?;
    let mut entries = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 3, ErrorKey::WhichApplications, call)?;
        let name = expect_atom(&tup[0], ErrorKey::WhichApplications, call)?;
        let description = decode_string(&tup[1], ErrorKey::WhichApplications, call)?;
        let version = decode_string(&tup[2], ErrorKey::WhichApplications, call)?;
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
    let elems = expect_list_ref(&term, ErrorKey::GetAllEnv, call)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2, ErrorKey::GetAllEnv, call)?;
        let key = expect_atom(&tup[0], ErrorKey::GetAllEnv, call)?;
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
        let pair = expect_tuple_ref(entry, 2, ErrorKey::GetAllKeyShape, call)?;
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
                let s =
                    decode_string(&val, ErrorKey::GetAllKey(ApplicationKey::Description), call)?;
                keys.description = Some(s);
            }
            "vsn" => {
                let s = decode_string(&val, ErrorKey::GetAllKey(ApplicationKey::Vsn), call)?;
                keys.vsn = Some(s);
            }
            "id" => {
                let s = decode_string(&val, ErrorKey::GetAllKey(ApplicationKey::Id), call)?;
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
            let s = decode_string(&val, err_key, call)?;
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
    let elems = expect_list_ref(t, key.clone(), call)?;
    let mut atoms = Vec::with_capacity(elems.len());
    for e in elems {
        atoms.push(expect_atom(e, key.clone(), call)?);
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
    let elems = expect_list_ref(t, key.clone(), call)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2, key.clone(), call)?;
        let k = expect_atom(&tup[0], key.clone(), call)?;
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
            let module = expect_atom(&elems[0], key.clone(), call)?;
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
    let elems = expect_list_ref(t, key.clone(), call)?;
    let mut phases = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple_ref(e, 2, key.clone(), call)?;
        let phase = expect_atom(&tup[0], key.clone(), call)?;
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
// Primitive helpers
// ---------------------------------------------------------------------------

pub(crate) fn decode_string(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<String, AppRuntimeError> {
    match t {
        Term::Binary(bytes) => Ok(String::from_utf8_lossy(bytes).into_owned()),
        Term::List { elements, .. } => {
            let mut s = String::with_capacity(elements.len());
            for e in elements {
                // OTP charlists are lists of valid Unicode codepoints. A bad
                // element shape (non-integer, negative, or out-of-range for
                // `char::from_u32`) is a wire-shape mismatch -- surface it as
                // `DecodeKey` rather than silently dropping the codepoint and
                // returning a string that misrepresents the source. The
                // offending term is described via `describe_term` so the
                // operator sees what shape arrived.
                let codepoint: u32 = match e {
                    Term::SmallInteger(n) if *n >= 0 => *n as u32,
                    Term::Integer(n) if *n >= 0 => *n as u32,
                    other => {
                        return Err(AppRuntimeError::DecodeKey {
                            call,
                            key,
                            got: describe_term(other),
                        });
                    }
                };
                match char::from_u32(codepoint) {
                    Some(c) => s.push(c),
                    None => {
                        return Err(AppRuntimeError::DecodeKey {
                            call,
                            key,
                            got: describe_term(e),
                        });
                    }
                }
            }
            Ok(s)
        }
        // Empty string can arrive as Nil (empty charlist).
        Term::Nil => Ok(String::new()),
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

fn expect_atom(t: &Term, key: ErrorKey, call: &'static str) -> Result<Atom, AppRuntimeError> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

pub(crate) fn expect_list_ref<'a>(
    t: &'a Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<&'a [Term], AppRuntimeError> {
    match t {
        Term::Nil => Ok(&[]),
        Term::List { elements, .. } => Ok(elements.as_slice()),
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

pub(crate) fn expect_tuple_ref<'a>(
    t: &'a Term,
    arity: usize,
    key: ErrorKey,
    call: &'static str,
) -> Result<&'a [Term], AppRuntimeError> {
    match t {
        Term::Tuple(elems) if elems.len() == arity => Ok(elems.as_slice()),
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}
