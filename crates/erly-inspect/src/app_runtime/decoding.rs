//! Decoding of `application` RPC replies.
//!
//! Entry points:
//! - [`parse_which_applications_reply`]: decodes `which_applications()` list.
//! - [`parse_get_all_env_reply`]: decodes `get_all_env(App)` proplist.
//! - [`parse_get_all_key_reply`]: decodes the `undefined | {ok, [...]}` reply
//!   from `get_all_key(App)`.
//! - [`parse_get_application_reply`]: decodes the `undefined | {ok, Atom}` reply
//!   from `get_application(Pid)`.
//! - [`parse_get_key_reply`]: decodes the `undefined | {ok, Value}` reply from
//!   `get_key(App, Key)`.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{
    Term, describe_term, expect_atom, expect_list_ref, into_list, into_string, into_tuple,
    term_to_i64,
};
use erly_symbols::Atom;

use crate::app_runtime::error::{AppRuntimeError, ErrorKey};
use crate::app_runtime::keys::ApplicationKey;
use crate::app_runtime::types::{
    AppKeys, ApplicationEntry, ApplicationKeyValue, IntegerOrInfinity, ModCallback, StartPhase,
};

/// Reject a `{badrpc, Reason}` envelope, returning the inner term otherwise.
///
/// Shared by every `parse_*_reply` and by
/// [`parse_ok_undefined_envelope`]: OTP surfaces both remote crashes
/// (rex wraps them via `execute_call/3`) and caller-side nodedown as
/// `{badrpc, _}`, so every decoder must check before shape-matching.
pub(super) fn reject_badrpc(mut term: Term, call: &'static str) -> Result<Term, AppRuntimeError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(AppRuntimeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    Ok(term)
}

// ---------------------------------------------------------------------------
// which_applications
// ---------------------------------------------------------------------------

