//! Whole-program `.beam` reachability and debug-chunk tree-shaking (`--shake=modules|deep`).
//!
//! - [`ShakeMode::Modules`]: builds a conservative whole-program reachability graph across
//!   bundled application archives and optional carried OTP/Elixir runtime archives. Preserves
//!   `.app` `{mod, {M, _}}` start callbacks, `no_dot_erlang.boot` `primLoad` modules,
//!   [`ShakeRoots`] (the entry module, start applications, and `keep_modules` patterns),
//!   `-on_load` and NIF modules in reachable applications, Elixir
//!   consolidated protocol implementations, and full `ImpT` + `AtU8` + `LitT` atom-reference
//!   closure: any module named by an atom in the atom table or in a literal, including the
//!   module of a `fun M:F/A` literal, is kept, so `apply(Mod, Fun, Args)` with a compile-time
//!   module atom keeps `Mod`. Every `Stored` runtime module is kept along with what it
//!   references, and a bundle of library applications only (no start callback, no
//!   `keep_modules`) keeps every module its archives carry. Where several shipped images share
//!   a module name, the references and hooks of every one of them are followed, since which
//!   image the code path serves depends on archive order. A module whose atoms, imports,
//!   literals, or code cannot be decoded stops the shake with [`ShakeError::UnreadableBeam`], and an
//!   undecodable runtime `.boot` script with [`ShakeError::UnreadableBoot`], instead of
//!   pruning on missing evidence.
//! - [`ShakeMode::Deep`]: everything in [`ShakeMode::Modules`] plus stripping non-runtime debug
//!   and documentation chunks (`Abst`, `Docs`, `ExDc`, and Erlang / non-macro `Dbgi`) while
//!   verifying every rewritten `FOR1...BEAM` IFF container through both
//!   [`ParsedBeam::parse_executable`] and [`load_beam_module`]. Literal tables are kept whole:
//!   the OTP compiler only emits literals that code or retained metadata references. Elixir
//!   macro `Dbgi` is additionally retained when the reachable set contains `elixir_compiler` or
//!   `Elixir.Mix` and the module itself defines a macro; when neither gate name is reachable,
//!   every `Dbgi` chunk is stripped.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use crate::archive::MAX_APP_RESOURCE_BYTES;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, MAX_APPLICATION_FILE_BYTES,
    MAX_APPLICATION_TOTAL_BYTES, MAX_ARCHIVE_ENTRY_BYTES, RuntimeProfile,
    validate_application_archive,
};
use dreamvm_core_word::AtomTable;
use erly_beam::disasm::{ExecutableTables, disassemble_executable};
use erly_beam::{DebugInfo, ParsedBeam, encode_chunks};
use erly_etf::Term;
use erly_release::app_resource::{
    from_source_bytes as parse_app_resource, render as render_app_resource,
};
use erly_release::boot_script::{Instruction as BootInsn, parse_bytes as parse_boot_bytes};
use erly_syntax::elixir_dbgi::{DefinitionKind, parse_module as parse_elixir_dbgi};
use sha2::{Digest, Sha256};

/// Tree-shaking depth selected for `dreamvm build --shake`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShakeMode {
    /// Prune unreachable `.beam` modules across bundled archives using conservative atom closure.
    Modules,
    /// Prune unreachable `.beam` modules and strip debug and documentation chunks.
    Deep,
}

/// What a shaken bundle must keep beyond its applications' own start callbacks.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShakeRoots<'a> {
    /// Module name patterns kept with everything they reach: exact names, or a
    /// trailing `*` for a prefix.
    pub keep_modules: &'a [String],
    /// The module the executable calls first, such as the `[project] entry` module.
    pub entry_module: Option<&'a str>,
    /// Applications started at boot, kept with the applications they depend on.
    pub start_apps: &'a [String],
}

/// Input application archive passed to [`shake_bundle_archives`].
#[derive(Clone, Debug)]
pub struct AppArchiveInput {
    /// OTP application name.
    pub name: String,
    /// OTP application version.
    pub version: String,
    /// Raw `.zip` bytes produced by `pack_application`.
    pub zip_bytes: Vec<u8>,
}

/// Shaken application archive produced by [`shake_bundle_archives`].
#[derive(Clone, Debug)]
pub struct ShakenAppArchive {
    /// OTP application name.
    pub name: String,
    /// OTP application version.
    pub version: String,
    /// Deterministic rewritten `.zip` bytes passing `validate_application_archive`.
    pub zip_bytes: Vec<u8>,
    /// Number of `.beam` modules in this application before shaking.
    pub modules_before: usize,
    /// Number of `.beam` modules retained after shaking.
    pub modules_after: usize,
}

/// Whole-program tree-shaking results and exact savings metrics.
#[derive(Clone, Debug, Default)]
pub struct TreeShakeReport {
    /// Rewritten bundled application archives in input order.
    pub apps: Vec<ShakenAppArchive>,
    /// Optional rewritten carried `otp.zip` archive bytes.
    pub otp_zip_bytes: Option<Vec<u8>>,
    /// Optional rewritten carried `elixir.zip` archive bytes.
    pub elixir_zip_bytes: Option<Vec<u8>>,
    /// Total `.beam` modules scanned across shaken archives before pruning.
    pub modules_before: usize,
    /// Total `.beam` modules retained across shaken archives after pruning.
    pub modules_after: usize,
    /// Number of unreachable `.beam` modules pruned.
    pub modules_pruned: usize,
    /// Number of non-runtime `.beam` chunks (`Abst`, `Docs`, `ExDc`, `Dbgi`) stripped in `Deep` mode.
    pub chunks_stripped: usize,
    /// Aggregate compressed archive byte size before shaking.
    pub bytes_before: u64,
    /// Aggregate compressed archive byte size after shaking.
    pub bytes_after: u64,
    /// Total compressed archive bytes saved (`bytes_before.saturating_sub(bytes_after)`).
    pub bytes_saved: u64,
}

/// Errors surfaced during build-time tree-shaking.
#[derive(Debug, thiserror::Error)]
pub enum ShakeError {
    /// Opening or reading an archive entry failed.
    #[error("cannot read archive {archive}: {detail}")]
    ArchiveRead {
        /// Archive label.
        archive: String,
        /// Underlying error detail.
        detail: String,
    },
    /// A `.beam` member's module name, imports, literals, or code could not be
    /// decoded, so what it references is unknown. Shaking stops rather than
    /// prune modules on missing evidence.
    #[error("cannot read the references of {entry} in {archive}: {detail}")]
    UnreadableBeam {
        /// Archive label.
        archive: String,
        /// Archive member path of the `.beam` file.
        entry: String,
        /// Underlying decode error.
        detail: String,
    },
    /// A runtime `.boot` script could not be decoded, so the modules its
    /// boot sequence loads and calls are unknown. Shaking stops rather than
    /// prune them.
    #[error("cannot read the boot script {entry} in {archive}: {detail}")]
    UnreadableBoot {
        /// Archive label.
        archive: String,
        /// Archive member path of the `.boot` file.
        entry: String,
        /// Underlying decode error.
        detail: String,
    },
    /// An `.app` application descriptor could not be decoded, so its
    /// `{mod, ...}` callback and dependency roots are unknown.
    #[error("cannot read the application descriptor {entry} in {archive}: {detail}")]
    UnreadableApp {
        /// Archive label.
        archive: String,
        /// Archive member path of the `.app` file.
        entry: String,
        /// Underlying decode error.
        detail: String,
    },
    /// Re-packing or validating a shaken archive failed.
    #[error("failed to repack shaken archive {archive}: {detail}")]
    ArchiveWrite {
        /// Archive label.
        archive: String,
        /// Underlying error detail.
        detail: String,
    },
}

