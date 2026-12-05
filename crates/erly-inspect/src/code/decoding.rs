//! Decoding of `code:all_loaded/0`, `code:which/1`, `code:module_status/1`
//! (single and list forms), `code:module_status/0`, `code:get_path/0`,
//! `code:get_mode/0`, `code:where_is_file/1`, `code:is_loaded/1`,
//! `code:purge/1`, `code:soft_purge/1`, the code-path family, and the
//! code-loading family RPC replies.
//!
//! Read-only / status entry points:
//! - [`parse_all_loaded_reply`]: decodes the `all_loaded/0` module list.
//! - [`parse_which_reply`]: decodes the `which/1` source location.
//!   Returns `Ok(None)` when OTP returned `non_existing`.
//! - [`parse_module_status_reply`]: decodes the `module_status/1` atom
//!   (single-module form).
//! - [`parse_module_status_list_reply`]: decodes the `module_status/1` list
//!   of `{module, status}` pairs (list-of-modules form).
//! - [`parse_module_status_all_reply`]: decodes the `module_status/0`
//!   list of `{module, status}` pairs (no-arg bulk form).
//! - [`parse_get_path_reply`]: decodes the `get_path/0` path list.
//! - [`parse_get_mode_reply`]: decodes the `get_mode/0` atom as a typed
//!   `CodeMode`.
//! - [`parse_where_is_file_reply`]: decodes a filename charlist or
//!   `non_existing`.
//! - [`parse_is_loaded_reply`]: decodes `false` or
//!   `{file, loaded_filename()}`.
//!
//! Mutating entry points:
//! - [`parse_purge_reply`]: decodes the `purge/1` boolean as a typed
//!   `PurgeResult`.
//! - [`parse_soft_purge_reply`]: decodes the `soft_purge/1` boolean as a
//!   typed `SoftPurgeResult`. **`false` -> `BlockedByProcess`, not an
//!   error.** Callers must handle this variant explicitly.
//! - [`parse_add_path_reply`], [`parse_add_patha_reply`],
//!   [`parse_add_pathz_reply`]: decode the shared `true | {error,
//!   bad_directory}` shape as `AddPathOutcome`.
//! - [`parse_del_path_reply`]: decodes `del_path/1` as `DelPathOutcome`.
//! - [`parse_bulk_path_reply`]: decodes the literal `ok` returned by
//!   `add_paths/1,2`, `add_pathsa/1,2`, `add_pathsz/1,2`, and
//!   `del_paths/1`.
//! - [`parse_set_path_reply`]: decodes `set_path/1` as `SetPathOutcome`.
//! - [`parse_replace_path_reply`]: decodes `replace_path/2,3` as
//!   `ReplacePathOutcome`.
//! - [`parse_load_file_reply`], [`parse_load_abs_reply`],
//!   [`parse_load_abs2_reply`], [`parse_load_binary_reply`],
//!   [`parse_ensure_loaded_reply`]: decode the shared `{module, Module} |
//!   {error, Reason}` shape as `LoadOutcome`.
//! - [`parse_ensure_modules_loaded_reply`]: decodes `ok | {error,
//!   [{Module, What}]}` as `EnsureModulesLoadedOutcome`.
//! - [`parse_delete_reply`]: decodes `delete/1` as `DeleteResult`.
//! - [`parse_clear_cache_reply`]: decodes `clear_cache/0` as `()`.
//!
//! Any unexpected shape returns a typed error carrying a
//! `TermDescription` of the bad term; no value is synthesised.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{Term, into_binary, into_list, into_tuple};

use crate::code::error::{CodeError, describe_term};
use crate::code::types::{
    AddPathOutcome, AtomicLoadErrorReason, AtomicLoadOutcome, CodeMode, DebugInfo, DelPathOutcome,
    DeleteResult, DocOutcome, EnsureModulesLoadedOutcome, LoadErrorReason, LoadOutcome,
    ModuleEntry, ModuleSource, ModuleStatus, ObjectCode, PurgeResult, ReplacePathOutcome,
    SetPathOutcome, SoftPurgeResult,
};

// ---------------------------------------------------------------------------
// code:all_loaded/0
// ---------------------------------------------------------------------------

/// Parse the reply from `code:all_loaded()`.
///
/// Reply is a list of `{Module, Loaded}` two-tuples. Returns `Ok(vec![])`
/// for an empty list.
///
/// Each tuple is decoded to a `ModuleEntry { module, source }`. The `source`
/// is one of `File(path)`, `Preloaded`, or `CoverCompiled`.
///
/// Returns `Err(CodeError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(CodeError::WrongElementType)` when a list element is not a
/// two-element tuple.
/// Returns `Err(CodeError::WrongValueType)` when the module or loaded fields
/// have unexpected types.
///
/// Reference: `lib/kernel/src/code.erl:794-797`.
pub fn parse_all_loaded_reply(mut term: Term) -> Result<Vec<ModuleEntry>, CodeError> {
    let call = "code:all_loaded";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let mut entries = Vec::with_capacity(elements.len());
    for mut elem in elements {
        let (module_term, loaded_term) = match &mut elem {
            Term::Tuple(fields) if fields.len() == 2 => {
                let loaded = fields.pop().expect("len == 2");
                let module = fields.pop().expect("len == 1");
                (module, loaded)
            }
            _ => {
                return Err(CodeError::WrongElementType {
                    call,
                    got: describe_term(&elem),
                });
            }
        };
        // Term's custom Drop makes deeply nested ETF destruction stack-safe,
        // so Rust does not permit moving a variant field out of it.
        let module = match &module_term {
            Term::Atom(atom) => atom.clone(),
            other => {
                return Err(CodeError::WrongValueType {
                    key: "module",
                    call,
                    got: describe_term(other),
                });
            }
        };
        let source = decode_loaded_filename(loaded_term, call)?;
        entries.push(ModuleEntry { module, source });
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// code:which/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:which(Module)`.
///
/// Returns:
/// - `Ok(None)` when OTP returned `non_existing` (the module is not loaded
///   and cannot be found on the code path).
/// - `Ok(Some(ModuleSource::File(path)))` for a file path.
/// - `Ok(Some(ModuleSource::Preloaded))` for the atom `preloaded`.
/// - `Ok(Some(ModuleSource::CoverCompiled))` for the atom `cover_compiled`.
/// - `Ok(Some(ModuleSource::Label(atom)))` for any other atom: a custom
///   origin recorded by `code:load_binary/3`.
/// - `Err(...)` on any other shape.
///
/// Reference: `lib/kernel/src/code.erl:1779-1789`.
pub fn parse_which_reply(mut term: Term) -> Result<Option<ModuleSource>, CodeError> {
    let call = "code:which";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "non_existing" => return Ok(None),
        Term::Atom(_) | Term::List { .. } | Term::Nil => {}
        other => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(other),
            });
        }
    }
    let source = decode_loaded_filename(term, call)?;
    Ok(Some(source))
}

