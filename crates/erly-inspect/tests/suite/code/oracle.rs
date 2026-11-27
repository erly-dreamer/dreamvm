use std::collections::BTreeSet;

use erly_etf::{Term, decode_with_prefix};
use erly_inspect::code::{
    AddPathOutcome, AtomicLoadErrorReason, AtomicLoadOutcome, CodeMode, DebugInfo, DelPathOutcome,
    DeleteResult, DocOutcome, EnsureModulesLoadedOutcome, LoadErrorReason, LoadOutcome,
    ModuleSource, ModuleStatus, PurgeResult, ReplacePathOutcome, SetPathOutcome, SoftPurgeResult,
    parse_add_path_reply, parse_all_loaded_reply, parse_atomic_load_reply, parse_bulk_path_reply,
    parse_clear_cache_reply, parse_del_path_reply, parse_delete_reply, parse_ensure_loaded_reply,
    parse_ensure_modules_loaded_reply, parse_get_chunk_reply, parse_get_debug_info_reply,
    parse_get_doc_reply, parse_get_mode_reply, parse_get_object_code_reply, parse_get_path_reply,
    parse_is_loaded_reply, parse_load_abs_reply, parse_load_binary_reply, parse_load_file_reply,
    parse_modified_modules_reply, parse_module_md5_reply, parse_module_status_reply,
    parse_purge_reply, parse_replace_path_reply, parse_set_path_reply, parse_soft_purge_reply,
    parse_where_is_file_reply, parse_which_reply,
};

const ORACLE_TOML: &str = include_str!("../../fixtures/code_oracle.toml");

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    bif: String,
    /// Provenance: the call arg. Not used by assertions.
    #[allow(dead_code)]
    call_arg: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

/// Expected number of scenarios in `code_oracle.toml`. The dispatch `match`
/// below handles each label one-to-one (and rejects unknown labels), the loop
/// rejects duplicate entries, and the final assertion requires exactly this
/// many unique labels -- so every scenario is exercised exactly once.
const EXPECTED_SCENARIO_COUNT: usize = 48;