/// Built-in Elixir protocol target type suffixes (`Elixir.<Proto>.<BuiltinType>`).
const ELIXIR_BUILTIN_PROTOCOL_IMPLS: &[&str] = &[
    "Any",
    "Atom",
    "BitString",
    "Float",
    "Function",
    "Integer",
    "List",
    "Map",
    "PID",
    "Port",
    "Reference",
    "Tuple",
];

/// Core OTP runtime modules always preserved when shaking `otp.zip` so interactive/daemon/RPC
/// entrypoints and `OTP_SNAPSHOT_CORE_MODULES` remain available.
const ALWAYS_KEEP_OTP_MODULES: &[&str] = &[
    "init",
    "erl_prim_loader",
    "prim_file",
    "prim_inet",
    "prim_zip",
    "prim_buffer",
    "prim_eval",
    "zlib",
    "erts_code_purger",
    "erts_internal",
    "erts_literal_area_collector",
    "erlang",
    "lists",
    "maps",
    "proplists",
    "orddict",
    "ordsets",
    "sets",
    "gb_trees",
    "gb_sets",
    "queue",
    "unicode",
    "unicode_util",
    "string",
    "io",
    "io_lib",
    "io_lib_format",
    "gen",
    "gen_server",
    "gen_event",
    "gen_statem",
    "proc_lib",
    "supervisor",
    "sys",
    "application",
    "application_controller",
    "application_master",
    "code",
    "code_server",
    "error_logger",
    "logger",
    "file",
    "filename",
    "filelib",
    "os",
    "timer",
    "ets",
    "persistent_term",
    "counters",
    "atomics",
    "binary",
    "math",
    "rand",
    "rpc",
    "erpc",
    "net_kernel",
    "auth",
    "global",
    "pg",
];

/// Core Elixir runtime modules always preserved when `profile == RuntimeProfile::Elixir`.
const ALWAYS_KEEP_ELIXIR_MODULES: &[&str] = &[
    "elixir",
    "elixir_config",
    "elixir_sup",
    "elixir_code_server",
    "elixir_tokenizer",
    "elixir_parser",
    "elixir_expand",
    "elixir_erl",
    "erl_scan",
    "epp",
    "Elixir.Kernel",
    "Elixir.Kernel.CLI",
    "Elixir.Code",
    "Elixir.Enum",
    "Elixir.List",
    "Elixir.Map",
    "Elixir.Keyword",
    "Elixir.Access",
    "Elixir.IO",
    "Elixir.System",
    "Elixir.Application",
    "Elixir.Supervisor",
    "Elixir.Logger",
    "Elixir.IEx",
];

#[derive(Clone, Debug)]
struct ScannedBeam {
    module_name: String,
    app_name: Option<String>,
    has_on_load: bool,
    loads_nif: bool,
    referenced_atoms: Vec<String>,
}

/// Maximum aggregate uncompressed bytes admitted when reading a runtime ZIP (`otp.zip`/`elixir.zip`).
const MAX_RUNTIME_ARCHIVE_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
struct RawZipEntry {
    name: String,
    is_dir: bool,
    compression: zip::CompressionMethod,
    mode: u32,
    bytes: Vec<u8>,
    parsed_module_name: Option<String>,
}