// ---------------------------------------------------------------------------
// code:module_status/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:module_status(Module)`.
///
/// Maps OTP atoms to `ModuleStatus` variants:
/// - `not_loaded` -> `ModuleStatus::NotLoaded`
/// - `loaded`     -> `ModuleStatus::Loaded`
/// - `modified`   -> `ModuleStatus::Modified`
/// - `removed`    -> `ModuleStatus::Removed`
///
/// Returns `Err(CodeError::UnknownAtomValue)` for any other atom, and
/// `Err(CodeError::UnexpectedReply)` for non-atom terms.
///
/// Reference: `lib/kernel/src/code.erl:2049, 2083-2089`.
pub fn parse_module_status_reply(mut term: Term) -> Result<ModuleStatus, CodeError> {
    let call = "code:module_status";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_module_status_atom(term, call)
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:purge(Module)`.
///
/// OTP returns `true` if any process needed to be killed during the purge,
/// `false` otherwise. Both are success: the decoder returns
/// `PurgeResult { did_kill: bool }`. The caller can inspect `did_kill` to
/// know whether processes holding a direct reference to the old code were
/// terminated.
///
/// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
/// `lib/kernel/src/code_server.erl:1202-1204` (discards `WasOld`, surfaces
/// only `DidKill`).
pub fn parse_purge_reply(mut term: Term) -> Result<PurgeResult, CodeError> {
    let call = "code:purge";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(PurgeResult { did_kill: true }),
        Term::Atom(a) if a.as_str() == "false" => Ok(PurgeResult { did_kill: false }),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:soft_purge/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:soft_purge(Module)`.
///
/// OTP returns `true` when the purge succeeded, `false` when at least one
/// process is still using the old version. The decoder maps these to typed
/// variants:
///
/// - `true`  -> `SoftPurgeResult::Purged`
/// - `false` -> `SoftPurgeResult::BlockedByProcess`
///
/// **`BlockedByProcess` is NOT an error.** It is a semantically distinct
/// success state meaning "the module has living processes using the old
/// version; the purge did not proceed." Callers must handle this explicitly.
/// Coercing it to `Ok(false)` or surfacing it as an error would hide
/// information the caller needs to make correct decisions.
///
/// Reference: `lib/kernel/src/code.erl:738-740`;
/// `lib/kernel/doc/references/code.md`.
pub fn parse_soft_purge_reply(mut term: Term) -> Result<SoftPurgeResult, CodeError> {
    let call = "code:soft_purge";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(SoftPurgeResult::Purged),
        Term::Atom(a) if a.as_str() == "false" => Ok(SoftPurgeResult::BlockedByProcess),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

/// Parse `code:get_object_code/1`.
///
/// OTP's `error` miss becomes `None`; a hit preserves the module, BEAM
/// bytes, and filename.
pub fn parse_get_object_code_reply(mut term: Term) -> Result<Option<ObjectCode>, CodeError> {
    let call = "code:get_object_code";
    reject_badrpc(&mut term, call)?;
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "error") {
        return Ok(None);
    }
    let mut fields = into_tuple(term, 3).map_err(|got| CodeError::UnexpectedReply { call, got })?;
    let filename = fields.pop().expect("arity 3");
    let binary = fields.pop().expect("arity 3");
    let module = fields.pop().expect("arity 3");
    let module = expect_atom(module, call, "module")?;
    // The binary is a whole compiled BEAM module, so this must move the
    // buffer rather than copy it.
    let binary = into_binary(binary).map_err(|got| CodeError::WrongValueType {
        key: "binary",
        call,
        got,
    })?;
    let filename = decode_charlist_path(filename, call, "filename")?;
    Ok(Some(ObjectCode {
        module,
        binary,
        filename,
    }))
}

/// Parse `code:atomic_load/1`.
pub fn parse_atomic_load_reply(mut term: Term) -> Result<AtomicLoadOutcome, CodeError> {
    let call = "code:atomic_load";
    reject_badrpc(&mut term, call)?;
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "ok") {
        return Ok(AtomicLoadOutcome::Loaded);
    }
    let failures = match &mut term {
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error") =>
        {
            fields.pop().expect("len == 2")
        }
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let failures = take_proper_list(failures, call)?;
    let mut decoded = Vec::with_capacity(failures.len());
    for mut failure in failures {
        let fields = match &mut failure {
            Term::Tuple(fields) if fields.len() == 2 => fields,
            _ => {
                return Err(CodeError::WrongElementType {
                    call,
                    got: describe_term(&failure),
                });
            }
        };
        let reason = fields.pop().expect("len == 2");
        let module = fields.pop().expect("len == 1");
        decoded.push((
            expect_atom(module, call, "module")?,
            decode_atomic_load_reason(reason, call)?,
        ));
    }
    Ok(AtomicLoadOutcome::Failed(decoded))
}

/// Parse `code:get_doc/1,2`.
pub fn parse_get_doc_reply(mut term: Term, call: &'static str) -> Result<DocOutcome, CodeError> {
    reject_badrpc(&mut term, call)?;
    let fields = match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => fields,
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let value = fields.pop().expect("len == 2");
    let tag = fields.pop().expect("len == 1");
    match &tag {
        Term::Atom(atom) if atom.as_str() == "ok" => Ok(DocOutcome::Found(value)),
        Term::Atom(atom) if atom.as_str() == "error" => {
            Ok(DocOutcome::Failed(expect_atom(value, call, "reason")?))
        }
        other => Err(CodeError::WrongValueType {
            key: "tag",
            call,
            got: describe_term(other),
        }),
    }
}

/// Parse the literal `ok` reply from `code:clash/0`.
pub fn parse_clash_reply(term: Term) -> Result<(), CodeError> {
    parse_ok_reply(term, "code:clash")
}

/// Parse `code:modified_modules/0`.
pub fn parse_modified_modules_reply(mut term: Term) -> Result<Vec<erly_symbols::Atom>, CodeError> {
    let call = "code:modified_modules";
    reject_badrpc(&mut term, call)?;
    take_proper_list(term, call)?
        .into_iter()
        .map(|term| expect_atom(term, call, "module"))
        .collect()
}

/// Parse `code:get_debug_info/1`.
pub fn parse_get_debug_info_reply(mut term: Term) -> Result<DebugInfo, CodeError> {
    let call = "code:get_debug_info";
    reject_badrpc(&mut term, call)?;
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "none") {
        return Ok(DebugInfo::None);
    }
    Ok(DebugInfo::Lines(take_proper_list(term, call)?))
}

/// Parse `code:module_md5/1`.
///
/// The digest is computed from the object code (OTP delegates to
/// `erts_internal:beamfile_module_md5/1`), so it is always an MD5-sized
/// 16-byte value; any other width is a typed error, and OTP's
/// `undefined` reply maps to `Ok(None)`. Named chunk extraction
/// (`code:get_chunk/2`) is variable-size and keeps
/// [`parse_get_chunk_reply`].
pub fn parse_module_md5_reply(term: Term) -> Result<Option<Vec<u8>>, CodeError> {
    let call = "code:module_md5";
    parse_optional_binary(term, call)?.map_or(Ok(None), |bytes| {
        if bytes.len() == 16 {
            Ok(Some(bytes))
        } else {
            Err(CodeError::WrongValueType {
                key: "md5",
                call,
                got: erly_etf::TermDescription::Binary { bytes: bytes.len() },
            })
        }
    })
}