#[test]
fn code_decoders_match_otp() {
    let entries = load_oracle();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for entry in &entries {
        assert!(
            seen.insert(entry.bif.as_str()),
            "duplicate oracle entry for bif {:?}",
            entry.bif
        );
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "all_loaded" => assert_all_loaded(entry, reply),
            "which_present" => assert_which_file(entry, reply),
            "which_absent" => assert_which_absent(entry, reply),
            "which_preloaded" => assert_which_preloaded(entry, reply),
            "where_is_file_present" => assert_where_is_file_present(entry, reply),
            "where_is_file_absent" => assert_where_is_file_absent(entry, reply),
            "is_loaded_file" => assert_is_loaded_file(entry, reply),
            "is_loaded_preloaded" => assert_is_loaded_preloaded(entry, reply),
            "is_loaded_absent" => assert_is_loaded_absent(entry, reply),
            "module_status_loaded" => assert_module_status_loaded(entry, reply),
            "module_status_not_loaded" => assert_module_status_not_loaded(entry, reply),
            "get_path" => assert_get_path(entry, reply),
            "get_mode" => assert_get_mode(entry, reply),
            "get_object_code_present" => {
                let object = parse_get_object_code_reply(reply).expect("object-code reply");
                let object = object.expect("loaded object code");
                assert_eq!(object.module.as_str(), "oracle_eph");
                assert!(!object.binary.is_empty());
                assert!(object.filename.ends_with("/oracle_eph.beam"));
            }
            "get_object_code_absent" => {
                assert_eq!(parse_get_object_code_reply(reply).unwrap(), None);
            }
            "atomic_load_empty" => {
                assert_eq!(
                    parse_atomic_load_reply(reply).unwrap(),
                    AtomicLoadOutcome::Loaded
                );
            }
            "atomic_load_nofile" => {
                let AtomicLoadOutcome::Failed(failures) = parse_atomic_load_reply(reply).unwrap()
                else {
                    panic!("expected atomic-load failure");
                };
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].0.as_str(), "oracle_absent_atomic");
                assert_eq!(failures[0].1, AtomicLoadErrorReason::NoFile);
            }
            "get_doc_empty_sources" => {
                assert!(matches!(
                    parse_get_doc_reply(reply, "code:get_doc/2").unwrap(),
                    DocOutcome::Failed(reason) if reason.as_str() == "missing"
                ));
            }
            "get_doc_absent" => {
                assert!(matches!(
                    parse_get_doc_reply(reply, "code:get_doc/1").unwrap(),
                    DocOutcome::Failed(reason) if reason.as_str() == "non_existing"
                ));
            }
            "modified_modules" => {
                let modules = parse_modified_modules_reply(reply).expect("module atom list");
                assert!(
                    modules.is_empty(),
                    "frozen modified_modules reply is ETF nil and must decode to an empty \
                     list, got {modules:?}"
                );
            }
            "get_debug_info_none" => {
                assert_eq!(parse_get_debug_info_reply(reply).unwrap(), DebugInfo::None);
            }
            "module_md5" => {
                assert_eq!(
                    parse_module_md5_reply(reply)
                        .unwrap()
                        .expect("valid BEAM digest")
                        .len(),
                    16
                );
            }
            "get_chunk_present" => {
                assert!(
                    parse_get_chunk_reply(reply)
                        .unwrap()
                        .expect("AtU8 chunk")
                        .len()
                        > 4
                );
            }
            "get_chunk_absent" => {
                assert_eq!(parse_get_chunk_reply(reply).unwrap(), None);
            }
            "add_paths_default" => assert_bulk_path_ok(entry, reply, "code:add_paths/1"),
            "add_paths_cache" => assert_bulk_path_ok(entry, reply, "code:add_paths/2"),
            "add_pathsa_default" => assert_bulk_path_ok(entry, reply, "code:add_pathsa/1"),
            "add_pathsa_nocache" => assert_bulk_path_ok(entry, reply, "code:add_pathsa/2"),
            "add_pathsz_default" => assert_bulk_path_ok(entry, reply, "code:add_pathsz/1"),
            "add_pathsz_cache" => assert_bulk_path_ok(entry, reply, "code:add_pathsz/2"),
            "del_paths_mixed" => assert_bulk_path_ok(entry, reply, "code:del_paths/1"),
            "clear_cache" => assert_clear_cache(entry, reply),
            "purge_no_kill" => assert_purge_no_kill(entry, reply),
            "soft_purge_purged" => assert_soft_purge_purged(entry, reply),
            "load_binary_loaded" => assert_load_binary_loaded(entry, reply),
            "load_file_nofile" => assert_load_file_nofile(entry, reply),
            "load_abs_nofile" => assert_load_abs_nofile(entry, reply),
            "ensure_loaded_already" => assert_ensure_loaded_already(entry, reply),
            "ensure_loaded_nofile" => assert_ensure_loaded_nofile(entry, reply),
            "ensure_modules_loaded_ok" => assert_ensure_modules_loaded_ok(entry, reply),
            "delete_true" => assert_delete_true(entry, reply),
            "add_path_added" => assert_add_path_added(entry, reply),
            "add_path_bad_directory" => assert_add_path_bad_directory(entry, reply),
            "del_path_not_found" => assert_del_path_not_found(entry, reply),
            "del_path_deleted" => assert_del_path_deleted(entry, reply),
            "replace_path_added" => assert_replace_path_added(entry, reply),
            "replace_path_bad_directory" => assert_replace_path_bad_directory(entry, reply),
            "set_path_set" => assert_set_path_set(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
    assert_eq!(
        seen.len(),
        EXPECTED_SCENARIO_COUNT,
        "code_oracle.toml must exercise every expected scenario exactly once"
    );
}

// ---------------------------------------------------------------------------
// Per-bif assertion functions
// ---------------------------------------------------------------------------

/// Verify an `all_loaded` reply: non-empty Vec<ModuleEntry> containing at
/// least a handful of modules that are always present on a fresh OTP node.
///
/// `kernel` is the kernel application module; `lists` is the canonical stdlib
/// module. Note: `stdlib` is an *application name*, not a module -- the
/// stdlib application's modules include `lists`, `string`, `io`, etc.
fn assert_all_loaded(entry: &Entry, reply: Term) {
    let modules = parse_all_loaded_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_all_loaded_reply failed: {e:?}",
            entry.description
        )
    });
    assert!(
        !modules.is_empty(),
        "{}: all_loaded must return a non-empty list (got empty)",
        entry.description
    );
    // kernel and lists are always loaded on a peer started from -noshell.
    let has_kernel = modules.iter().any(|e| e.module.as_str() == "kernel");
    let has_lists = modules.iter().any(|e| e.module.as_str() == "lists");
    assert!(
        has_kernel,
        "{}: all_loaded result must contain `kernel`",
        entry.description
    );
    assert!(
        has_lists,
        "{}: all_loaded result must contain `lists` (stdlib module)",
        entry.description
    );
}