/// Reads `reader` to its end, consuming at most `cap + 1` bytes; a result longer
/// than `cap` means the stream overran the cap.
fn read_capped(reader: impl Read, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Reads every entry of a ZIP, bounding each body by its entry cap and by what
/// is left of the aggregate budget before it is inflated. `descriptor` names an
/// `.app` entry that is further capped at [`MAX_APP_RESOURCE_BYTES`].
fn read_zip_entries(
    label: &str,
    zip_bytes: &[u8],
    max_entry_bytes: u64,
    max_total_bytes: u64,
    descriptor: Option<&str>,
) -> Result<Vec<RawZipEntry>, ShakeError> {
    let read_error = |detail: String| ShakeError::ArchiveRead {
        archive: label.to_owned(),
        detail,
    };
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(|e| read_error(e.to_string()))?;
    let mut out = Vec::with_capacity(archive.len());
    let mut total_uncompressed = 0_u64;
    for idx in 0..archive.len() {
        let file = archive
            .by_index(idx)
            .map_err(|e| read_error(e.to_string()))?;
        let name = file.name().to_owned();
        let is_dir = file.is_dir();
        let compression = file.compression();
        let mode = file.unix_mode().unwrap_or(APPLICATION_FILE_MODE);
        let mut bytes = Vec::new();
        if !is_dir {
            let is_descriptor = descriptor == Some(name.as_str());
            let entry_cap = if is_descriptor {
                max_entry_bytes.min(MAX_APP_RESOURCE_BYTES as u64)
            } else {
                max_entry_bytes
            };
            let remaining = max_total_bytes.saturating_sub(total_uncompressed);
            let over_entry = |size: Option<u64>| {
                if is_descriptor {
                    ShakeError::UnreadableApp {
                        archive: label.to_owned(),
                        entry: name.clone(),
                        detail: format!("resource exceeds the {entry_cap} byte limit"),
                    }
                } else {
                    read_error(match size {
                        Some(size) => format!(
                            "entry {name:?} declares {size} uncompressed bytes (limit {entry_cap})"
                        ),
                        None => format!(
                            "entry {name:?} exceeds uncompressed byte limit ({entry_cap} bytes)"
                        ),
                    })
                }
            };
            let over_total = || {
                read_error(format!(
                    "archive exceeds total uncompressed byte limit ({max_total_bytes} bytes)"
                ))
            };
            if file.size() > entry_cap {
                return Err(over_entry(Some(file.size())));
            }
            if file.size() > remaining {
                return Err(over_total());
            }
            // The header size is untrusted: bound the inflation itself.
            bytes = read_capped(file, entry_cap.min(remaining))
                .map_err(|e| read_error(e.to_string()))?;
            if bytes.len() as u64 > entry_cap {
                return Err(over_entry(None));
            }
            if bytes.len() as u64 > remaining {
                return Err(over_total());
            }
            total_uncompressed += bytes.len() as u64;
        }
        out.push(RawZipEntry {
            name,
            is_dir,
            compression,
            mode,
            bytes,
            parsed_module_name: None,
        });
    }
    Ok(out)
}

/// Every scanned image of each module name. Several archives can ship an image
/// under one name, and which one the code path serves depends on its order, so
/// closure follows the references of all of them.
type ModuleScans = HashMap<String, Vec<ScannedBeam>>;

/// Marks the scanned module `name` reachable and queues it for the closure.
fn seed_module(
    name: &str,
    known: &ModuleScans,
    reach: &mut HashSet<String>,
    queue: &mut VecDeque<String>,
) {
    if known.contains_key(name) && reach.insert(name.to_owned()) {
        queue.push_back(name.to_owned());
    }
}

/// Seeds an application's `{mod, {Module, Args}}` start callback: the module,
/// and every module an atom in `Args` names.
fn seed_start_callback(
    callback: &erly_release::app_resource::ModCallback,
    known: &ModuleScans,
    reach: &mut HashSet<String>,
    queue: &mut VecDeque<String>,
) {
    seed_module(callback.module.as_str(), known, reach, queue);
    let mut arg_atoms = HashSet::new();
    collect_term_atoms(&callback.args, &mut arg_atoms);
    for atom in arg_atoms {
        seed_module(&atom, known, reach, queue);
    }
}

fn collect_term_atoms(term: &Term, out: &mut HashSet<String>) {
    match term {
        Term::Atom(a) => {
            out.insert(a.as_str().to_owned());
        }
        Term::Tuple(elems) => {
            for e in elems {
                collect_term_atoms(e, out);
            }
        }
        Term::List { elements, tail } => {
            for e in elements {
                collect_term_atoms(e, out);
            }
            collect_term_atoms(tail, out);
        }
        Term::Map(pairs) => {
            for (k, v) in pairs {
                collect_term_atoms(k, out);
                collect_term_atoms(v, out);
            }
        }
        // `fun M:F/A` with constant `M` and `F` compiles to an export literal,
        // which names its module nowhere else in the `.beam`.
        Term::Export(export) => {
            out.insert(export.module.as_str().to_owned());
            out.insert(export.function.as_str().to_owned());
        }
        Term::NewFun(fun) => {
            out.insert(fun.module.as_str().to_owned());
            for value in &fun.free_vars {
                collect_term_atoms(value, out);
            }
        }
        Term::NativeRecord(record) => {
            out.insert(record.module.as_str().to_owned());
            out.insert(record.name.as_str().to_owned());
            for (field, value) in &record.fields {
                out.insert(field.as_str().to_owned());
                collect_term_atoms(value, out);
            }
        }
        _ => {}
    }
}

/// Reads one module's reachability evidence: its name, every atom named by its
/// atom table, imports, and literals, and whether it loads a NIF or runs an
/// `-on_load` hook. Chunks are selected as the loader selects them (the last
/// occurrence of each), so the evidence is what will run. A part that cannot be
/// decoded is an error rather than an empty reference set, so no module is
/// pruned on missing evidence.
fn scan_beam_dependencies(raw_bytes: &[u8], app_name: Option<&str>) -> Result<ScannedBeam, String> {
    let parsed = ParsedBeam::parse_executable(raw_bytes).map_err(|e| e.to_string())?;
    let module_name = parsed
        .atoms()
        .first()
        .ok_or("the atom table is empty")?
        .as_str()
        .to_owned();

    let mut atom_refs: HashSet<String> = parsed
        .atoms()
        .iter()
        .map(|a| a.as_str().to_owned())
        .collect();
    let imports = parsed.imports().map_err(|e| format!("import table: {e}"))?;
    let literals = parsed
        .literals()
        .transpose()
        .map_err(|e| format!("literal table: {e}"))?
        .unwrap_or_default();
    let lines = parsed
        .lines()
        .transpose()
        .map_err(|e| format!("line table: {e}"))?;
    let mut loads_nif = false;
    for imp in &imports {
        if imp.module.as_str() == "erlang" && imp.name.as_str() == "load_nif" && imp.arity == 2 {
            loads_nif = true;
        }
        atom_refs.insert(imp.module.as_str().to_owned());
    }
    for lit in &literals {
        collect_term_atoms(lit, &mut atom_refs);
    }
    // OTP's compiler turns `-on_load(F/0)` into an `on_load` instruction at the
    // start of `F` and drops the attribute (`beam_asm:on_load/2`).
    let code = disassemble_executable(
        &parsed,
        ExecutableTables {
            imports: &imports,
            literals: &literals,
            lines: lines.as_ref(),
        },
    )
    .map_err(|e| format!("code: {e}"))?;
    let has_on_load = code
        .functions
        .iter()
        .flat_map(|function| &function.instructions)
        .any(|insn| insn.op.name == "on_load");

    atom_refs.remove(&module_name);
    let mut referenced_atoms: Vec<String> = atom_refs.into_iter().collect();
    referenced_atoms.sort();
    Ok(ScannedBeam {
        module_name,
        app_name: app_name.map(str::to_owned),
        has_on_load,
        loads_nif,
        referenced_atoms,
    })
}

fn matches_keep_pattern(pattern: &str, module_name: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    let normalized_pat = if pat.starts_with(':') {
        pat.trim_start_matches(':')
    } else {
        pat
    };
    if normalized_pat == "*" {
        return true;
    }
    let candidates = if !normalized_pat.starts_with("Elixir.")
        && normalized_pat
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        [
            normalized_pat.to_owned(),
            format!("Elixir.{normalized_pat}"),
        ]
    } else {
        [normalized_pat.to_owned(), String::new()]
    };
    for cand in &candidates {
        if cand.is_empty() {
            continue;
        }
        if let Some(prefix) = cand.strip_suffix('*') {
            if module_name.starts_with(prefix) {
                return true;
            }
        } else if module_name == cand {
            return true;
        }
    }
    false
}

/// Splits a runtime archive member directly inside an application's
/// `lib/<dir>/ebin` directory into that directory and the file name. Members
/// anywhere else, including `.beam` files under `priv/` or below `ebin/`, are
/// resources rather than modules or descriptors.
fn runtime_ebin_member(entry_name: &str) -> Option<(&str, &str)> {
    let (ebin, file) = entry_name.rsplit_once('/')?;
    let app_dir = ebin.strip_prefix("lib/")?.strip_suffix("/ebin")?;
    (!app_dir.is_empty() && !app_dir.contains('/')).then_some((ebin, file))
}

/// The module a file in an ebin directory defines: its stem, when it is a
/// `.beam` file with a non-empty stem.
fn module_stem(file: &str) -> Option<&str> {
    file.strip_suffix(".beam").filter(|stem| !stem.is_empty())
}