/// Parse `code:get_chunk/2`.
pub fn parse_get_chunk_reply(term: Term) -> Result<Option<Vec<u8>>, CodeError> {
    parse_optional_binary(term, "code:get_chunk")
}

// ---------------------------------------------------------------------------
// code:module_status/0
// ---------------------------------------------------------------------------

/// Parse the reply from `code:module_status(Modules)` (list-of-modules form).
///
/// `Modules` is a list of module atoms passed as the argument. OTP returns
/// `[{Module, ModuleStatus}]` -- one entry per module, in the same order as
/// the input list. The `ModuleStatus` atoms are the same set used by the
/// single-module form: `not_loaded`, `loaded`, `modified`, `removed`.
///
/// The list-of-modules form shares its reply shape with the no-arg bulk form
/// (`parse_module_status_all_reply`), so the caller passes a distinct `call`
/// label -- for example `"code:module_status/1[list]"` versus the no-arg
/// form's `"code:module_status/0"`. The label flows into every error variant
/// so callers can distinguish which entry point produced the failure.
///
/// Returns `Ok(vec![])` for an empty list.
/// Returns `Err(CodeError::BadRpc)` when OTP wraps the reply in a
/// `{badrpc, Reason}` envelope (e.g. node down, remote exception).
/// Returns `Err(CodeError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(CodeError::WrongElementType)` when an element is not a
/// two-tuple.
/// Returns `Err(CodeError::WrongValueType)` when the module field is not an
/// atom.
/// Returns `Err(CodeError::UnknownAtomValue)` when the status atom is not
/// one of the four known values.
///
/// Reference: `lib/kernel/src/code.erl:2085-2087`.
pub fn parse_module_status_list_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<(erly_symbols::Atom, ModuleStatus)>, CodeError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_module_status_pair_list(term, call)
}

/// Parse the reply from `code:module_status()` (no-arg form).
///
/// OTP returns `[{Module, ModuleStatus}]` -- a list of two-element tuples
/// where each `ModuleStatus` atom is one of `not_loaded`, `loaded`,
/// `modified`, or `removed`. The no-arg form returns the status for every
/// currently loaded module in one call.
///
/// Returns `Ok(vec![])` for an empty list.
/// Returns `Err(CodeError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(CodeError::WrongElementType)` when an element is not a
/// two-tuple.
/// Returns `Err(CodeError::WrongValueType)` when the module field is not an
/// atom.
/// Returns `Err(CodeError::UnknownAtomValue)` when the status atom is not
/// one of the four known values.
///
/// Reference: `lib/kernel/src/code.erl:2054-2057`.
pub fn parse_module_status_all_reply(
    mut term: Term,
) -> Result<Vec<(erly_symbols::Atom, ModuleStatus)>, CodeError> {
    let call = "code:module_status/0";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_module_status_pair_list(term, call)
}

// ---------------------------------------------------------------------------
// code:get_path/0
// ---------------------------------------------------------------------------

/// Parse the reply from `code:get_path()`.
///
/// OTP returns `[file:filename()]` -- a list of directory path strings.
/// Each entry is a charlist (list of codepoint integers) over dist.
///
/// Returns `Ok(vec![])` for an empty list.
/// Returns `Err(CodeError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(CodeError::WrongElementType)` when a list element is not a
/// charlist (list of integers or `Nil`).
/// Returns `Err(CodeError::WrongValueType)` when a charlist element is not
/// a valid codepoint integer.
///
/// Reference: `lib/kernel/src/code.erl:1063-1065`.
pub fn parse_get_path_reply(mut term: Term) -> Result<Vec<String>, CodeError> {
    let call = "code:get_path";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let mut paths = Vec::with_capacity(elements.len());
    for elem in elements {
        match elem {
            Term::Nil | Term::List { .. } => {
                let path = decode_charlist_path(elem, call, "path_entry")?;
                paths.push(path);
            }
            other => {
                return Err(CodeError::WrongElementType {
                    call,
                    got: describe_term(&other),
                });
            }
        }
    }
    Ok(paths)
}

// ---------------------------------------------------------------------------
// code:get_mode/0
// ---------------------------------------------------------------------------

/// Parse the reply from `code:get_mode()`.
///
/// Maps OTP atoms to `CodeMode` variants:
/// - `interactive` -> `CodeMode::Interactive`
/// - `embedded`    -> `CodeMode::Embedded`
///
/// Returns `Err(CodeError::UnknownCodeMode)` for any other atom, and
/// `Err(CodeError::UnexpectedReply)` for non-atom terms.
///
/// Reference: `lib/kernel/src/code.erl:1278-1279`.
pub fn parse_get_mode_reply(mut term: Term) -> Result<CodeMode, CodeError> {
    let call = "code:get_mode";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) => match a.as_str() {
            "interactive" => Ok(CodeMode::Interactive),
            "embedded" => Ok(CodeMode::Embedded),
            _ => Err(CodeError::UnknownCodeMode {
                value: a.clone(),
                call,
            }),
        },
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

/// Parse `code:where_is_file/1` as an optional absolute path.
pub fn parse_where_is_file_reply(mut term: Term) -> Result<Option<String>, CodeError> {
    let call = "code:where_is_file/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "non_existing") {
        return Ok(None);
    }
    decode_charlist_path(term, call, "filename").map(Some)
}

/// Parse `code:is_loaded/1` as an optional loaded-module source.
pub fn parse_is_loaded_reply(mut term: Term) -> Result<Option<ModuleSource>, CodeError> {
    let call = "code:is_loaded/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "false") {
        return Ok(None);
    }
    match &mut term {
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "file") =>
        {
            let loaded = fields.pop().expect("two-element tuple");
            decode_loaded_filename(loaded, call).map(Some)
        }
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

/// Parse the literal `ok` reply shared by bulk path mutations.
pub fn parse_bulk_path_reply(term: Term, call: &'static str) -> Result<(), CodeError> {
    parse_ok_reply(term, call)
}

/// Parse the literal `ok` reply from `code:clear_cache/0`.
pub fn parse_clear_cache_reply(term: Term) -> Result<(), CodeError> {
    parse_ok_reply(term, "code:clear_cache/0")
}