/// Verify a `which` reply for a file-loaded module (e.g. `kernel`).
///
/// Must return `Some(ModuleSource::File(path))` with a non-empty path.
fn assert_which_file(entry: &Entry, reply: Term) {
    let result = parse_which_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_which_reply failed: {e:?}", entry.description));
    let source = result.unwrap_or_else(|| {
        panic!(
            "{}: which for loaded module must return Some(source), got None",
            entry.description
        )
    });
    match source {
        ModuleSource::File(ref path) => {
            assert!(
                !path.is_empty(),
                "{}: File path must be non-empty",
                entry.description
            );
        }
        other => {
            panic!(
                "{}: which for file-loaded kernel must return File(path), got {other:?}",
                entry.description
            );
        }
    }
}

/// Verify a `which` reply for an absent module: must return `None`.
fn assert_which_absent(entry: &Entry, reply: Term) {
    let result = parse_which_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_which_reply (absent) failed: {e:?}",
            entry.description
        )
    });
    assert!(
        result.is_none(),
        "{}: which for absent module must return None, got {result:?}",
        entry.description
    );
}

/// Verify a `which` reply for a preloaded module (e.g. `erlang`).
///
/// Must return `Some(ModuleSource::Preloaded)`.
fn assert_which_preloaded(entry: &Entry, reply: Term) {
    let result = parse_which_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_which_reply (preloaded) failed: {e:?}",
            entry.description
        )
    });
    let source = result.unwrap_or_else(|| {
        panic!(
            "{}: which for preloaded module must return Some(Preloaded), got None",
            entry.description
        )
    });
    assert_eq!(
        source,
        ModuleSource::Preloaded,
        "{}: which for erlang must return Preloaded",
        entry.description
    );
}

fn assert_where_is_file_present(entry: &Entry, reply: Term) {
    let path = parse_where_is_file_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_where_is_file_reply failed: {e:?}",
            entry.description
        )
    });
    let path = path.unwrap_or_else(|| {
        panic!(
            "{}: code.beam must be present on the code path",
            entry.description
        )
    });
    assert!(
        path.ends_with("/code.beam"),
        "{}: unexpected code.beam path: {path}",
        entry.description
    );
}

fn assert_where_is_file_absent(entry: &Entry, reply: Term) {
    let result = parse_where_is_file_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_where_is_file_reply failed: {e:?}",
            entry.description
        )
    });
    assert!(result.is_none(), "{}: expected None", entry.description);
}

fn assert_is_loaded_file(entry: &Entry, reply: Term) {
    let result = parse_is_loaded_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_is_loaded_reply failed: {e:?}", entry.description));
    assert!(
        matches!(result, Some(ModuleSource::File(ref path)) if path.ends_with("/kernel.beam")),
        "{}: expected kernel file source, got {result:?}",
        entry.description
    );
}

fn assert_is_loaded_preloaded(entry: &Entry, reply: Term) {
    let result = parse_is_loaded_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_is_loaded_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        Some(ModuleSource::Preloaded),
        "{}: erlang must be preloaded",
        entry.description
    );
}

fn assert_is_loaded_absent(entry: &Entry, reply: Term) {
    let result = parse_is_loaded_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_is_loaded_reply failed: {e:?}", entry.description));
    assert!(result.is_none(), "{}: expected None", entry.description);
}

fn assert_bulk_path_ok(entry: &Entry, reply: Term, call: &'static str) {
    parse_bulk_path_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: bulk path reply failed: {e:?}", entry.description));
}

fn assert_clear_cache(entry: &Entry, reply: Term) {
    parse_clear_cache_reply(reply)
        .unwrap_or_else(|e| panic!("{}: clear_cache reply failed: {e:?}", entry.description));
}

