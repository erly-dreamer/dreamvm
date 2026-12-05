use crate::support::hex_decode;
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
    /// Scenario selector from the frozen fixture schema. Each value names
    /// one captured scenario (e.g. `which_present`, `load_file_nofile`),
    /// not necessarily a single BIF entry point.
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

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.description, &entry.reply_hex);
    decode_with_prefix(&bytes).unwrap_or_else(|e| {
        panic!(
            "{}: captured reply decodes via erly-etf: {e:?}",
            entry.description
        )
    })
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
            other => panic!("unknown oracle scenario selector: {other:?}"),
        }
    }
    assert_eq!(
        seen.len(),
        EXPECTED_SCENARIO_COUNT,
        "code_oracle.toml must exercise every expected scenario exactly once"
    );
}

// ---------------------------------------------------------------------------
// Per-scenario assertion functions
// ---------------------------------------------------------------------------

/// Verify an `all_loaded` reply: the frozen capture decodes to the same
/// number of entries the raw ETF list carries, and representative entries
/// pin each source shape the reply contains: a `File` under the install
/// root (`kernel`), a `File` outside it (`oracle_eph`, loaded from /tmp by
/// an earlier scenario), and `Preloaded` (`erlang`, `zlib`).
///
/// `kernel` is the kernel application module; `lists` is the canonical stdlib
/// module. Note: `stdlib` is an *application name*, not a module: the
/// stdlib application's modules include `lists`, `string`, `io`, etc.
fn assert_all_loaded(entry: &Entry, reply: Term) {
    let decoded_extent = term_proper_list_len(&reply);
    let modules = parse_all_loaded_reply(reply).unwrap_or_else(|e| {
        panic!(
            "{}: parse_all_loaded_reply failed: {e:?}",
            entry.description
        )
    });
    assert_eq!(
        modules.len(),
        decoded_extent,
        "{}: decoded extent must match the frozen reply list",
        entry.description
    );
    let find = |name: &str| {
        modules
            .iter()
            .find(|e| e.module.as_str() == name)
            .unwrap_or_else(|| panic!("{}: all_loaded must contain {name}", entry.description))
    };
    assert_eq!(
        find("erlang").source,
        ModuleSource::Preloaded,
        "{}: erlang must be recorded as Preloaded",
        entry.description
    );
    assert_eq!(
        find("zlib").source,
        ModuleSource::Preloaded,
        "{}: zlib must be recorded as Preloaded",
        entry.description
    );
    let ModuleSource::File(ref kernel_path) = find("kernel").source else {
        panic!(
            "{}: kernel must be recorded as File(path), got {:?}",
            entry.description,
            find("kernel").source
        );
    };
    assert!(
        kernel_path.ends_with("/kernel.beam"),
        "{}: kernel path must end in /kernel.beam, got {kernel_path}",
        entry.description
    );
    assert_eq!(
        find("oracle_eph").source,
        ModuleSource::File("/tmp/oracle_eph.beam".to_owned()),
        "{}: oracle_eph must carry its own load path verbatim",
        entry.description
    );
}

/// Number of elements in a decoded proper list (or 0 for `Nil`).
fn term_proper_list_len(term: &Term) -> usize {
    match term {
        Term::Nil => 0,
        Term::List { elements, tail } => elements.len() + term_proper_list_len(tail),
        other => panic!("expected a list reply, got {other:?}"),
    }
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
                path.ends_with("/kernel.beam"),
                "{}: File path must end in /kernel.beam, got {path}",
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
    // The captured peer resolved `code.beam` under a POSIX-absolute install
    // root, so the reply starts with `/`. `Path::is_absolute` would reject
    // that same POSIX string on a Windows test host, so test the separator
    // directly; the filename suffix pins the match independently.
    assert!(
        path.starts_with('/'),
        "{}: code.beam path must be POSIX-absolute, got {path}",
        entry.description
    );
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

/// Verify a `get_path` reply: the frozen capture decodes to a complete,
/// ordered 37-entry path list. The captured boot path is the pinned OTP
/// install's full `lib` listing followed by the `.` and `/tmp` entries an
/// earlier scenario added. The host-specific install prefix (shared by the
/// kernel and stdlib entries) is stripped before comparing, so the test
/// pins the portable projection exactly, in order, with no truncation.
fn assert_get_path(entry: &Entry, reply: Term) {
    const BOOT_PATH_PROJECTION: &[&str] = &[
        "kernel-11.0.4/ebin",
        "stdlib-8.1.1/ebin",
        "xmerl-2.2/ebin",
        "wx-2.7/ebin",
        "tools-4.2.3/ebin",
        "tftp-1.3/ebin",
        "syntax_tools-4.1.1/ebin",
        "ssl-11.7.8/ebin",
        "ssh-6.0.7/ebin",
        "snmp-5.20.6/ebin",
        "sasl-4.4/ebin",
        "runtime_tools-2.5/ebin",
        "reltool-1.1/ebin",
        "public_key-1.21.8/ebin",
        "parsetools-2.8/ebin",
        "os_mon-2.12/ebin",
        "odbc-2.17.2/ebin",
        "observer-2.19/ebin",
        "mnesia-4.27.1/ebin",
        "megaco-4.9.2/ebin",
        "inets-9.8.1/ebin",
        "ftp-1.2.6/ebin",
        "eunit-2.11/ebin",
        "et-1.8/ebin",
        "erts-17.1.1/ebin",
        "erl_interface-5.8.2/ebin",
        "eldap-1.3.1/ebin",
        "edoc-1.5/ebin",
        "diameter-2.7.2/ebin",
        "dialyzer-6.0.4/ebin",
        "debugger-7.0/ebin",
        "crypto-5.10/ebin",
        "compiler-10.0.7/ebin",
        "common_test-1.31.2/ebin",
        "asn1-5.5.2/ebin",
        ".",
        "/tmp",
    ];
    let paths = parse_get_path_reply(reply)
        .unwrap_or_else(|e| panic!("{}: parse_get_path_reply failed: {e:?}", entry.description));
    assert_eq!(
        paths.len(),
        BOOT_PATH_PROJECTION.len(),
        "{}: the frozen capture carries the full boot path, got {} entries",
        entry.description,
        paths.len()
    );
    // The install root is the directory the kernel and stdlib entries share.
    let install_root = shared_dir_prefix(&paths[0], &paths[1]);
    for (i, (got, expected)) in paths.iter().zip(BOOT_PATH_PROJECTION).enumerate() {
        // Install-rooted entries are compared after stripping the root; the
        // trailing `.` and `/tmp` entries sit outside it and compare whole.
        let stripped = got.strip_prefix(&install_root).unwrap_or(got.as_str());
        assert_eq!(
            stripped, *expected,
            "{}: code path entry {i} drifted from the frozen capture",
            entry.description
        );
    }
}

/// The longest directory boundary the two path entries share: their common
/// prefix cut back to the last `/` (inclusive).
fn shared_dir_prefix(a: &str, b: &str) -> String {
    let common = a
        .bytes()
        .zip(b.bytes())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x as char)
        .collect::<String>();
    match common.rfind('/') {
        Some(cut) => common[..=cut].to_owned(),
        None => String::new(),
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