fn parse_ok_reply(mut term: Term, call: &'static str) -> Result<(), CodeError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref atom) if atom.as_str() == "ok" => Ok(()),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&other),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:add_path/1, code:add_patha/1, code:add_pathz/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:add_path(Dir)`.
///
/// Reference: `lib/kernel/src/code.erl:1071`.
pub fn parse_add_path_reply(mut term: Term) -> Result<AddPathOutcome, CodeError> {
    let call = "code:add_path";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_add_path_outcome(term, call)
}

/// Parse the reply from `code:add_patha(Dir)`.
///
/// Reference: `lib/kernel/src/code.erl:1106`.
pub fn parse_add_patha_reply(mut term: Term) -> Result<AddPathOutcome, CodeError> {
    let call = "code:add_patha";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_add_path_outcome(term, call)
}

/// Parse the reply from `code:add_pathz(Dir)`.
///
/// Reference: `lib/kernel/src/code.erl:1082`.
pub fn parse_add_pathz_reply(mut term: Term) -> Result<AddPathOutcome, CodeError> {
    let call = "code:add_pathz";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_add_path_outcome(term, call)
}

// ---------------------------------------------------------------------------
// code:del_path/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:del_path(NameOrDir)`.
///
/// OTP returns `true` (deleted), `false` (not found), or
/// `{error, bad_name}` (invalid argument).
///
/// Reference: `lib/kernel/src/code.erl:1209`.
pub fn parse_del_path_reply(mut term: Term) -> Result<DelPathOutcome, CodeError> {
    let call = "code:del_path";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => return Ok(DelPathOutcome::Deleted),
        Term::Atom(a) if a.as_str() == "false" => return Ok(DelPathOutcome::NotFound),
        _ => {}
    }
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => match (&fields[0], &fields[1]) {
            (Term::Atom(tag), Term::Atom(reason)) if tag.as_str() == "error" => {
                match reason.as_str() {
                    "bad_name" => Ok(DelPathOutcome::BadName),
                    other => Err(CodeError::UnknownAtomValue {
                        what: "del_path_error",
                        value: other.to_owned(),
                        call,
                    }),
                }
            }
            _ => Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            }),
        },
        _ => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:set_path/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:set_path(PathList)`.
///
/// Reference: `lib/kernel/src/code.erl:1022`.
pub fn parse_set_path_reply(mut term: Term) -> Result<SetPathOutcome, CodeError> {
    let call = "code:set_path";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => return Ok(SetPathOutcome::Set),
        _ => {}
    }
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => match (&fields[0], &fields[1]) {
            (Term::Atom(tag), Term::Atom(reason)) if tag.as_str() == "error" => {
                match reason.as_str() {
                    "bad_directory" => Ok(SetPathOutcome::BadDirectory),
                    other => Err(CodeError::UnknownAtomValue {
                        what: "set_path_error",
                        value: other.to_owned(),
                        call,
                    }),
                }
            }
            _ => Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            }),
        },
        _ => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:replace_path/2,3
// ---------------------------------------------------------------------------

/// Parse the reply from `code:replace_path(Name, Dir)` or
/// `code:replace_path(Name, Dir, Cache)`. Both arities share this reply
/// shape.
///
/// Reference: `lib/kernel/src/code.erl:1228-1266`.
pub fn parse_replace_path_reply(mut term: Term) -> Result<ReplacePathOutcome, CodeError> {
    let call = "code:replace_path";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => return Ok(ReplacePathOutcome::Replaced),
        _ => {}
    }
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => {
            let is_error = matches!(&fields[0], Term::Atom(tag) if tag.as_str() == "error");
            if !is_error {
                return Err(CodeError::UnexpectedReply {
                    call,
                    got: describe_term(&term),
                });
            }
            match &fields[1] {
                Term::Atom(reason) => match reason.as_str() {
                    "bad_name" => Ok(ReplacePathOutcome::BadName),
                    "bad_directory" => Ok(ReplacePathOutcome::BadDirectory),
                    other => Err(CodeError::UnknownAtomValue {
                        what: "replace_path_error",
                        value: other.to_owned(),
                        call,
                    }),
                },
                reason @ Term::Tuple(inner) if inner.len() == 2 => {
                    // OTP code_server.erl emits {badarg, [Name, Dir]}: the
                    // two original replace_path arguments as a proper
                    // 2-element list, never Nil, a 1-element list, or a
                    // longer one.
                    let is_badarg_tag =
                        matches!(&inner[0], Term::Atom(tag) if tag.as_str() == "badarg");
                    let two_args = matches!(
                        &inner[1],
                        Term::List { elements, tail }
                            if elements.len() == 2 && matches!(tail.as_ref(), Term::Nil)
                    );
                    if is_badarg_tag && two_args {
                        Ok(ReplacePathOutcome::BadArg)
                    } else {
                        Err(CodeError::WrongValueType {
                            key: "reason",
                            call,
                            got: describe_term(reason),
                        })
                    }
                }
                other => Err(CodeError::WrongValueType {
                    key: "reason",
                    call,
                    got: describe_term(other),
                }),
            }
        }
        _ => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:load_file/1, code:load_abs/1,2, code:load_binary/3,
// code:ensure_loaded/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:load_file(Module)`.
///
/// Reference: `lib/kernel/src/code.erl:559`.
pub fn parse_load_file_reply(mut term: Term) -> Result<LoadOutcome, CodeError> {
    let call = "code:load_file";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_load_outcome(term, call)
}

/// Parse the reply from `code:load_abs(Filename)`.
///
/// Reference: `lib/kernel/src/code.erl:627-628`.
pub fn parse_load_abs_reply(mut term: Term) -> Result<LoadOutcome, CodeError> {
    let call = "code:load_abs/1";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_load_outcome(term, call)
}

/// Parse the reply from `code:load_abs(Filename, Module)`.
///
/// Reference: `lib/kernel/src/code.erl:633`.
pub fn parse_load_abs2_reply(mut term: Term) -> Result<LoadOutcome, CodeError> {
    let call = "code:load_abs/2";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_load_outcome(term, call)
}

/// Parse the reply from `code:load_binary(Module, Filename, Binary)`.
///
/// Reference: `lib/kernel/src/code.erl:667-668`.
pub fn parse_load_binary_reply(mut term: Term) -> Result<LoadOutcome, CodeError> {
    let call = "code:load_binary";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_load_outcome(term, call)
}

/// Parse the reply from `code:ensure_loaded(Module)`.
///
/// Reference: `lib/kernel/src/code.erl:581`.
pub fn parse_ensure_loaded_reply(mut term: Term) -> Result<LoadOutcome, CodeError> {
    let call = "code:ensure_loaded";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    decode_load_outcome(term, call)
}

// ---------------------------------------------------------------------------
// code:ensure_modules_loaded/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:ensure_modules_loaded(Modules)`.
///
/// OTP returns `ok` when every module loaded, or `{error, [{Module,
/// What}]}` listing the modules that failed (successfully loaded modules
/// are not listed).
///
/// Reference: `lib/kernel/src/code.erl:1314-1317`.
pub fn parse_ensure_modules_loaded_reply(
    mut term: Term,
) -> Result<EnsureModulesLoadedOutcome, CodeError> {
    let call = "code:ensure_modules_loaded";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(EnsureModulesLoadedOutcome::AllLoaded),
        _ => {}
    }
    match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => {
            let is_error = matches!(&fields[0], Term::Atom(tag) if tag.as_str() == "error");
            if !is_error {
                return Err(CodeError::UnexpectedReply {
                    call,
                    got: describe_term(&term),
                });
            }
            let elements = match &mut fields[1] {
                Term::Nil => Vec::new(),
                Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
                    std::mem::take(elements)
                }
                other => {
                    return Err(CodeError::WrongValueType {
                        key: "errors",
                        call,
                        got: describe_term(other),
                    });
                }
            };
            let mut failures = Vec::with_capacity(elements.len());
            for mut elem in elements {
                let (module_term, what_term) = match &mut elem {
                    Term::Tuple(pair) if pair.len() == 2 => {
                        let what = pair.pop().expect("len == 2");
                        let module = pair.pop().expect("len == 1");
                        (module, what)
                    }
                    _ => {
                        return Err(CodeError::WrongElementType {
                            call,
                            got: describe_term(&elem),
                        });
                    }
                };
                let module = match &module_term {
                    Term::Atom(a) => a.clone(),
                    other => {
                        return Err(CodeError::WrongValueType {
                            key: "module",
                            call,
                            got: describe_term(other),
                        });
                    }
                };
                let reason = decode_load_error_reason(what_term, call)?;
                failures.push((module, reason));
            }
            Ok(EnsureModulesLoadedOutcome::Failed(failures))
        }
        _ => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:delete/1