/// Verify a `module_status` reply for a loaded module: must return `Loaded`.
fn assert_module_status_loaded(entry: &Entry, reply: Term) {
    let status = parse_module_status_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_module_status_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        status,
        ModuleStatus::Loaded,
        "{}: module_status for kernel must be Loaded",
        entry.description
    );
}

/// Verify a `module_status` reply for an absent module: must return `NotLoaded`.
fn assert_module_status_not_loaded(entry: &Entry, reply: Term) {
    let status = parse_module_status_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_module_status_reply (not_loaded) failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        status,
        ModuleStatus::NotLoaded,
        "{}: module_status for absent module must be NotLoaded",
        entry.description
    );
}

/// Verify a `get_path` reply: non-empty Vec<String> with valid UTF-8 entries.
fn assert_get_path(entry: &Entry, reply: Term) {
    let paths = parse_get_path_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_get_path_reply failed: {e:?}", entry.description));
    assert!(
        !paths.is_empty(),
        "{}: get_path must return a non-empty list",
        entry.description
    );
    for path in &paths {
        assert!(
            !path.is_empty(),
            "{}: each code path entry must be non-empty",
            entry.description
        );
    }
}

/// Verify a `get_mode` reply: must return `CodeMode::Interactive`.
///
/// The peer starts in interactive mode (the default for `-noshell`).
fn assert_get_mode(entry: &Entry, reply: Term) {
    let mode = parse_get_mode_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_get_mode_reply failed: {e:?}", entry.description));
    assert_eq!(
        mode,
        CodeMode::Interactive,
        "{}: get_mode must return Interactive for a standard peer node",
        entry.description
    );
}

/// Verify a `purge` reply for oracle_eph captured with no old-code slot.
///
/// OTP's `code:purge/1` returns `false` when no process was killed. That
/// covers both "there was no old-code slot" and "old code existed and was
/// purged without killing a process" -- the reply does not distinguish
/// them. The decoder surfaces only the killed flag as
/// `PurgeResult { did_kill: false }`; the capture setup (no old slot) is
/// provenance, not part of the reply's meaning.
fn assert_purge_no_kill(entry: &Entry, reply: Term) {
    let result = parse_purge_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_purge_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        PurgeResult { did_kill: false },
        "{}: purge with no old-code slot must return did_kill: false",
        entry.description
    );
}

/// Verify a `soft_purge` reply for oracle_eph2 with no blocking processes.
///
/// OTP's `code:soft_purge/1` returns `true` when no processes hold old
/// code references. The decoder maps this to `SoftPurgeResult::Purged`.
fn assert_soft_purge_purged(entry: &Entry, reply: Term) {
    let result = parse_soft_purge_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_soft_purge_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        SoftPurgeResult::Purged,
        "{}: soft_purge with no blocking procs must return Purged",
        entry.description
    );
}

/// Verify a `load_binary` reply for a freshly-compiled ephemeral module:
/// must return `LoadOutcome::Loaded(oracle_lb)`.
fn assert_load_binary_loaded(entry: &Entry, reply: Term) {
    let result = parse_load_binary_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_load_binary_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        LoadOutcome::Loaded(erly_symbols::Atom::known("oracle_lb")),
        "{}: load_binary of a fresh module must return Loaded",
        entry.description
    );
}

/// Verify a `load_file` reply for an absent module: must return
/// `LoadOutcome::Failed(NoFile)`.
fn assert_load_file_nofile(entry: &Entry, reply: Term) {
    let result = parse_load_file_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_load_file_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        LoadOutcome::Failed(LoadErrorReason::NoFile),
        "{}: load_file of an absent module must return Failed(NoFile)",
        entry.description
    );
}

/// Verify a `load_abs` reply for an absent file: must return
/// `LoadOutcome::Failed(NoFile)`.
fn assert_load_abs_nofile(entry: &Entry, reply: Term) {
    let result = parse_load_abs_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_load_abs_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        LoadOutcome::Failed(LoadErrorReason::NoFile),
        "{}: load_abs of an absent file must return Failed(NoFile)",
        entry.description
    );
}

/// Verify an `ensure_loaded` reply for an already-loaded module (`lists`):
/// must return `LoadOutcome::Loaded(lists)`.
fn assert_ensure_loaded_already(entry: &Entry, reply: Term) {
    let result = parse_ensure_loaded_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_ensure_loaded_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        LoadOutcome::Loaded(erly_symbols::Atom::known("lists")),
        "{}: ensure_loaded of an already-loaded module must return Loaded",
        entry.description
    );
}