/// Parse the reply from `application:which_applications/0`.
///
/// Reply is a list of `{Name, Description, Vsn}` 3-tuples. `Description` and
/// `Vsn` arrive as charlists or binaries.
///
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::DecodeKey)` for a malformed entry tuple
/// (wrong arity, non-atom name, or undecodable string).
///
/// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
/// lines 710-716.
pub fn parse_which_applications_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<ApplicationEntry>, AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::ApplicationList,
        got,
    };
    let elems = into_list(term).map_err(map_err)?;
    let mut entries = Vec::with_capacity(elems.len());
    for e in elems {
        let mut tup = into_tuple(e, 3).map_err(map_err)?;
        let version =
            into_string(tup.pop().expect("validated tuple/3 has a version")).map_err(map_err)?;
        let description = into_string(tup.pop().expect("validated tuple/3 has a description"))
            .map_err(map_err)?;
        let name = expect_atom(&tup[0]).map_err(map_err)?;
        entries.push(ApplicationEntry {
            name,
            description,
            version,
        });
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// loaded_applications
// ---------------------------------------------------------------------------

/// Parse the reply from `application:loaded_applications/0`.
///
/// Wire shape is identical to `which_applications()`: a list of
/// `{Name, Description, Vsn}` 3-tuples. The two queries select different
/// controller state -- `loaded_applications` reads the loaded application
/// descriptors, `which_applications` the running ones -- but both produce
/// the same triple shape, so the shared tuple decoder serves both. This
/// wrapper exists so callers get the correct call label in error messages
/// without having to pass the right string by hand; the
/// [`ErrorKey::ApplicationList`] shape key names the shared row decoder,
/// not the queried operation.
///
/// Reference: `lib/kernel/src/application.erl::loaded_applications/0`,
/// delegating to `application_controller:loaded_applications/0`.
pub fn parse_loaded_applications_reply(
    term: Term,
) -> Result<Vec<ApplicationEntry>, AppRuntimeError> {
    parse_which_applications_reply(term, "application:loaded_applications")
}

// ---------------------------------------------------------------------------
// get_all_env
// ---------------------------------------------------------------------------

/// Parse the reply from `application:get_all_env(App)`.
///
/// Reply is a list of `{atom(), term()}` 2-tuples: every entry the
/// controller has stored for the application, `[]` when there are none.
/// Entries are not tied to loaded state, so an unloaded application with
/// previously set environment decodes like any other list.
///
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::DecodeKey)` for a malformed proplist pair
/// (non-2-tuple or non-atom key).
///
/// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
/// lines 948-953.
pub fn parse_get_all_env_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<(Atom, Term)>, AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::GetAllEnv,
        got,
    };
    let elems = into_list(term).map_err(map_err)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let mut tup = into_tuple(e, 2).map_err(map_err)?;
        let val = tup.pop().expect("validated tuple/2 has a value");
        let key_term = tup.pop().expect("validated tuple/2 has a key");
        let key = expect_atom(&key_term).map_err(map_err)?;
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
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::DecodeKey)` with `GetAllKeyShape` when the
/// outer `{ok, [...]}` envelope is malformed, or with `GetAllKey(key)` when a
/// specific spec key's value does not decode. Unknown keys (vendor-specific,
/// OTP-version drift) are preserved in [`AppKeys::other`] rather than
/// rejected. A repeated known key takes its last accepted value (OTP's own
/// controller emits each key once; see [`AppKeys`]).
///
/// Reference: `lib/kernel/src/application.erl::get_all_key/1` spec,
/// lines 996-1002.
pub fn parse_get_all_key_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<AppKeys>, AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    if matches!(&term, Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(None);
    }
    // Expect {ok, [{Key, Val}, ...]}
    let mut tup = into_tuple(term, 2).map_err(|got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::GetAllKeyShape,
        got,
    })?;
    let kv_term = tup.pop().expect("validated tuple/2 has a value");
    let tag = tup.pop().expect("validated tuple/2 has a tag");
    if !matches!(&tag, Term::Atom(a) if a.as_str() == "ok") {
        return Err(AppRuntimeError::DecodeKey {
            call,
            key: ErrorKey::GetAllKeyShape,
            got: describe_term(&tag),
        });
    }
    let kv_list = into_list(kv_term).map_err(|got| AppRuntimeError::DecodeKey {
        call,
        key: ErrorKey::GetAllKeyShape,
        got,
    })?;
    let mut keys = AppKeys::default();
    for entry in kv_list {
        let mut pair = into_tuple(entry, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: ErrorKey::GetAllKeyShape,
            got,
        })?;
        let val = pair.pop().expect("validated tuple/2 has a value");
        let key_term = pair.pop().expect("validated tuple/2 has a key");
        let key_atom = expect_atom(&key_term).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: ErrorKey::GetAllKeyShape,
            got,
        })?;
        match key_atom.as_str() {
            "description" => {
                let s = into_string(val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Description),
                    got,
                })?;
                keys.description = Some(s);
            }
            "vsn" => {
                let s = into_string(val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Vsn),
                    got,
                })?;
                keys.vsn = Some(s);
            }
            "id" => {
                let s = into_string(val).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::GetAllKey(ApplicationKey::Id),
                    got,
                })?;
                keys.id = Some(s);
            }
            "modules" => {
                let atoms =
                    decode_atom_list(val, ErrorKey::GetAllKey(ApplicationKey::Modules), call)?;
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
                    decode_atom_list(val, ErrorKey::GetAllKey(ApplicationKey::Registered), call)?;
                keys.registered = Some(atoms);
            }
            "included_applications" => {
                let atoms = decode_atom_list(
                    val,
                    ErrorKey::GetAllKey(ApplicationKey::IncludedApplications),
                    call,
                )?;
                keys.included_applications = Some(atoms);
            }
            "optional_applications" => {
                let atoms = decode_atom_list(
                    val,
                    ErrorKey::GetAllKey(ApplicationKey::OptionalApplications),
                    call,
                )?;
                keys.optional_applications = Some(atoms);
            }
            "applications" => {
                let atoms =
                    decode_atom_list(val, ErrorKey::GetAllKey(ApplicationKey::Applications), call)?;
                keys.applications = Some(atoms);
            }
            "env" => {
                let pairs =
                    decode_env_proplist(val, ErrorKey::GetAllKey(ApplicationKey::Env), call)?;
                keys.env = Some(pairs);
            }
            "mod" => {
                let cb = decode_mod_callback(val, ErrorKey::GetAllKey(ApplicationKey::Mod), call)?;
                keys.mod_callback = Some(cb);
            }
            "start_phases" => {
                let sp = decode_start_phases(
                    val,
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
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::UnexpectedReply)` when the shape is neither
/// `undefined` nor `{ok, Atom}`. Returns `Err(AppRuntimeError::DecodeKey)`
/// when the value is not an atom.
///
/// Reference: `lib/kernel/src/application.erl::get_application/1` spec,
/// lines 1017-1024.
pub fn parse_get_application_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<Atom>, AppRuntimeError> {
    let Some(value) = parse_ok_undefined_envelope(term, call)? else {
        return Ok(None);
    };
    match expect_atom(&value) {
        Ok(atom) => Ok(Some(atom)),
        Err(got) => Err(AppRuntimeError::DecodeKey {
            call,
            key: ErrorKey::GetApplication,
            got,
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
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::UnexpectedReply)` when the shape is neither
/// `undefined` nor `{ok, Value}`. Returns `Err(AppRuntimeError::DecodeKey)`
/// when the value does not match the declared shape for `key`.
///
/// Reference: `lib/kernel/src/application.erl::get_key/2` spec,
/// lines 972-978.
pub fn parse_get_key_reply(
    term: Term,
    key: ApplicationKey,
    call: &'static str,
) -> Result<Option<ApplicationKeyValue>, AppRuntimeError> {
    let Some(inner) = parse_ok_undefined_envelope(term, call)? else {
        return Ok(None);
    };
    let val = decode_key_value(inner, key, call)?;
    Ok(Some(val))
}

/// Decode the common `{ok, Value} | undefined` reply envelope shared by
/// the `get_application`, `get_all_key`, and `get_key` query parsers and
/// by [`super::calls::GetKey`]'s generic decode: `undefined` decodes to
/// `None`, the `{ok, Value}` payload to `Some(Value)` verbatim, and any
/// other non-badrpc shape is `Err(UnexpectedReply)` carrying the
/// supplied call label.
pub(super) fn parse_ok_undefined_envelope(
    term: Term,
    call: &'static str,
) -> Result<Option<Term>, AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    if matches!(&term, Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(None);
    }
    if !matches!(
        &term,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(a) if a.as_str() == "ok")
    ) {
        return Err(AppRuntimeError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    }
    let mut fields = into_tuple(term, 2).expect("validated {ok, _} envelope");
    Ok(Some(fields.pop().expect("validated tuple/2 has a value")))
}

// ---------------------------------------------------------------------------
// Mutation replies: load / unload / start / stop / ensure_started / permit
// ---------------------------------------------------------------------------

/// Parse the reply from an `application` mutation function whose OTP
/// spec is `'ok' | {'error', Reason}`.
///
/// `ok` -> `Ok(())`.
/// `{error, Reason}` -> `Err(AppRuntimeError::MutationFailed)`, `Reason`
/// preserved verbatim (see [`AppRuntimeError::MutationFailed`] for why it is
/// not typed further).
///
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::UnexpectedReply)` for any other shape.
///
/// Shared by `load/1`, `unload/1`, `start/1,2`, `stop/1`,
/// `ensure_started/1,2`, `permit/2`.
pub fn parse_mutation_reply(term: Term, call: &'static str) -> Result<(), AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    if matches!(&term, Term::Atom(a) if a.as_str() == "ok") {
        return Ok(());
    }
    if matches!(
        &term,
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(a) if a.as_str() == "error")
    ) {
        let mut fields = into_tuple(term, 2).expect("validated {error, _} envelope");
        return Err(AppRuntimeError::MutationFailed {
            call,
            reason: Box::new(fields.pop().expect("validated tuple/2 has a reason")),
        });
    }
    Err(AppRuntimeError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

/// Parse the reply from an `application` mutation function whose OTP
/// spec is a bare `'ok'` with no `{error, _}` arm.
///
/// `ok` -> `Ok(())`. Any other non-badrpc shape -> `Err(UnexpectedReply)`,
/// since the spec makes no provision for it (a validation failure raises
/// `erlang:error/2` on the peer, which `rpc:call/4` wraps as a badrpc
/// envelope rather than a value this decoder would see).
///
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
///
/// Shared by `set_env/1,2,3,4` and `unset_env/2,3`.
pub fn parse_ok_reply(term: Term, call: &'static str) -> Result<(), AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    if matches!(&term, Term::Atom(a) if a.as_str() == "ok") {
        Ok(())
    } else {
        Err(AppRuntimeError::UnexpectedReply {
            call,
            term: Box::new(term),
        })
    }
}

// ---------------------------------------------------------------------------
// ensure_all_started
// ---------------------------------------------------------------------------

/// Parse the reply from `application:ensure_all_started/1,2,3`.
///
/// `{ok, Started}` -> `Ok(Vec<Atom>)`, the list of applications actually
/// started by this call (already-running dependencies are omitted).
/// `{error, {AppName, Reason}}` -> `Err(AppRuntimeError::EnsureAllStartedFailed)`.
///
/// Returns `Err(AppRuntimeError::BadRpc)` for a `{badrpc, Reason}` envelope.
/// Returns `Err(AppRuntimeError::UnexpectedReply)` when the outer envelope
/// is not `{ok, _}` or `{error, {_, _}}`, including an `{error, _}` payload
/// that is not a 2-tuple. Within an accepted `{error, {AppName, Reason}}`
/// payload, a non-atom `AppName` surfaces as `Err(AppRuntimeError::DecodeKey)`
/// with `ErrorKey::EnsureAllStarted`, as does an `{ok, Started}` payload whose
/// `Started` field is not a proper list of atoms.
///
/// All three arities funnel through the same `ensure_all_started/3`
/// implementation at runtime (`application.erl:304-305,315-316`), so one
/// decoder covers all three.
///
/// Reference: `lib/kernel/src/application.erl::ensure_all_started/2` spec,
/// lines 310-314.
pub fn parse_ensure_all_started_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<Atom>, AppRuntimeError> {
    let term = reject_badrpc(term, call)?;
    let valid_shape = match &term {
        Term::Tuple(fields) if fields.len() == 2 => match &fields[0] {
            Term::Atom(a) if a.as_str() == "ok" => true,
            Term::Atom(a) if a.as_str() == "error" => {
                matches!(&fields[1], Term::Tuple(inner) if inner.len() == 2)
            }
            _ => false,
        },
        _ => false,
    };
    if !valid_shape {
        return Err(AppRuntimeError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    }
    let mut fields = into_tuple(term, 2).expect("validated ensure_all_started envelope");
    let payload = fields.pop().expect("validated tuple/2 has a payload");
    let tag = fields.pop().expect("validated tuple/2 has a tag");
    match &tag {
        Term::Atom(a) if a.as_str() == "ok" => {
            let elems = into_list(payload).map_err(|got| AppRuntimeError::DecodeKey {
                call,
                key: ErrorKey::EnsureAllStarted,
                got,
            })?;
            let mut started = Vec::with_capacity(elems.len());
            for e in elems {
                started.push(expect_atom(&e).map_err(|got| AppRuntimeError::DecodeKey {
                    call,
                    key: ErrorKey::EnsureAllStarted,
                    got,
                })?);
            }
            Ok(started)
        }
        Term::Atom(a) if a.as_str() == "error" => {
            let mut inner = into_tuple(payload, 2).expect("validated error payload");
            let reason = inner.pop().expect("validated tuple/2 has a reason");
            let app_term = inner.pop().expect("validated tuple/2 has an app");
            let app = expect_atom(&app_term).map_err(|got| AppRuntimeError::DecodeKey {
                call,
                key: ErrorKey::EnsureAllStarted,
                got,
            })?;
            Err(AppRuntimeError::EnsureAllStartedFailed {
                call,
                app,
                reason: Box::new(reason),
            })
        }
        _ => unreachable!("validated ensure_all_started tag"),
    }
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
            let s = into_string(val).map_err(|got| AppRuntimeError::DecodeKey {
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
            let atoms = decode_atom_list(val, err_key, call)?;
            Ok(ApplicationKeyValue::AtomList(atoms))
        }
        ApplicationKey::MaxP | ApplicationKey::MaxT => {
            let ioi = decode_integer_or_infinity(&val, err_key, call)?;
            Ok(ApplicationKeyValue::IntegerOrInfinity(ioi))
        }
        ApplicationKey::Env => {
            let pairs = decode_env_proplist(val, err_key, call)?;
            Ok(ApplicationKeyValue::Env(pairs))
        }
        ApplicationKey::Mod => {
            let cb = decode_mod_callback(val, err_key, call)?;
            Ok(ApplicationKeyValue::Mod(cb))
        }
        ApplicationKey::StartPhases => {
            let sp = decode_start_phases(val, err_key, call)?;
            Ok(ApplicationKeyValue::StartPhases(sp))
        }
    }
}

// ---------------------------------------------------------------------------
// Shape decoders
// ---------------------------------------------------------------------------

/// Decode an atom list: `[atom()]`.
fn decode_atom_list(
    t: Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Vec<Atom>, AppRuntimeError> {
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    };
    let elems = into_list(t).map_err(map_err)?;
    let mut atoms = Vec::with_capacity(elems.len());
    for e in elems {
        atoms.push(expect_atom(&e).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?);
    }
    Ok(atoms)
}

/// Decode `integer() | infinity`.
///
/// All three integer wire shapes decode through the same signed
/// conversion: a value that fits `i64` (either sign) surfaces as
/// [`IntegerOrInfinity::Integer`], and a wider value fails with the
/// typed `DecodeKey` error for the key. OTP stores `maxP` / `maxT` from
/// the resource options verbatim, so the decoder returns what the
/// controller returns; the `i64` storage bound is documented on
/// [`IntegerOrInfinity`].
fn decode_integer_or_infinity(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<IntegerOrInfinity, AppRuntimeError> {
    match t {
        Term::Atom(a) if a.as_str() == "infinity" => Ok(IntegerOrInfinity::Infinity),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => {
            let n = term_to_i64(t).ok_or_else(|| AppRuntimeError::DecodeKey {
                call,
                key: key.clone(),
                got: describe_term(t),
            })?;
            Ok(IntegerOrInfinity::Integer(n))
        }
        other => Err(AppRuntimeError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

/// Decode an env proplist: `[{atom(), term()}]`.
fn decode_env_proplist(
    t: Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Vec<(Atom, Term)>, AppRuntimeError> {
    let map_err = |got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    };
    let elems = into_list(t).map_err(map_err)?;
    let mut pairs = Vec::with_capacity(elems.len());
    for e in elems {
        let mut tuple = into_tuple(e, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let v = tuple.pop().expect("validated tuple/2 has a value");
        let key_term = tuple.pop().expect("validated tuple/2 has a key");
        let k = expect_atom(&key_term).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        pairs.push((k, v));
    }
    Ok(pairs)
}

/// Decode the `mod` spec key: `[] | {atom(), term()}`.
///
/// `[]` (the empty proper list, in either its decoded `Nil` form or its
/// directly-constructed `List { elements: [], tail: Nil }` form) ->
/// `None` (library application). `{Module, StartArgs}` ->
/// `Some(ModCallback)`.
///
/// `StartArgs` is typed as `term()` per `application.erl:88-93` and stored
/// verbatim by `application_controller.erl:make_appl_i/1` with no list
/// validation. Accepting any term here matches OTP's own behaviour.
fn decode_mod_callback(
    t: Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Option<ModCallback>, AppRuntimeError> {
    // Semantic empty-list recognition: over the wire `[]` decodes to `Nil`,
    // but the public parsers also accept directly-constructed `Term`
    // values, where an empty proper list is a distinct constructible shape.
    if expect_list_ref(&t).is_ok_and(|elems| elems.is_empty()) {
        return Ok(None);
    }
    let mut elems = into_tuple(t, 2).map_err(|got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    })?;
    let args = elems.pop().expect("validated tuple/2 has arguments");
    let module_term = elems.pop().expect("validated tuple/2 has a module");
    let module =
        expect_atom(&module_term).map_err(|got| AppRuntimeError::DecodeKey { call, key, got })?;
    Ok(Some(ModCallback { module, args }))
}

/// Decode the `start_phases` spec key: `undefined | [{atom(), term()}]`.
///
/// Atom `undefined` -> `None`.
/// List -> `Some(Vec<StartPhase>)`.
///
/// `PhaseArgs` is typed as `term()` per `application.erl:88-93` and stored
/// verbatim by `application_controller.erl:make_appl_i/1` with no list
/// validation. Accepting any term here matches OTP's own behaviour.
fn decode_start_phases(
    t: Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<Option<Vec<StartPhase>>, AppRuntimeError> {
    if matches!(&t, Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(None);
    }
    let elems = into_list(t).map_err(|got| AppRuntimeError::DecodeKey {
        call,
        key: key.clone(),
        got,
    })?;
    let mut phases = Vec::with_capacity(elems.len());
    for e in elems {
        let mut tuple = into_tuple(e, 2).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
        let args = tuple.pop().expect("validated tuple/2 has arguments");
        let phase_term = tuple.pop().expect("validated tuple/2 has a phase");
        let phase = expect_atom(&phase_term).map_err(|got| AppRuntimeError::DecodeKey {
            call,
            key: key.clone(),
            got,
        })?;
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
    use erly_symbols::Atom;

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn badrpc(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("badrpc"), reason])
    }

    fn exit_tuple(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("EXIT"), reason])
    }

    fn binary_term(fill: u8) -> (Term, *const u8) {
        let bytes = vec![fill; 1024];
        let allocation = bytes.as_ptr();
        (Term::Binary(bytes), allocation)
    }

    fn assert_binary_allocation(term: &Term, allocation: *const u8) {
        let Term::Binary(bytes) = term else {
            panic!("expected binary term");
        };
        assert_eq!(bytes.as_ptr(), allocation);
    }

    // ---- parse_which_applications_reply ----

    /// The reply decoder owns the reply term, so binary description bytes
    /// move into the decoded entry instead of being copied.
    #[test]
    fn which_applications_moves_string_bytes() {
        let (description, allocation) = binary_term(8);
        let entry = Term::Tuple(vec![
            atom_term("myapp"),
            description,
            Term::Binary(b"1.0.0".to_vec()),
        ]);
        let reply = Term::List {
            elements: vec![entry],
            tail: Box::new(Term::Nil),
        };
        let entries = parse_which_applications_reply(reply, "application:which_applications")
            .expect("decode entry");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].description.as_ptr(), allocation);
    }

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

    #[test]
    fn badrpc_decoder_moves_reason_term() {
        let (reason, allocation) = binary_term(1);
        let Err(AppRuntimeError::BadRpc { reason, .. }) =
            parse_which_applications_reply(badrpc(reason), "application:which_applications")
        else {
            panic!("expected BadRpc");
        };
        assert_binary_allocation(&reason, allocation);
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

    #[test]
    fn get_all_env_moves_nested_value() {
        let (value, allocation) = binary_term(2);
        let reply = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("payload"), value])],
            tail: Box::new(Term::Nil),
        };
        let pairs = parse_get_all_env_reply(reply, "application:get_all_env").expect("decode env");
        assert_binary_allocation(&pairs[0].1, allocation);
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

    #[test]
    fn get_all_key_moves_unknown_value() {
        let (value, allocation) = binary_term(3);
        let entries = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("vendor_key"), value])],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), entries]);
        let keys = parse_get_all_key_reply(reply, "application:get_all_key")
            .expect("decode keys")
            .expect("present keys");
        assert_binary_allocation(&keys.other[0].1, allocation);
    }

    #[test]
    fn get_all_key_moves_nested_environment_value() {
        let (value, allocation) = binary_term(7);
        let environment = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("payload"), value])],
            tail: Box::new(Term::Nil),
        };
        let entries = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("env"), environment])],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), entries]);
        let keys = parse_get_all_key_reply(reply, "application:get_all_key")
            .expect("decode keys")
            .expect("present keys");
        let environment = keys.env.expect("environment key");
        assert_binary_allocation(&environment[0].1, allocation);
    }

    #[test]
    fn get_all_key_rejects_improper_key_list() {
        let entries = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("description"), Term::Nil])],
            tail: Box::new(atom_term("trailing")),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), entries]);
        let result = parse_get_all_key_reply(reply, "application:get_all_key");
        assert!(matches!(
            result,
            Err(AppRuntimeError::DecodeKey {
                key: ErrorKey::GetAllKeyShape,
                ..
            })
        ));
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
            crate::app_runtime::keys::ApplicationKey::Description,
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
            crate::app_runtime::keys::ApplicationKey::Description,
            "application:get_key",
        ) else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn get_key_moves_mod_arguments() {
        let (args, allocation) = binary_term(4);
        let value = Term::Tuple(vec![atom_term("application"), args]);
        let reply = Term::Tuple(vec![atom_term("ok"), value]);
        let decoded = parse_get_key_reply(reply, ApplicationKey::Mod, "application:get_key")
            .expect("decode mod")
            .expect("present mod");
        let ApplicationKeyValue::Mod(Some(callback)) = decoded else {
            panic!("expected callback module");
        };
        assert_binary_allocation(&callback.args, allocation);
    }

    // ---- decode_integer_or_infinity BigInt arm ----

    #[test]
    fn decode_integer_or_infinity_bigint_3_billion_decodes() {
        // 3_000_000_000 > i32::MAX; OTP encodes maxP / maxT values in this
        // range as SMALL_BIG_EXT / LARGE_BIG_EXT (BigInt on our side).
        use erly_etf::{BigInt, Sign};
        let n: u32 = 3_000_000_000;
        let mut digits: Vec<u8> = n.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        let term = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        });
        let list = Term::List {
            elements: vec![Term::Tuple(vec![atom_term("maxP"), term])],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), list]);
        let keys = parse_get_all_key_reply(reply, "application:get_all_key")
            .expect("expected Ok")
            .expect("expected Some");
        assert_eq!(
            keys.max_p,
            Some(IntegerOrInfinity::Integer(3_000_000_000_i64))
        );
    }

    // ---- parse_loaded_applications_reply ----

    #[test]
    fn loaded_applications_decodes_entry() {
        // Wire shape is [{name, "desc", "1.0"}] -- identical to
        // which_applications.
        use erly_etf::Term;
        let name = Atom::known("myapp");
        let desc = Term::Binary(b"My application".to_vec());
        let vsn = Term::Binary(b"1.0.0".to_vec());
        let entry = Term::Tuple(vec![Term::Atom(name.clone()), desc, vsn]);
        let list = Term::List {
            elements: vec![entry],
            tail: Box::new(Term::Nil),
        };
        let result = parse_loaded_applications_reply(list).expect("expected Ok");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, name);
        assert_eq!(result[0].description, "My application");
        assert_eq!(result[0].version, "1.0.0");
    }

    #[test]
    fn loaded_applications_error_label_is_loaded_applications() {
        // A decode error must carry the loaded_applications call label, not
        // which_applications: mislabelling makes debugging harder. The
        // shape key names the shared application-list decoder.
        let bad = Term::Atom(Atom::known("not_a_list"));
        let err = parse_loaded_applications_reply(bad).unwrap_err();
        match &err {
            AppRuntimeError::DecodeKey { call, key, .. } => {
                assert_eq!(*call, "application:loaded_applications");
                assert_eq!(*key, ErrorKey::ApplicationList);
            }
            other => panic!("expected DecodeKey, got {other:?}"),
        }
        let msg = err.to_string();
        assert!(
            msg.contains("loaded_applications"),
            "error label missing 'loaded_applications': {msg}"
        );
        assert!(
            !msg.contains("which_applications"),
            "error label should not contain 'which_applications': {msg}"
        );
    }

    // ---- parse_mutation_reply ----

    #[test]
    fn mutation_reply_ok_atom_is_ok() {
        let result = parse_mutation_reply(atom_term("ok"), "application:start");
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn mutation_reply_error_tuple_is_mutation_failed() {
        let reason = Term::Tuple(vec![atom_term("not_started"), atom_term("kernel")]);
        let term = Term::Tuple(vec![atom_term("error"), reason.clone()]);
        let result = parse_mutation_reply(term, "application:start");
        match result {
            Err(AppRuntimeError::MutationFailed { call, reason: got }) => {
                assert_eq!(call, "application:start");
                assert_eq!(*got, reason);
            }
            other => panic!("expected MutationFailed, got {other:?}"),
        }
    }

    #[test]
    fn mutation_reply_moves_error_reason() {
        let (reason, allocation) = binary_term(5);
        let term = Term::Tuple(vec![atom_term("error"), reason]);
        let Err(AppRuntimeError::MutationFailed { reason, .. }) =
            parse_mutation_reply(term, "application:start")
        else {
            panic!("expected MutationFailed");
        };
        assert_binary_allocation(&reason, allocation);
    }

    #[test]
    fn mutation_reply_badrpc_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_mutation_reply(term, "application:load");
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn mutation_reply_unexpected_shape_is_unexpected_reply() {
        let result = parse_mutation_reply(Term::Integer(42), "application:stop");
        assert!(
            matches!(result, Err(AppRuntimeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- parse_ok_reply ----

    #[test]
    fn ok_reply_ok_atom_is_ok() {
        let result = parse_ok_reply(atom_term("ok"), "application:set_env");
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn ok_reply_error_tuple_is_unexpected_reply() {
        // set_env/unset_env's spec has no {error, _} arm: a value reply that
        // is not bare `ok` (post is_badrpc) is unexpected, not a typed
        // mutation failure.
        let term = Term::Tuple(vec![atom_term("error"), atom_term("badarg")]);
        let result = parse_ok_reply(term, "application:set_env");
        assert!(
            matches!(result, Err(AppRuntimeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn ok_reply_badrpc_returns_bad_rpc() {
        let reason = exit_tuple(atom_term("badarg"));
        let term = badrpc(reason.clone());
        let Err(AppRuntimeError::BadRpc { reason: got, .. }) =
            parse_ok_reply(term, "application:set_env")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    // ---- parse_ensure_all_started_reply ----

    #[test]
    fn ensure_all_started_ok_decodes_started_list() {
        let list = Term::List {
            elements: vec![atom_term("crypto"), atom_term("asn1")],
            tail: Box::new(Term::Nil),
        };
        let term = Term::Tuple(vec![atom_term("ok"), list]);
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started")
            .expect("expected Ok");
        assert_eq!(result, vec![Atom::known("crypto"), Atom::known("asn1")]);
    }

    #[test]
    fn ensure_all_started_ok_empty_list_decodes_empty_vec() {
        let term = Term::Tuple(vec![atom_term("ok"), Term::Nil]);
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started")
            .expect("expected Ok");
        assert!(result.is_empty());
    }

    #[test]
    fn ensure_all_started_error_decodes_app_and_reason() {
        let inner = Term::Tuple(vec![atom_term("crypto"), atom_term("bad_application")]);
        let term = Term::Tuple(vec![atom_term("error"), inner]);
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started");
        match result {
            Err(AppRuntimeError::EnsureAllStartedFailed { call, app, reason }) => {
                assert_eq!(call, "application:ensure_all_started");
                assert_eq!(app, Atom::known("crypto"));
                assert_eq!(*reason, atom_term("bad_application"));
            }
            other => panic!("expected EnsureAllStartedFailed, got {other:?}"),
        }
    }

    #[test]
    fn ensure_all_started_moves_error_reason() {
        let (reason, allocation) = binary_term(6);
        let inner = Term::Tuple(vec![atom_term("crypto"), reason]);
        let term = Term::Tuple(vec![atom_term("error"), inner]);
        let Err(AppRuntimeError::EnsureAllStartedFailed { reason, .. }) =
            parse_ensure_all_started_reply(term, "application:ensure_all_started")
        else {
            panic!("expected EnsureAllStartedFailed");
        };
        assert_binary_allocation(&reason, allocation);
    }

    #[test]
    fn ensure_all_started_badrpc_returns_bad_rpc() {
        let term = badrpc(atom_term("nodedown"));
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started");
        assert!(
            matches!(result, Err(AppRuntimeError::BadRpc { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn ensure_all_started_malformed_started_list_is_decode_key() {
        let list = Term::List {
            elements: vec![Term::Integer(1)],
            tail: Box::new(Term::Nil),
        };
        let term = Term::Tuple(vec![atom_term("ok"), list]);
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started");
        assert!(
            matches!(
                result,
                Err(AppRuntimeError::DecodeKey {
                    key: ErrorKey::EnsureAllStarted,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn ensure_all_started_malformed_error_shape_is_unexpected_reply() {
        let term = Term::Tuple(vec![atom_term("error"), atom_term("not_a_tuple")]);
        let result = parse_ensure_all_started_reply(term, "application:ensure_all_started");
        assert!(
            matches!(result, Err(AppRuntimeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- decode_integer_or_infinity: uniform signed conversion ----

    fn bigint_term(sign: erly_etf::Sign, value: u64) -> Term {
        let digits = value.to_le_bytes().to_vec();
        Term::BigInt(erly_etf::BigInt { sign, digits })
    }

    fn max_t_get_key(value: Term) -> ApplicationKeyValue {
        let reply = Term::Tuple(vec![atom_term("ok"), value]);
        parse_get_key_reply(reply, ApplicationKey::MaxT, "application:get_key")
            .expect("expected Ok reply envelope")
            .expect("expected a present key")
    }

    /// The same negative value decodes identically regardless of which
    /// integer variant carried it. OTP stores `maxT` verbatim, so the
    /// decoder returns what the controller returns; sign handling must not
    /// depend on the wire encoding.
    #[test]
    fn decode_integer_or_infinity_sign_policy_is_variant_independent() {
        let expected = ApplicationKeyValue::IntegerOrInfinity(IntegerOrInfinity::Integer(-5));

        let as_integer = max_t_get_key(Term::Integer(-5));
        assert_eq!(as_integer, expected);

        let as_bigint = max_t_get_key(bigint_term(erly_etf::Sign::Negative, 5));
        assert_eq!(as_bigint, expected);
    }

    /// A finite value wider than the `i64` storage bound fails with the
    /// typed DecodeKey error for the key rather than truncating.
    #[test]
    fn decode_integer_or_infinity_rejects_values_beyond_i64() {
        let term = bigint_term(erly_etf::Sign::Positive, (i64::MAX as u64) + 1);
        let result = parse_get_key_reply(
            Term::Tuple(vec![atom_term("ok"), term]),
            ApplicationKey::MaxT,
            "application:get_key",
        );
        assert!(
            matches!(
                result,
                Err(AppRuntimeError::DecodeKey {
                    key: ErrorKey::GetKey(ApplicationKey::MaxT),
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- decode_mod_callback: semantic empty-list recognition ----

    /// The public parsers accept directly-constructed `Term` values, where
    /// an empty proper list is a distinct constructible shape from the
    /// decoded `Nil`; both spell the library application's `{mod, []}`.
    #[test]
    fn get_key_mod_accepts_constructed_empty_proper_list() {
        let constructed_empty = Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), constructed_empty]);
        let decoded = parse_get_key_reply(reply, ApplicationKey::Mod, "application:get_key")
            .expect("expected Ok reply envelope")
            .expect("expected a present key");
        assert_eq!(decoded, ApplicationKeyValue::Mod(None));
    }

    // ---- parse_get_all_key_reply: repeated known key policy ----

    /// OTP's controller emits each named key once; when a peer repeats one,
    /// the last accepted value wins (documented on `AppKeys`).
    #[test]
    fn get_all_key_repeated_known_key_takes_last_value() {
        let entries = Term::List {
            elements: vec![
                Term::Tuple(vec![atom_term("vsn"), Term::Binary(b"1.0.0".to_vec())]),
                Term::Tuple(vec![atom_term("vsn"), Term::Binary(b"2.0.0".to_vec())]),
            ],
            tail: Box::new(Term::Nil),
        };
        let reply = Term::Tuple(vec![atom_term("ok"), entries]);
        let keys = parse_get_all_key_reply(reply, "application:get_all_key")
            .expect("decode keys")
            .expect("present keys");
        assert_eq!(keys.vsn.as_deref(), Some("2.0.0"));
    }
}