// ---------------------------------------------------------------------------

/// Parse the reply from `code:delete(Module)`.
///
/// Reference: `lib/kernel/src/code.erl:702`.
pub fn parse_delete_reply(mut term: Term) -> Result<DeleteResult, CodeError> {
    let call = "code:delete";
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(DeleteResult { deleted: true }),
        Term::Atom(a) if a.as_str() == "false" => Ok(DeleteResult { deleted: false }),
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Decode the shared `true | {error, bad_directory}` shape used by
/// `add_path/1`, `add_patha/1`, and `add_pathz/1`.
fn decode_add_path_outcome(term: Term, call: &'static str) -> Result<AddPathOutcome, CodeError> {
    match &term {
        Term::Atom(a) if a.as_str() == "true" => return Ok(AddPathOutcome::Added),
        _ => {}
    }
    match &term {
        Term::Tuple(fields) if fields.len() == 2 => match (&fields[0], &fields[1]) {
            (Term::Atom(tag), Term::Atom(reason)) if tag.as_str() == "error" => {
                match reason.as_str() {
                    "bad_directory" => Ok(AddPathOutcome::BadDirectory),
                    other => Err(CodeError::UnknownAtomValue {
                        what: "add_path_error",
                        value: other.to_owned(),
                        call,
                    }),
                }
            }
            _ => Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            }),
        },
        _ => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(&term),
        }),
    }
}

/// Decode the shared `{module, Module} | {error, Reason}` shape used by
/// `load_file/1`, `load_abs/1,2`, `load_binary/3`, and `ensure_loaded/1`.
fn decode_load_outcome(mut term: Term, call: &'static str) -> Result<LoadOutcome, CodeError> {
    let (tag, value) = match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => {
            let value = fields.pop().expect("len == 2");
            let tag = fields.pop().expect("len == 1");
            (tag, value)
        }
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };

    match &tag {
        Term::Atom(t) if t.as_str() == "module" => match &value {
            Term::Atom(m) => Ok(LoadOutcome::Loaded(m.clone())),
            other => Err(CodeError::WrongValueType {
                key: "module",
                call,
                got: describe_term(other),
            }),
        },
        Term::Atom(t) if t.as_str() == "error" => {
            let reason = decode_load_error_reason(value, call)?;
            Ok(LoadOutcome::Failed(reason))
        }
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode a `load_error_rsn()` / `What` atom into a typed
/// [`LoadErrorReason`]. Shared by [`decode_load_outcome`] and
/// [`parse_ensure_modules_loaded_reply`].
fn decode_load_error_reason(term: Term, call: &'static str) -> Result<LoadErrorReason, CodeError> {
    match &term {
        Term::Atom(a) => match a.as_str() {
            "badfile" => Ok(LoadErrorReason::BadFile),
            "nofile" => Ok(LoadErrorReason::NoFile),
            "not_purged" => Ok(LoadErrorReason::NotPurged),
            "on_load_failure" => Ok(LoadErrorReason::OnLoadFailure),
            "sticky_directory" => Ok(LoadErrorReason::StickyDirectory),
            "embedded" => Ok(LoadErrorReason::Embedded),
            "badarg" => Ok(LoadErrorReason::BadArg),
            other => Err(CodeError::UnknownAtomValue {
                what: "load_error_reason",
                value: other.to_owned(),
                call,
            }),
        },
        other => Err(CodeError::WrongValueType {
            key: "reason",
            call,
            got: describe_term(other),
        }),
    }
}

fn decode_atomic_load_reason(
    term: Term,
    call: &'static str,
) -> Result<AtomicLoadErrorReason, CodeError> {
    match &term {
        Term::Atom(atom) => match atom.as_str() {
            "badfile" => Ok(AtomicLoadErrorReason::BadFile),
            "nofile" => Ok(AtomicLoadErrorReason::NoFile),
            "on_load_not_allowed" => Ok(AtomicLoadErrorReason::OnLoadNotAllowed),
            "duplicated" => Ok(AtomicLoadErrorReason::Duplicated),
            "not_purged" => Ok(AtomicLoadErrorReason::NotPurged),
            "sticky_directory" => Ok(AtomicLoadErrorReason::StickyDirectory),
            "pending_on_load" => Ok(AtomicLoadErrorReason::PendingOnLoad),
            other => Err(CodeError::UnknownAtomValue {
                what: "atomic_load_error_reason",
                value: other.to_owned(),
                call,
            }),
        },
        other => Err(CodeError::WrongValueType {
            key: "reason",
            call,
            got: describe_term(other),
        }),
    }
}

fn reject_badrpc(term: &mut Term, call: &'static str) -> Result<(), CodeError> {
    if let Some(reason) = take_badrpc_reason(term) {
        Err(CodeError::BadRpc {
            call,
            reason: Box::new(reason),
        })
    } else {
        Ok(())
    }
}

fn expect_atom(
    term: Term,
    call: &'static str,
    key: &'static str,
) -> Result<erly_symbols::Atom, CodeError> {
    match &term {
        Term::Atom(atom) => Ok(atom.clone()),
        other => Err(CodeError::WrongValueType {
            key,
            call,
            got: describe_term(other),
        }),
    }
}

fn take_proper_list(term: Term, call: &'static str) -> Result<Vec<Term>, CodeError> {
    into_list(term).map_err(|got| CodeError::UnexpectedReply { call, got })
}

fn parse_optional_binary(mut term: Term, call: &'static str) -> Result<Option<Vec<u8>>, CodeError> {
    reject_badrpc(&mut term, call)?;
    if matches!(&term, Term::Atom(atom) if atom.as_str() == "undefined") {
        return Ok(None);
    }
    // `code:get_chunk/2` returns a whole BEAM chunk here -- Dbgi and Code
    // chunks run to hundreds of kilobytes -- so this must move the buffer
    // rather than copy it.
    into_binary(term)
        .map(Some)
        .map_err(|got| CodeError::UnexpectedReply { call, got })
}

/// Decode a `[{module(), module_status()}]` list to a typed pair vec.
///
/// Shared by [`parse_module_status_list_reply`] and
/// [`parse_module_status_all_reply`]; both return the same OTP shape with
/// different `call` labels. The badrpc extraction guard lives in each
/// public entry point, not here.
fn decode_module_status_pair_list(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<(erly_symbols::Atom, ModuleStatus)>, CodeError> {
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(CodeError::UnexpectedReply {
                call,
                got: describe_term(&term),
            });
        }
    };
    let mut pairs = Vec::with_capacity(elements.len());
    for mut elem in elements {
        let (module_term, status_term) = match &mut elem {
            Term::Tuple(fields) if fields.len() == 2 => {
                let status = fields.pop().expect("len == 2");
                let module = fields.pop().expect("len == 1");
                (module, status)
            }
            _ => {
                return Err(CodeError::WrongElementType {
                    call,
                    got: describe_term(&elem),
                });
            }
        };
        // Term's custom Drop makes deeply nested ETF destruction stack-safe,
        // so Rust does not permit moving a variant field out of it.
        let module = match &module_term {
            Term::Atom(atom) => atom.clone(),
            other => {
                return Err(CodeError::WrongValueType {
                    key: "module",
                    call,
                    got: describe_term(other),
                });
            }
        };
        let status = decode_module_status_atom(status_term, call)?;
        pairs.push((module, status));
    }
    Ok(pairs)
}