/// Verify an `ensure_loaded` reply for an absent module: must return
/// `LoadOutcome::Failed(NoFile)`.
fn assert_ensure_loaded_nofile(entry: &Entry, reply: Term) {
    let result = parse_ensure_loaded_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_ensure_loaded_reply (absent) failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        LoadOutcome::Failed(LoadErrorReason::NoFile),
        "{}: ensure_loaded of an absent module must return Failed(NoFile)",
        entry.description
    );
}

/// Verify an `ensure_modules_loaded` reply for two already-loaded modules:
/// must return `EnsureModulesLoadedOutcome::AllLoaded`.
fn assert_ensure_modules_loaded_ok(entry: &Entry, reply: Term) {
    let result = parse_ensure_modules_loaded_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_ensure_modules_loaded_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        EnsureModulesLoadedOutcome::AllLoaded,
        "{}: ensure_modules_loaded([lists, kernel]) must return AllLoaded",
        entry.description
    );
}

/// Verify a `delete` reply for a freshly-loaded module with no old version:
/// must return `DeleteResult { deleted: true }`.
fn assert_delete_true(entry: &Entry, reply: Term) {
    let result = parse_delete_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_delete_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        DeleteResult { deleted: true },
        "{}: delete of a fresh module with no old version must return deleted: true",
        entry.description
    );
}

/// Verify an `add_pathz` reply for `/tmp`: must return `AddPathOutcome::Added`.
fn assert_add_path_added(entry: &Entry, reply: Term) {
    let result = parse_add_path_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_add_path_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        AddPathOutcome::Added,
        "{}: add_pathz /tmp must return Added",
        entry.description
    );
}

/// Verify an `add_pathz` reply for an absent directory: must return
/// `AddPathOutcome::BadDirectory`.
fn assert_add_path_bad_directory(entry: &Entry, reply: Term) {
    let result = parse_add_path_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_add_path_reply (bad dir) failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        AddPathOutcome::BadDirectory,
        "{}: add_pathz of an absent directory must return BadDirectory",
        entry.description
    );
}

/// Verify a `del_path` reply for a directory never on the path: must
/// return `DelPathOutcome::NotFound`.
fn assert_del_path_not_found(entry: &Entry, reply: Term) {
    let result = parse_del_path_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_del_path_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        DelPathOutcome::NotFound,
        "{}: del_path of an absent directory must return NotFound",
        entry.description
    );
}

/// Verify a `del_path` reply removing the `/tmp` entry added by
/// `add_path_added`: must return `DelPathOutcome::Deleted`.
fn assert_del_path_deleted(entry: &Entry, reply: Term) {
    let result = parse_del_path_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_del_path_reply (deleted) failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        DelPathOutcome::Deleted,
        "{}: del_path /tmp must return Deleted",
        entry.description
    );
}

/// Verify a `replace_path(tmp, "/tmp")` reply: must return
/// `ReplacePathOutcome::Replaced`.
fn assert_replace_path_added(entry: &Entry, reply: Term) {
    let result = parse_replace_path_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_replace_path_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        ReplacePathOutcome::Replaced,
        "{}: replace_path(tmp, /tmp) must return Replaced",
        entry.description
    );
}

/// Verify a `replace_path` reply where `Dir` does not exist: must return
/// `ReplacePathOutcome::BadDirectory`.
fn assert_replace_path_bad_directory(entry: &Entry, reply: Term) {
    let result = parse_replace_path_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_replace_path_reply (bad dir) failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        result,
        ReplacePathOutcome::BadDirectory,
        "{}: replace_path with an absent directory must return BadDirectory",
        entry.description
    );
}

/// Verify a `set_path` reply appending `/tmp` to the current path: must
/// return `SetPathOutcome::Set`.
fn assert_set_path_set(entry: &Entry, reply: Term) {
    let result = parse_set_path_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_set_path_reply failed: {e:?}", entry.description));
    assert_eq!(
        result,
        SetPathOutcome::Set,
        "{}: set_path(CurrentPath ++ [/tmp]) must return Set",
        entry.description
    );
}