/// The application owning the runtime `ebin` directory: the name its `.app`
/// descriptor declares, or, without a descriptor, the directory name up to its
/// first hyphen, as OTP's code server names a code path directory
/// (`code_server:get_name/1`).
fn runtime_ebin_owner(ebin: &str, described: &HashMap<String, String>) -> String {
    if let Some(name) = described.get(ebin) {
        return name.clone();
    }
    let dir = ebin
        .strip_prefix("lib/")
        .and_then(|rest| rest.strip_suffix("/ebin"))
        .unwrap_or(ebin);
    dir.split_once('-').map_or(dir, |(app, _)| app).to_owned()
}

fn parsed_beam_defines_elixir_macros(parsed: &ParsedBeam<'_>) -> bool {
    let Some(Ok(DebugInfo::Elixir {
        version,
        metadata,
        specs,
    })) = parsed.dbgi()
    else {
        return false;
    };
    let Ok(elixir_dbgi) = parse_elixir_dbgi(metadata, specs, version) else {
        return false;
    };
    elixir_dbgi
        .definitions
        .iter()
        .any(|d| matches!(d.kind, DefinitionKind::Defmacro | DefinitionKind::Defmacrop))
}

/// Applies `ShakeMode::Deep` chunk stripping to a single `.beam` payload, verifying the
/// rewritten `FOR1...BEAM` IFF container via both [`ParsedBeam::parse_executable`] and
/// [`load_beam_module`].
///
/// Returns `(bytes, chunks_stripped)`. When there is nothing to strip, or parsing or
/// verification rejects the rewrite, `bytes` are the original `raw_bytes` unchanged.
fn shake_single_beam_deep(raw_bytes: &[u8], retain_elixir_macro_dbgi: bool) -> (Vec<u8>, usize) {
    let Ok(parsed) = ParsedBeam::parse(raw_bytes) else {
        return (raw_bytes.to_vec(), 0);
    };
    let has_elixir_macros = retain_elixir_macro_dbgi && parsed_beam_defines_elixir_macros(&parsed);
    let mut chunks = parsed.to_chunks();
    let chunks_before = chunks.len();
    chunks.retain(|chunk| match &chunk.id {
        b"Abst" | b"Docs" | b"ExDc" => false,
        b"Dbgi" => has_elixir_macros,
        _ => true,
    });
    let chunks_stripped = chunks_before - chunks.len();
    if chunks_stripped == 0 {
        return (raw_bytes.to_vec(), 0);
    }
    let Ok(encoded) = encode_chunks(&chunks) else {
        return (raw_bytes.to_vec(), 0);
    };
    if ParsedBeam::parse_executable(&encoded).is_err()
        || load_beam_module(&encoded, &AtomTable::new()).is_err()
    {
        return (raw_bytes.to_vec(), 0);
    }
    (encoded, chunks_stripped)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn repack_application_zip(
    app_name: &str,
    app_version: &str,
    entries: Vec<(String, zip::CompressionMethod, Vec<u8>)>,
) -> Result<Vec<u8>, ShakeError> {
    let mut sorted = entries;
    sorted.sort_by(|a, b| a.0.cmp(&b.0));

    let mut index = String::new();
    let _ = writeln!(index, "{APPLICATION_INDEX_HEADER}");
    let _ = writeln!(index, "name={app_name}");
    let _ = writeln!(index, "version={app_version}");
    for (path, _, bytes) in &sorted {
        let digest = sha256_hex(bytes);
        let _ = writeln!(
            index,
            "file={path}\t{}\t{:o}\t{digest}",
            bytes.len(),
            APPLICATION_FILE_MODE
        );
    }

    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let timestamp = zip::DateTime::default();

    let index_opts = zip::write::FileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(APPLICATION_FILE_MODE)
        .last_modified_time(timestamp);
    writer
        .start_file(".dreamvm/index", index_opts)
        .map_err(|e| ShakeError::ArchiveWrite {
            archive: app_name.to_owned(),
            detail: e.to_string(),
        })?;
    writer
        .write_all(index.as_bytes())
        .map_err(|e| ShakeError::ArchiveWrite {
            archive: app_name.to_owned(),
            detail: e.to_string(),
        })?;

    for (path, method, bytes) in &sorted {
        let opts = zip::write::FileOptions::default()
            .compression_method(*method)
            .unix_permissions(APPLICATION_FILE_MODE)
            .last_modified_time(timestamp)
            .large_file(bytes.len() as u64 >= u64::from(u32::MAX));
        writer
            .start_file(path, opts)
            .map_err(|e| ShakeError::ArchiveWrite {
                archive: app_name.to_owned(),
                detail: e.to_string(),
            })?;
        writer
            .write_all(bytes)
            .map_err(|e| ShakeError::ArchiveWrite {
                archive: app_name.to_owned(),
                detail: e.to_string(),
            })?;
    }

    let zip_bytes = writer
        .finish()
        .map_err(|e| ShakeError::ArchiveWrite {
            archive: app_name.to_owned(),
            detail: e.to_string(),
        })?
        .into_inner();
    validate_application_archive(app_name, app_version, &zip_bytes).map_err(|e| {
        ShakeError::ArchiveWrite {
            archive: app_name.to_owned(),
            detail: format!("shaken application archive failed validation: {e}"),
        }
    })?;
    Ok(zip_bytes)
}

/// Renders a descriptor whose module list shaking trimmed, refusing one that
/// does not read back as the same application.
fn render_rewritten_app(
    archive: &str,
    entry: &str,
    app: &erly_release::app_resource::App,
) -> Result<Vec<u8>, ShakeError> {
    let rendered = render_app_resource(app);
    if parse_app_resource(rendered.as_bytes()).ok().as_ref() != Some(app) {
        return Err(ShakeError::ArchiveWrite {
            archive: archive.to_owned(),
            detail: format!("the rewritten {entry} does not read back as the same descriptor"),
        });
    }
    Ok(rendered.into_bytes())
}

fn repack_runtime_zip(label: &str, entries: &[RawZipEntry]) -> Result<Vec<u8>, ShakeError> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let timestamp = zip::DateTime::default();
    for entry in entries {
        let opts = zip::write::FileOptions::default()
            .compression_method(entry.compression)
            .unix_permissions(entry.mode)
            .last_modified_time(timestamp)
            .large_file(entry.bytes.len() as u64 >= u64::from(u32::MAX));
        if entry.is_dir {
            writer
                .add_directory(&entry.name, opts)
                .map_err(|e| ShakeError::ArchiveWrite {
                    archive: label.to_owned(),
                    detail: e.to_string(),
                })?;
            continue;
        }
        writer
            .start_file(&entry.name, opts)
            .map_err(|e| ShakeError::ArchiveWrite {
                archive: label.to_owned(),
                detail: e.to_string(),
            })?;
        writer
            .write_all(&entry.bytes)
            .map_err(|e| ShakeError::ArchiveWrite {
                archive: label.to_owned(),
                detail: e.to_string(),
            })?;
    }
    Ok(writer
        .finish()
        .map_err(|e| ShakeError::ArchiveWrite {
            archive: label.to_owned(),
            detail: e.to_string(),
        })?
        .into_inner())
}