/// Decode a `module_status()` atom to a typed `ModuleStatus`.
///
/// Shared by `parse_module_status_reply` (single-module form) and
/// `parse_module_status_all_reply` (all-modules form).
fn decode_module_status_atom(term: Term, call: &'static str) -> Result<ModuleStatus, CodeError> {
    match &term {
        Term::Atom(a) => match a.as_str() {
            "not_loaded" => Ok(ModuleStatus::NotLoaded),
            "loaded" => Ok(ModuleStatus::Loaded),
            "modified" => Ok(ModuleStatus::Modified),
            "removed" => Ok(ModuleStatus::Removed),
            other => Err(CodeError::UnknownAtomValue {
                what: "module_status",
                value: other.to_owned(),
                call,
            }),
        },
        other => Err(CodeError::UnexpectedReply {
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode a `loaded_filename()` term: path string, `preloaded`,
/// `cover_compiled`, or any other atom label.
///
/// The documented `loaded_filename()` type is a `file:filename()` charlist
/// (a proper list of Unicode codepoint integers on this wire path) plus the
/// two sentinel atoms `preloaded` and `cover_compiled`. OTP's `load_binary/3`
/// guard is wider than that type: any atom passes as the `Filename` argument
/// (the `XXX Filename is also an atom()` note in `code.erl`), and the code
/// server stores and reports such a label verbatim. Verified on pinned OTP
/// 29.1.2: `code:load_binary(Module, custom_origin, Beam)` succeeds,
/// `which/1` replies with the atom `custom_origin`, and `all_loaded/0`
/// lists `{Module, custom_origin}`. The decoder therefore preserves such
/// a label as [`ModuleSource::Label`] instead of rejecting the reply or
/// reinterpreting it as path text.
fn decode_loaded_filename(term: Term, call: &'static str) -> Result<ModuleSource, CodeError> {
    match &term {
        Term::Atom(a) if a.as_str() == "preloaded" => Ok(ModuleSource::Preloaded),
        Term::Atom(a) if a.as_str() == "cover_compiled" => Ok(ModuleSource::CoverCompiled),
        Term::Atom(a) => Ok(ModuleSource::Label(a.clone())),
        Term::List { .. } | Term::Nil => {
            let path = decode_charlist_path(term, call, "loaded")?;
            Ok(ModuleSource::File(path))
        }
        other => Err(CodeError::WrongValueType {
            key: "loaded",
            call,
            got: describe_term(other),
        }),
    }
}

/// Decode an OTP charlist (list of codepoint integers) to a Rust `String`.
///
/// `key` labels the field for `WrongValueType` errors so the caller's context
/// is preserved: `parse_all_loaded_reply` and `parse_which_reply` pass
/// `"loaded"` (the path comes from the `{Module, Loaded}` pair); the path-list
/// caller `parse_get_path_reply` passes `"path_entry"` (each element is a
/// directory on the code path, not a "loaded" field).
fn decode_charlist_path(
    mut term: Term,
    call: &'static str,
    key: &'static str,
) -> Result<String, CodeError> {
    let elements = match &mut term {
        Term::Nil => return Ok(String::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        Term::List { elements, .. } => {
            // Improper charlist: the tail is not Nil.  Report as WrongValueType
            // using the element count so the error is as informative as possible.
            return Err(CodeError::WrongValueType {
                key,
                call,
                got: erly_etf::TermDescription::List {
                    length: elements.len(),
                },
            });
        }
        other => {
            return Err(CodeError::WrongValueType {
                key,
                call,
                got: describe_term(other),
            });
        }
    };
    let mut s = String::with_capacity(elements.len());
    for elem in &elements {
        let code: u32 = match elem {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            other => {
                return Err(CodeError::WrongValueType {
                    key,
                    call,
                    got: describe_term(other),
                });
            }
        };
        let ch = char::from_u32(code).ok_or(CodeError::WrongValueType {
            key,
            call,
            got: erly_etf::TermDescription::OtherShape,
        })?;
        s.push(ch);
    }
    Ok(s)
}

// ---------------------------------------------------------------------------
// Unit tests -- internal (not the public tests/ integration tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::TermDescription;
    use erly_symbols::Atom;

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn small_int(n: u8) -> Term {
        Term::SmallInteger(n)
    }

    /// Build a charlist `Term` from a Rust string.
    ///
    /// Accepts full Unicode: codepoints that fit in a `u8` are emitted as
    /// `SmallInteger`; wider codepoints are emitted as `Integer` (i32 per
    /// `erly-etf`'s `Term` enum).
    fn charlist(s: &str) -> Term {
        let elems: Vec<Term> = s
            .chars()
            .map(|c| {
                let n = c as u32;
                if n <= u8::MAX as u32 {
                    Term::SmallInteger(n as u8)
                } else {
                    Term::Integer(n as i32)
                }
            })
            .collect();
        if elems.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: elems,
                tail: Box::new(Term::Nil),
            }
        }
    }

    fn proper_list(elems: Vec<Term>) -> Term {
        if elems.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: elems,
                tail: Box::new(Term::Nil),
            }
        }
    }

    fn tuple2(a: Term, b: Term) -> Term {
        Term::Tuple(vec![a, b])
    }

    // ---- all_loaded ----

    #[test]
    fn all_loaded_empty_list_returns_empty_vec() {
        let result = parse_all_loaded_reply(Term::Nil);
        assert_eq!(result.unwrap(), vec![]);
    }

    #[test]
    fn all_loaded_file_entry_decodes() {
        let entry = tuple2(atom_term("kernel"), charlist("/usr/lib/erlang/kernel.beam"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].module.as_str(), "kernel");
        assert_eq!(
            result[0].source,
            ModuleSource::File("/usr/lib/erlang/kernel.beam".to_owned())
        );
    }

    #[test]
    fn all_loaded_preloaded_entry_decodes() {
        let entry = tuple2(atom_term("erlang"), atom_term("preloaded"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result[0].source, ModuleSource::Preloaded);
    }

    #[test]
    fn all_loaded_cover_compiled_entry_decodes() {
        let entry = tuple2(atom_term("mymod"), atom_term("cover_compiled"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term).unwrap();
        assert_eq!(result[0].source, ModuleSource::CoverCompiled);
    }

    #[test]
    fn all_loaded_non_list_is_unexpected_reply() {
        let result = parse_all_loaded_reply(atom_term("badrpc"));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn all_loaded_non_tuple_element_is_wrong_element_type() {
        let term = proper_list(vec![atom_term("not_a_tuple")]);
        let result = parse_all_loaded_reply(term);
        assert!(
            matches!(result, Err(CodeError::WrongElementType { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn all_loaded_non_atom_module_is_wrong_value_type() {
        let entry = tuple2(small_int(42), atom_term("preloaded"));
        let term = proper_list(vec![entry]);
        let result = parse_all_loaded_reply(term);
        assert!(
            matches!(result, Err(CodeError::WrongValueType { key: "module", .. })),
            "{result:?}"
        );
    }

    // ---- which ----

    #[test]
    fn which_non_existing_returns_none() {
        let result = parse_which_reply(atom_term("non_existing"));
        assert_eq!(result.unwrap(), None);
    }

    #[test]
    fn which_preloaded_returns_some_preloaded() {
        let result = parse_which_reply(atom_term("preloaded"));
        assert_eq!(result.unwrap(), Some(ModuleSource::Preloaded));
    }

    #[test]
    fn which_cover_compiled_returns_some_cover_compiled() {
        let result = parse_which_reply(atom_term("cover_compiled"));
        assert_eq!(result.unwrap(), Some(ModuleSource::CoverCompiled));
    }

    #[test]
    fn which_file_path_charlist_returns_some_file() {
        let path = "/usr/lib/erlang/kernel.beam";
        let result = parse_which_reply(charlist(path)).unwrap();
        assert_eq!(result, Some(ModuleSource::File(path.to_owned())));
    }

    #[test]
    fn which_custom_origin_atom_is_preserved() {
        // `load_binary/3` accepts any atom as its Filename argument and the
        // code server reports that label verbatim (pinned OTP 29.1.2).
        let result = parse_which_reply(atom_term("custom_origin")).unwrap();
        assert_eq!(
            result,
            Some(ModuleSource::Label(Atom::known("custom_origin")))
        );
    }

    #[test]
    fn which_integer_is_unexpected_reply() {
        let result = parse_which_reply(Term::SmallInteger(42));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- module_status ----

    #[test]
    fn module_status_not_loaded() {
        assert_eq!(
            parse_module_status_reply(atom_term("not_loaded")).unwrap(),
            ModuleStatus::NotLoaded
        );
    }

    #[test]
    fn module_status_loaded() {
        assert_eq!(
            parse_module_status_reply(atom_term("loaded")).unwrap(),
            ModuleStatus::Loaded
        );
    }

    #[test]
    fn module_status_modified() {
        assert_eq!(
            parse_module_status_reply(atom_term("modified")).unwrap(),
            ModuleStatus::Modified
        );
    }

    #[test]
    fn module_status_removed() {
        assert_eq!(
            parse_module_status_reply(atom_term("removed")).unwrap(),
            ModuleStatus::Removed
        );
    }

    #[test]
    fn module_status_unknown_atom_is_unknown_atom_value() {
        let result = parse_module_status_reply(atom_term("weird_status"));
        assert!(
            matches!(
                result,
                Err(CodeError::UnknownAtomValue {
                    what: "module_status",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_non_atom_is_unexpected_reply() {
        let result = parse_module_status_reply(Term::SmallInteger(0));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- purge ----

    #[test]
    fn purge_true_returns_did_kill_true() {
        let result = parse_purge_reply(atom_term("true")).unwrap();
        assert_eq!(result, PurgeResult { did_kill: true });
    }

    #[test]
    fn purge_false_returns_did_kill_false() {
        let result = parse_purge_reply(atom_term("false")).unwrap();
        assert_eq!(result, PurgeResult { did_kill: false });
    }

    #[test]
    fn purge_unexpected_term_is_error() {
        let result = parse_purge_reply(Term::SmallInteger(1));
        assert!(
            matches!(
                result,
                Err(CodeError::UnexpectedReply {
                    call: "code:purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- soft_purge ----

    #[test]
    fn soft_purge_true_returns_purged() {
        let result = parse_soft_purge_reply(atom_term("true")).unwrap();
        assert_eq!(result, SoftPurgeResult::Purged);
    }

    /// `false` from `soft_purge` must map to `BlockedByProcess`, not to
    /// an error and not to `Ok(false)`.
    #[test]
    fn soft_purge_false_returns_blocked_by_process_not_an_error() {
        let result = parse_soft_purge_reply(atom_term("false")).unwrap();
        assert_eq!(result, SoftPurgeResult::BlockedByProcess);
    }

    #[test]
    fn soft_purge_unexpected_term_is_error() {
        let result = parse_soft_purge_reply(Term::SmallInteger(0));
        assert!(
            matches!(
                result,
                Err(CodeError::UnexpectedReply {
                    call: "code:soft_purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- module_status_all ----

    #[test]
    fn module_status_all_empty_list_returns_empty_vec() {
        let result = parse_module_status_all_reply(Term::Nil);
        assert_eq!(result.unwrap(), vec![]);
    }

    #[test]
    fn module_status_all_mixed_statuses_decode() {
        let entries = proper_list(vec![
            tuple2(atom_term("kernel"), atom_term("loaded")),
            tuple2(atom_term("mymod"), atom_term("modified")),
            tuple2(atom_term("oldmod"), atom_term("removed")),
        ]);
        let result = parse_module_status_all_reply(entries).unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].0.as_str(), "kernel");
        assert_eq!(result[0].1, ModuleStatus::Loaded);
        assert_eq!(result[1].1, ModuleStatus::Modified);
        assert_eq!(result[2].1, ModuleStatus::Removed);
    }

    #[test]
    fn module_status_all_non_list_is_unexpected_reply() {
        let result = parse_module_status_all_reply(atom_term("badrpc"));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_all_non_tuple_element_is_wrong_element_type() {
        let result = parse_module_status_all_reply(proper_list(vec![atom_term("not_a_tuple")]));
        assert!(
            matches!(result, Err(CodeError::WrongElementType { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_all_unknown_status_atom_is_unknown_atom_value() {
        let result = parse_module_status_all_reply(proper_list(vec![tuple2(
            atom_term("kernel"),
            atom_term("future_status"),
        )]));
        assert!(
            matches!(
                result,
                Err(CodeError::UnknownAtomValue {
                    what: "module_status",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- get_path ----

    #[test]
    fn get_path_empty_list_returns_empty_vec() {
        let result = parse_get_path_reply(Term::Nil);
        assert_eq!(result.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn get_path_single_entry_decodes() {
        let path = "/usr/lib/erlang/lib/kernel-9.0/ebin";
        let result = parse_get_path_reply(proper_list(vec![charlist(path)])).unwrap();
        assert_eq!(result, vec![path.to_owned()]);
    }

    #[test]
    fn get_path_multiple_entries_decode_in_order() {
        let p1 = "/usr/lib/erlang/lib/kernel/ebin";
        let p2 = "/usr/lib/erlang/lib/stdlib/ebin";
        let result = parse_get_path_reply(proper_list(vec![charlist(p1), charlist(p2)])).unwrap();
        assert_eq!(result, vec![p1.to_owned(), p2.to_owned()]);
    }

    #[test]
    fn get_path_non_list_is_unexpected_reply() {
        let result = parse_get_path_reply(atom_term("badrpc"));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_path_non_charlist_element_is_wrong_element_type() {
        let result = parse_get_path_reply(proper_list(vec![small_int(42)]));
        assert!(
            matches!(result, Err(CodeError::WrongElementType { .. })),
            "{result:?}"
        );
    }

    /// A non-codepoint element inside a path's charlist surfaces
    /// `WrongValueType` keyed on `"path_entry"` -- distinct from the
    /// `"loaded"` key the `which` / `all_loaded` decoders use, so callers
    /// inspecting the error can tell which branch of the codec produced it.
    #[test]
    fn get_path_non_codepoint_in_charlist_reports_path_entry_key() {
        let improper = proper_list(vec![proper_list(vec![atom_term("not_a_codepoint")])]);
        let result = parse_get_path_reply(improper);
        assert!(
            matches!(
                result,
                Err(CodeError::WrongValueType {
                    key: "path_entry",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // ---- get_mode ----

    #[test]
    fn get_mode_interactive_decodes() {
        let result = parse_get_mode_reply(atom_term("interactive")).unwrap();
        assert_eq!(result, CodeMode::Interactive);
    }

    #[test]
    fn get_mode_embedded_decodes() {
        let result = parse_get_mode_reply(atom_term("embedded")).unwrap();
        assert_eq!(result, CodeMode::Embedded);
    }

    #[test]
    fn get_mode_unknown_atom_is_unknown_code_mode() {
        let result = parse_get_mode_reply(atom_term("future_mode"));
        assert!(
            matches!(
                result,
                Err(CodeError::UnknownCodeMode {
                    call: "code:get_mode",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn get_mode_non_atom_is_unexpected_reply() {
        let result = parse_get_mode_reply(Term::SmallInteger(0));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    // ---- TermDescription display in errors ----

    #[test]
    fn unexpected_reply_carries_term_description() {
        // bare atom "badrpc" is NOT a {badrpc, _} tuple -- still UnexpectedReply.
        let result = parse_all_loaded_reply(atom_term("badrpc"));
        let Err(CodeError::UnexpectedReply { got, .. }) = result else {
            panic!("expected UnexpectedReply");
        };
        assert!(matches!(got, TermDescription::Atom(_)));
    }

    // ---- badrpc detection across all 8 parsers ----

    fn badrpc(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("badrpc"), reason])
    }

    fn exit_tuple(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("EXIT"), reason])
    }

    #[test]
    fn all_loaded_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_all_loaded_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:all_loaded",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn all_loaded_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let result = parse_all_loaded_reply(badrpc(reason.clone()));
        let Err(CodeError::BadRpc { reason: got, .. }) = result else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn all_loaded_badrpc_moves_reason_from_owned_reply() {
        let payload = vec![1, 2, 3, 4];
        let payload_ptr = payload.as_ptr();
        let reason = Term::Tuple(vec![atom_term("EXIT"), Term::Binary(payload)]);

        let Err(CodeError::BadRpc { reason, .. }) = parse_all_loaded_reply(badrpc(reason)) else {
            panic!("expected BadRpc");
        };
        let Term::Tuple(fields) = reason.as_ref() else {
            panic!("expected EXIT tuple");
        };
        let Term::Binary(payload) = &fields[1] else {
            panic!("expected binary reason payload");
        };

        assert_eq!(payload.as_ptr(), payload_ptr);
    }

    #[test]
    fn which_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_which_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:which",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn which_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("undef"));
        let Err(CodeError::BadRpc { reason: got, .. }) = parse_which_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn module_status_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_module_status_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:module_status",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("badarg"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_module_status_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn module_status_list_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_module_status_list_reply(
            badrpc(atom_term("nodedown")),
            "code:module_status/1[list]",
        );
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:module_status/1[list]",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_list_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_module_status_list_reply(badrpc(reason.clone()), "code:module_status/1[list]")
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn module_status_all_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_module_status_all_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:module_status/0",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_all_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_module_status_all_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn get_path_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_get_path_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:get_path",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn get_path_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("undef"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_get_path_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn get_mode_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_get_mode_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:get_mode",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn get_mode_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("badarg"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_get_mode_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn purge_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_purge_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn purge_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("system_limit"));
        let Err(CodeError::BadRpc { reason: got, .. }) = parse_purge_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    #[test]
    fn soft_purge_badrpc_nodedown_returns_bad_rpc() {
        let result = parse_soft_purge_reply(badrpc(atom_term("nodedown")));
        assert!(
            matches!(
                result,
                Err(CodeError::BadRpc {
                    call: "code:soft_purge",
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[test]
    fn soft_purge_badrpc_exit_preserves_reason() {
        let reason = exit_tuple(atom_term("badarg"));
        let Err(CodeError::BadRpc { reason: got, .. }) =
            parse_soft_purge_reply(badrpc(reason.clone()))
        else {
            panic!("expected BadRpc");
        };
        assert_eq!(*got, reason);
    }

    /// Build an improper list: `elems` followed by a non-Nil tail.
    fn improper_list(elems: Vec<Term>) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(atom_term("tail")),
        }
    }

    /// An improper outer list tail is a typed error, not a silently
    /// truncated inventory: the decoder validates the reply's full extent
    /// before projecting entries.
    #[test]
    fn all_loaded_improper_tail_is_unexpected_reply() {
        let reply = improper_list(vec![tuple2(
            atom_term("my_mod"),
            charlist("/lib/my_mod.beam"),
        )]);
        let result = parse_all_loaded_reply(reply);
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn get_path_improper_tail_is_unexpected_reply() {
        let result = parse_get_path_reply(improper_list(vec![charlist("/usr/lib/erlang/lib")]));
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn module_status_all_improper_tail_is_unexpected_reply() {
        let reply = improper_list(vec![tuple2(atom_term("my_mod"), atom_term("loaded"))]);
        let result = parse_module_status_all_reply(reply);
        assert!(
            matches!(result, Err(CodeError::UnexpectedReply { .. })),
            "{result:?}"
        );
    }

    /// The nested failure list of `{error, [{Module, What}]}` is validated
    /// to its full extent before its pairs are projected.
    #[test]
    fn ensure_modules_loaded_improper_failure_tail_is_wrong_value_type() {
        let failure = improper_list(vec![tuple2(atom_term("nope"), atom_term("nofile"))]);
        let reply = tuple2(atom_term("error"), failure);
        let result = parse_ensure_modules_loaded_reply(reply);
        assert!(
            matches!(result, Err(CodeError::WrongValueType { key: "errors", .. })),
            "{result:?}"
        );
    }

    /// `code:module_md5/1` returns the BEAM checksum field, always 16
    /// bytes; any other width is a typed error. Named chunk extraction
    /// stays variable-size.
    #[test]
    fn module_md5_fixed_extent_enforced() {
        let digest: Vec<Term> = (0..16).map(small_int).collect();
        let full = Term::Binary(
            digest
                .iter()
                .map(|t| match t {
                    Term::SmallInteger(n) => *n,
                    _ => unreachable!("built from small_int"),
                })
                .collect(),
        );
        assert_eq!(parse_module_md5_reply(full).unwrap().unwrap().len(), 16);

        let short = Term::Binary(vec![1, 2, 3]);
        let result = parse_module_md5_reply(short);
        assert!(
            matches!(result, Err(CodeError::WrongValueType { key: "md5", .. })),
            "{result:?}"
        );
    }
}