/// Runs conservative whole-program `.beam` reachability (`Modules`) and optional debug and
/// documentation chunk stripping (`Deep`) across `apps` and optional carried `otp_zip` /
/// `elixir_zip` archives.
///
/// # Errors
///
/// Returns [`ShakeError`] if an input archive cannot be read, a module's references cannot be
/// decoded, or a rewritten archive fails deterministic ZIP re-packing / validation.
pub fn shake_bundle_archives(
    mode: ShakeMode,
    profile: RuntimeProfile,
    apps: &[AppArchiveInput],
    otp_zip: Option<&[u8]>,
    elixir_zip: Option<&[u8]>,
    roots: &ShakeRoots<'_>,
) -> Result<TreeShakeReport, ShakeError> {
    let keep_modules = roots.keep_modules;
    let mut bytes_before: u64 = apps.iter().map(|a| a.zip_bytes.len() as u64).sum();
    if let Some(b) = otp_zip {
        bytes_before += b.len() as u64;
    }
    if let Some(b) = elixir_zip {
        bytes_before += b.len() as u64;
    }

    let mut app_entries_vec: Vec<Vec<RawZipEntry>> = Vec::with_capacity(apps.len());
    for app in apps {
        app_entries_vec.push(read_zip_entries(
            &app.name,
            &app.zip_bytes,
            MAX_APPLICATION_FILE_BYTES,
            MAX_APPLICATION_TOTAL_BYTES,
            Some(&format!("ebin/{}.app", app.name)),
        )?);
    }
    let mut otp_entries = match otp_zip {
        Some(b) => Some(read_zip_entries(
            "otp.zip",
            b,
            MAX_ARCHIVE_ENTRY_BYTES,
            MAX_RUNTIME_ARCHIVE_TOTAL_BYTES,
            None,
        )?),
        None => None,
    };
    let mut elixir_entries = match elixir_zip {
        Some(b) => Some(read_zip_entries(
            "elixir.zip",
            b,
            MAX_ARCHIVE_ENTRY_BYTES,
            MAX_RUNTIME_ARCHIVE_TOTAL_BYTES,
            None,
        )?),
        None => None,
    };

    // 1. Index all `.beam` modules, `.app` manifests, and `.boot` `primLoad` roots across the universe.
    let mut scanned_by_mod: ModuleScans = HashMap::new();
    let mut runtime_apps: HashMap<String, erly_release::app_resource::App> = HashMap::new();
    // Runtime `lib/<dir>/ebin` directory to the application its `.app` declares.
    let mut ebin_owners: HashMap<String, String> = HashMap::new();
    let mut bundled_apps_parsed: Vec<Option<erly_release::app_resource::App>> =
        Vec::with_capacity(apps.len());
    let mut boot_primload_roots: BTreeSet<String> = BTreeSet::new();
    // Every module a bundled archive carries, whatever its descriptor lists.
    let mut bundled_modules: Vec<String> = Vec::new();
    // Runtime modules emission keeps whatever closure finds (see step 6).
    let mut stored_runtime_modules: Vec<String> = Vec::new();

    for (app_idx, app) in apps.iter().enumerate() {
        let app_res_path = format!("ebin/{}.app", app.name);
        let mut parsed_app = None;
        for entry in &mut app_entries_vec[app_idx] {
            if entry.is_dir {
                continue;
            }
            if entry.name == app_res_path {
                let res = parse_app_resource(&entry.bytes).map_err(|error| {
                    ShakeError::UnreadableApp {
                        archive: app.name.clone(),
                        entry: entry.name.clone(),
                        detail: error.to_string(),
                    }
                })?;
                parsed_app = Some(res);
            } else if crate::archive::is_module_path(&entry.name) {
                let sc =
                    scan_beam_dependencies(&entry.bytes, Some(&app.name)).map_err(|detail| {
                        ShakeError::UnreadableBeam {
                            archive: app.name.clone(),
                            entry: entry.name.clone(),
                            detail,
                        }
                    })?;
                entry.parsed_module_name = Some(sc.module_name.clone());
                bundled_modules.push(sc.module_name.clone());
                scanned_by_mod
                    .entry(sc.module_name.clone())
                    .or_default()
                    .push(sc);
            }
        }
        bundled_apps_parsed.push(parsed_app);
    }

    for (rt_label, rt_entries) in [
        ("otp.zip", otp_entries.as_deref_mut()),
        ("elixir.zip", elixir_entries.as_deref_mut()),
    ] {
        let Some(rt_entries) = rt_entries else {
            continue;
        };
        for entry in rt_entries.iter() {
            if entry.is_dir {
                continue;
            }
            let ext = Path::new(&entry.name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let ebin_member = runtime_ebin_member(&entry.name);
            if ext.eq_ignore_ascii_case("boot") {
                let boot =
                    parse_boot_bytes(&entry.bytes).map_err(|error| ShakeError::UnreadableBoot {
                        archive: rt_label.to_owned(),
                        entry: entry.name.clone(),
                        detail: error.to_string(),
                    })?;
                for insn in &boot.instructions {
                    match insn {
                        BootInsn::PreLoaded(mods) | BootInsn::PrimLoad(mods) => {
                            for m in mods {
                                boot_primload_roots.insert(m.as_str().to_owned());
                            }
                        }
                        BootInsn::Apply(mfa) => {
                            boot_primload_roots.insert(mfa.module.as_str().to_owned());
                        }
                        BootInsn::KernelProcess { mfa, .. } => {
                            boot_primload_roots.insert(mfa.module.as_str().to_owned());
                        }
                        _ => {}
                    }
                }
            } else if let Some((ebin, file)) = ebin_member
                && file.ends_with(".app")
            {
                let app_res = parse_app_resource(&entry.bytes).map_err(|error| {
                    ShakeError::UnreadableApp {
                        archive: rt_label.to_owned(),
                        entry: entry.name.clone(),
                        detail: error.to_string(),
                    }
                })?;
                ebin_owners.insert(ebin.to_owned(), app_res.name.as_str().to_owned());
                runtime_apps.insert(app_res.name.as_str().to_owned(), app_res);
            }
        }
        // Modules are scanned once every descriptor is known, since archive
        // order says nothing about where an ebin's `.app` file appears.
        for entry in rt_entries.iter_mut() {
            if entry.is_dir {
                continue;
            }
            let Some((ebin, file)) = runtime_ebin_member(&entry.name) else {
                continue;
            };
            if module_stem(file).is_none() {
                continue;
            }
            let owner_app = runtime_ebin_owner(ebin, &ebin_owners);
            let sc = scan_beam_dependencies(&entry.bytes, Some(&owner_app)).map_err(|detail| {
                ShakeError::UnreadableBeam {
                    archive: rt_label.to_owned(),
                    entry: entry.name.clone(),
                    detail,
                }
            })?;
            entry.parsed_module_name = Some(sc.module_name.clone());
            if entry.compression == zip::CompressionMethod::Stored {
                stored_runtime_modules.push(sc.module_name.clone());
            }
            scanned_by_mod
                .entry(sc.module_name.clone())
                .or_default()
                .push(sc);
        }
    }

    // 2. Determine reachable OTP/Elixir application names so `-on_load` / NIF modules inside
    //    depended-on runtime apps (`crypto`, `asn1`, `public_key`, `ssl`, etc.) stay rooted while
    //    unrelated OTP apps (`megaco`, `wx`, `diameter`, `snmp`) are not dragged in!
    let mut reachable_apps: HashSet<String> = HashSet::new();
    let mut app_queue: VecDeque<String> = VecDeque::new();
    let enqueue_app = |name: &str, seen: &mut HashSet<String>, q: &mut VecDeque<String>| {
        if seen.insert(name.to_owned()) {
            q.push_back(name.to_owned());
        }
    };
    enqueue_app("kernel", &mut reachable_apps, &mut app_queue);
    enqueue_app("stdlib", &mut reachable_apps, &mut app_queue);
    if profile == RuntimeProfile::Elixir {
        enqueue_app("compiler", &mut reachable_apps, &mut app_queue);
        enqueue_app("elixir", &mut reachable_apps, &mut app_queue);
        enqueue_app("logger", &mut reachable_apps, &mut app_queue);
        enqueue_app("iex", &mut reachable_apps, &mut app_queue);
    }
    for app in roots.start_apps {
        enqueue_app(app, &mut reachable_apps, &mut app_queue);
    }
    for (idx, app) in apps.iter().enumerate() {
        enqueue_app(&app.name, &mut reachable_apps, &mut app_queue);
        if let Some(ref res) = bundled_apps_parsed[idx] {
            for dep in &res.applications {
                enqueue_app(dep.as_str(), &mut reachable_apps, &mut app_queue);
            }
            for inc in &res.included_applications {
                enqueue_app(inc.as_str(), &mut reachable_apps, &mut app_queue);
            }
        }
    }
    while let Some(cur_app) = app_queue.pop_front() {
        if let Some(res) = runtime_apps.get(&cur_app) {
            for dep in &res.applications {
                enqueue_app(dep.as_str(), &mut reachable_apps, &mut app_queue);
            }
            for inc in &res.included_applications {
                enqueue_app(inc.as_str(), &mut reachable_apps, &mut app_queue);
            }
        }
    }

    // Pre-index `-on_load` / NIF modules by owning application so newly reached runtime apps
    // inside the fixed-point loop seed their NIF/on_load hooks in `O(1)`.
    let mut on_load_by_app: HashMap<String, Vec<String>> = HashMap::new();
    for sc in scanned_by_mod.values().flatten() {
        if (sc.has_on_load || sc.loads_nif)
            && let Some(ref a) = sc.app_name
        {
            on_load_by_app
                .entry(a.clone())
                .or_default()
                .push(sc.module_name.clone());
        }
    }

    // 3. Seed reachability roots.
    let mut reachable: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let expand_reachable_runtime_app =
        |root_app: &str,
         rt_apps: &HashMap<String, erly_release::app_resource::App>,
         on_load_map: &HashMap<String, Vec<String>>,
         known: &ModuleScans,
         reach_apps: &mut HashSet<String>,
         reach_mods: &mut HashSet<String>,
         mod_q: &mut VecDeque<String>| {
            if !reach_apps.insert(root_app.to_owned()) {
                return;
            }
            let mut aq = VecDeque::new();
            aq.push_back(root_app.to_owned());
            while let Some(cur_app) = aq.pop_front() {
                if let Some(res) = rt_apps.get(&cur_app) {
                    if let Some(ref mc) = res.mod_callback {
                        seed_start_callback(mc, known, reach_mods, mod_q);
                    }
                    for dep in &res.applications {
                        if reach_apps.insert(dep.as_str().to_owned()) {
                            aq.push_back(dep.as_str().to_owned());
                        }
                    }
                    for inc in &res.included_applications {
                        if reach_apps.insert(inc.as_str().to_owned()) {
                            aq.push_back(inc.as_str().to_owned());
                        }
                    }
                }
                if let Some(mods) = on_load_map.get(&cur_app) {
                    for m in mods {
                        seed_module(m, known, reach_mods, mod_q);
                    }
                }
            }
        };

    for m in &boot_primload_roots {
        seed_module(m, &scanned_by_mod, &mut reachable, &mut queue);
    }
    // Emission keeps every `Stored` runtime module, so what those modules
    // reference must be kept too.
    for m in &stored_runtime_modules {
        seed_module(m, &scanned_by_mod, &mut reachable, &mut queue);
    }
    for &m in ALWAYS_KEEP_OTP_MODULES {
        seed_module(m, &scanned_by_mod, &mut reachable, &mut queue);
    }
    if profile == RuntimeProfile::Elixir {
        for &m in ALWAYS_KEEP_ELIXIR_MODULES {
            seed_module(m, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }

    if let Some(entry) = roots.entry_module {
        seed_module(entry, &scanned_by_mod, &mut reachable, &mut queue);
    }
    let mut any_explicit_app_root = roots.entry_module.is_some() || !keep_modules.is_empty();
    for parsed_opt in bundled_apps_parsed.iter().flatten() {
        if let Some(ref mc) = parsed_opt.mod_callback {
            any_explicit_app_root = true;
            seed_start_callback(mc, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }
    // If the bundle consists purely of library applications (no `{mod, ...}` callback anywhere)
    // and the user supplied no `keep_modules`, preserve every module the bundled archives carry
    // as a root, whether or not its descriptor lists it, so library-only `erl -eval` /
    // `elixir -e` bundles never lose their entrypoints.
    if !any_explicit_app_root {
        for m in &bundled_modules {
            seed_module(m, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }

    // Every reachable runtime application, included ones too, starts through
    // its callback with the callback's arguments, which can name modules.
    for app_name in &reachable_apps {
        if let Some(res) = runtime_apps.get(app_name)
            && let Some(ref mc) = res.mod_callback
        {
            seed_start_callback(mc, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }

    for sc in scanned_by_mod.values().flatten() {
        if keep_modules
            .iter()
            .any(|pat| matches_keep_pattern(pat, &sc.module_name))
        {
            seed_module(&sc.module_name, &scanned_by_mod, &mut reachable, &mut queue);
            continue;
        }
        if (sc.has_on_load || sc.loads_nif)
            && sc
                .app_name
                .as_deref()
                .is_none_or(|a| reachable_apps.contains(a))
        {
            seed_module(&sc.module_name, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }

    // Index candidate Elixir protocol implementation modules (`Elixir.<Proto>.<Impl>`).
    let elixir_candidates: Vec<String> = scanned_by_mod
        .keys()
        .filter(|m| m.starts_with("Elixir."))
        .cloned()
        .collect();

    // 4. Fixed-point closure over `ImpT` + `AtU8` + `LitT` atom references, transitive runtime
    //    applications (`application:ensure_all_started` / `code:priv_dir` + `-on_load`/NIF hooks),
    //    and Elixir protocols!
    loop {
        while let Some(cur_mod) = queue.pop_front() {
            let Some(scans) = scanned_by_mod.get(&cur_mod) else {
                continue;
            };
            for sc in scans {
                if let Some(ref owner_app) = sc.app_name {
                    expand_reachable_runtime_app(
                        owner_app,
                        &runtime_apps,
                        &on_load_by_app,
                        &scanned_by_mod,
                        &mut reachable_apps,
                        &mut reachable,
                        &mut queue,
                    );
                }
                for target in &sc.referenced_atoms {
                    if scanned_by_mod.contains_key(target) && reachable.insert(target.clone()) {
                        queue.push_back(target.clone());
                    }
                    if runtime_apps.contains_key(target) {
                        expand_reachable_runtime_app(
                            target,
                            &runtime_apps,
                            &on_load_by_app,
                            &scanned_by_mod,
                            &mut reachable_apps,
                            &mut reachable,
                            &mut queue,
                        );
                    }
                }
            }
        }

        let mut added_protocol_impl = false;
        for cand in &elixir_candidates {
            if reachable.contains(cand) {
                continue;
            }
            // Check every possible split `Elixir.<Proto>.<Impl>` (`cand` starts with `"Elixir."`).
            let rest = &cand["Elixir.".len()..];
            for (dot_pos, ch) in rest.char_indices() {
                if ch != '.' {
                    continue;
                }
                let proto_mod = format!("Elixir.{}", &rest[..dot_pos]);
                if !reachable.contains(&proto_mod) {
                    continue;
                }
                let impl_suffix = &rest[dot_pos + 1..];
                let impl_mod = format!("Elixir.{impl_suffix}");
                if ELIXIR_BUILTIN_PROTOCOL_IMPLS.contains(&impl_suffix)
                    || reachable.contains(&impl_mod)
                {
                    reachable.insert(cand.clone());
                    queue.push_back(cand.clone());
                    added_protocol_impl = true;
                    break;
                }
            }
        }
        if !added_protocol_impl {
            break;
        }
    }

    let retain_macro_dbgi =
        reachable.contains("elixir_compiler") || reachable.contains("Elixir.Mix");
    let mut total_modules_before = 0usize;
    let mut total_modules_after = 0usize;
    let mut total_chunks_stripped = 0usize;

    // 5. Rewrite bundled application archives (`ebin/*.beam`, `ebin/<app>.app`, `.dreamvm/index`).
    let mut shaken_apps = Vec::with_capacity(apps.len());
    for (app_idx, app) in apps.iter().enumerate() {
        let app_res_path = format!("ebin/{}.app", app.name);
        let mut app_mods_before = 0usize;
        let mut app_mods_after = 0usize;
        let mut surviving_mod_names: BTreeSet<String> = BTreeSet::new();
        let mut new_entries: Vec<(String, zip::CompressionMethod, Vec<u8>)> = Vec::new();
        let mut orig_app_entry: Option<(zip::CompressionMethod, Vec<u8>)> = None;

        for entry in &app_entries_vec[app_idx] {
            if entry.name == ".dreamvm/index" {
                continue;
            }
            if entry.name == app_res_path {
                orig_app_entry = Some((entry.compression, entry.bytes.clone()));
                continue;
            }
            if !entry.is_dir && crate::archive::is_module_path(&entry.name) {
                app_mods_before += 1;
                let mod_name = entry.parsed_module_name.as_deref().unwrap_or_else(|| {
                    Path::new(&entry.name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                });
                if !reachable.contains(mod_name) {
                    continue;
                }
                app_mods_after += 1;
                surviving_mod_names.insert(mod_name.to_owned());
                let payload = if mode == ShakeMode::Deep {
                    let (shaken_bytes, c_strip) =
                        shake_single_beam_deep(&entry.bytes, retain_macro_dbgi);
                    total_chunks_stripped += c_strip;
                    shaken_bytes
                } else {
                    entry.bytes.clone()
                };
                new_entries.push((entry.name.clone(), entry.compression, payload));
            } else if !entry.is_dir {
                new_entries.push((entry.name.clone(), entry.compression, entry.bytes.clone()));
            }
        }

        if let Some((app_comp, orig_app_bytes)) = orig_app_entry {
            let updated_app_bytes = if app_mods_after < app_mods_before
                && let Ok(mut parsed_app) = parse_app_resource(&orig_app_bytes)
            {
                parsed_app
                    .modules
                    .retain(|m| surviving_mod_names.contains(m.as_str()));
                render_rewritten_app(&app.name, &app_res_path, &parsed_app)?
            } else {
                orig_app_bytes
            };
            new_entries.push((app_res_path, app_comp, updated_app_bytes));
        }

        total_modules_before += app_mods_before;
        total_modules_after += app_mods_after;

        let zip_bytes = repack_application_zip(&app.name, &app.version, new_entries)?;
        shaken_apps.push(ShakenAppArchive {
            name: app.name.clone(),
            version: app.version.clone(),
            zip_bytes,
            modules_before: app_mods_before,
            modules_after: app_mods_after,
        });
    }

    // 6. Rewrite carried runtime archives (`otp.zip`, `elixir.zip`) when provided. Every member
    //    keeps its input compression method and every `Stored` BEAM is retained so the boot-set
    //    contract can still hold; configured archives are separately classified by
    //    `classify_otp_archive_policy` in the embedding build path.
    let mut rewrite_runtime = |label: &str,
                               entries_opt: Option<Vec<RawZipEntry>>|
     -> Result<Option<Vec<u8>>, ShakeError> {
        let Some(entries) = entries_opt else {
            return Ok(None);
        };
        let mut kept: Vec<RawZipEntry> = Vec::with_capacity(entries.len());
        let mut surviving_by_ebin: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut pending_app_files: Vec<(usize, String)> = Vec::new();

        for mut entry in entries {
            if entry.is_dir {
                kept.push(entry);
                continue;
            }
            let (ebin, file) = runtime_ebin_member(&entry.name)
                .map(|(ebin, file)| (ebin.to_owned(), file.to_owned()))
                .unwrap_or_default();
            if let Some(stem) = module_stem(&file) {
                total_modules_before += 1;
                let mod_name = entry.parsed_module_name.as_deref().unwrap_or(stem);
                // Retain every `Stored` BEAM member (e.g. `no_dot_erlang.boot` `primLoad`
                // modules): the boot-set contract needs them, and step 3 rooted them so their
                // references survive too. This retention is necessary but
                // not sufficient on its own; the embedding build path re-classifies the
                // configured archive separately (`classify_otp_archive_policy`).
                let is_stored_boot = entry.compression == zip::CompressionMethod::Stored;
                if !is_stored_boot && !reachable.contains(mod_name) {
                    continue;
                }
                total_modules_after += 1;
                surviving_by_ebin
                    .entry(ebin)
                    .or_default()
                    .insert(mod_name.to_owned());
                if mode == ShakeMode::Deep {
                    let (shaken_bytes, c_strip) =
                        shake_single_beam_deep(&entry.bytes, retain_macro_dbgi);
                    total_chunks_stripped += c_strip;
                    entry.bytes = shaken_bytes;
                }
                kept.push(entry);
            } else if file.ends_with(".app") {
                pending_app_files.push((kept.len(), ebin));
                kept.push(entry);
            } else {
                // Members outside an ebin directory and other non-module files (priv
                // sidecars, include files, ...) are retained unconditionally: shaking
                // prunes modules and rewrites descriptors, it does not delete payload files.
                kept.push(entry);
            }
        }

        let mut drop_indices: HashSet<usize> = HashSet::new();
        for (idx, ebin) in pending_app_files {
            let entry_name = kept[idx].name.clone();
            let owner_app = runtime_ebin_owner(&ebin, &ebin_owners);
            if !reachable_apps.contains(&owner_app) && !surviving_by_ebin.contains_key(&ebin) {
                drop_indices.insert(idx);
                continue;
            }
            if let Ok(mut parsed_app) = parse_app_resource(&kept[idx].bytes) {
                let empty = BTreeSet::new();
                let surv = surviving_by_ebin.get(&ebin).unwrap_or(&empty);
                let prev_len = parsed_app.modules.len();
                parsed_app.modules.retain(|m| surv.contains(m.as_str()));
                if parsed_app.modules.len() < prev_len {
                    kept[idx].bytes = render_rewritten_app(label, &entry_name, &parsed_app)?;
                }
            }
        }
        if !drop_indices.is_empty() {
            let mut cur_idx = 0usize;
            kept.retain(|_| {
                let keep_entry = !drop_indices.contains(&cur_idx);
                cur_idx += 1;
                keep_entry
            });
        }

        repack_runtime_zip(label, &kept).map(Some)
    };

    let otp_zip_bytes = rewrite_runtime("otp.zip", otp_entries)?;
    let elixir_zip_bytes = rewrite_runtime("elixir.zip", elixir_entries)?;

    let mut bytes_after: u64 = shaken_apps.iter().map(|a| a.zip_bytes.len() as u64).sum();
    if let Some(ref b) = otp_zip_bytes {
        bytes_after += b.len() as u64;
    }
    if let Some(ref b) = elixir_zip_bytes {
        bytes_after += b.len() as u64;
    }

    Ok(TreeShakeReport {
        apps: shaken_apps,
        otp_zip_bytes,
        elixir_zip_bytes,
        modules_before: total_modules_before,
        modules_after: total_modules_after,
        modules_pruned: total_modules_before.saturating_sub(total_modules_after),
        chunks_stripped: total_chunks_stripped,
        bytes_before,
        bytes_after,
        bytes_saved: bytes_before.saturating_sub(bytes_after),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_of(entries: &[(&str, usize)]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut out);
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, len) in entries {
                writer.start_file(*name, options).unwrap();
                writer.write_all(&vec![0_u8; *len]).unwrap();
            }
            writer.finish().unwrap();
        }
        out.into_inner()
    }

    fn refusal(result: Result<Vec<RawZipEntry>, ShakeError>) -> String {
        match result {
            Err(ShakeError::ArchiveRead { detail, .. }) => detail,
            other => panic!(
                "expected an archive read refusal, got {:?}",
                other.map(|e| e.len())
            ),
        }
    }

    /// A highly compressible entry is refused on its declared size before any body is read,
    /// and the aggregate budget stops an archive of individually admissible entries.
    #[test]
    fn zip_intake_applies_entry_and_aggregate_budgets_before_retaining_bodies() {
        let bytes = zip_of(&[("a.beam", 64), ("b.beam", 200), ("c.beam", 64)]);

        let detail = refusal(read_zip_entries("t.zip", &bytes, 100, 10_000, None));
        assert!(
            detail.contains("\"b.beam\"") && detail.contains("limit 100"),
            "{detail}"
        );

        let detail = refusal(read_zip_entries("t.zip", &bytes, 1_000, 300, None));
        assert!(detail.contains("total uncompressed byte limit"), "{detail}");

        let entries =
            read_zip_entries("t.zip", &bytes, 1_000, 328, None).expect("exactly at budget");
        assert_eq!(entries.len(), 3);
    }

    /// A body is never inflated past the entry cap or the aggregate budget left, even when
    /// its header understates its size.
    #[test]
    fn bounded_reads_stop_one_byte_past_the_cap() {
        struct Endless(u64);
        impl Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0 += buf.len() as u64;
                buf.fill(0);
                Ok(buf.len())
            }
        }
        let mut reader = Endless(0);
        let bytes = read_capped(&mut reader, 10).unwrap();
        assert_eq!(bytes.len(), 11);
        assert!(reader.0 < 8 * 1024, "consumed {} bytes", reader.0);
    }

    /// An entry larger than the aggregate budget left is refused before its body is read.
    #[test]
    fn an_entry_beyond_the_remaining_aggregate_budget_is_refused_up_front() {
        let bytes = zip_of(&[("a.beam", 100), ("b.beam", 1_000_000)]);
        let detail = refusal(read_zip_entries("t.zip", &bytes, 10_000_000, 200, None));
        assert!(detail.contains("total uncompressed byte limit"), "{detail}");
    }

    /// A bundled application's `.app` descriptor is held to the descriptor cap before parsing,
    /// while other entries keep the generic cap.
    #[test]
    fn an_oversized_application_descriptor_is_refused_before_parsing() {
        let too_big = MAX_APP_RESOURCE_BYTES + 1;
        let bytes = zip_of(&[("ebin/x.app", too_big), ("priv/data.bin", too_big)]);
        let error = read_zip_entries("x", &bytes, 10_000_000, 100_000_000, Some("ebin/x.app"))
            .expect_err("descriptor over the cap");
        assert!(
            matches!(&error, ShakeError::UnreadableApp { entry, .. } if entry == "ebin/x.app"),
            "{error}"
        );
        let bytes = zip_of(&[("priv/data.bin", too_big)]);
        read_zip_entries("x", &bytes, 10_000_000, 100_000_000, Some("ebin/x.app"))
            .expect("non-descriptor entries keep the generic cap");
    }
}
