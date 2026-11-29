//! Whole-program `.beam` reachability and chunk/literal tree-shaking (`--shake=modules|deep`).
//!
//! - [`ShakeMode::Modules`]: builds a conservative whole-program reachability graph across
//!   bundled application archives and optional carried OTP/Elixir runtime archives. Preserves
//!   `.app` `{mod, {M, _}}` start callbacks, `no_dot_erlang.boot` `primLoad` modules,
//!   [`ShakeRoots`] (the entry module, start applications, and `keep_modules` patterns),
//!   `-on_load` and NIF modules in reachable applications, Elixir
//!   consolidated protocol implementations, and full `ImpT` + `AtU8` + `LitT` atom-reference
//!   closure (`apply(Mod, Fun, Args)` with any compile-time atom literal in `AtU8` or `LitT` is
//!   100% preserved).
//! - [`ShakeMode::Deep`]: everything in [`ShakeMode::Modules`] plus stripping non-runtime debug
//!   and documentation chunks (`Abst`, `Docs`, `ExDc`, and Erlang / non-macro `Dbgi`) and
//!   compacting unreferenced `LitT` literals while verifying every rewritten `FOR1...BEAM` IFF
//!   container through both [`ParsedBeam::parse_executable`] and [`load_beam_module`]. Elixir
//!   macro `Dbgi` is additionally retained when the reachable set contains `elixir_compiler` or
//!   `Elixir.Mix` and the module itself defines a macro; when neither gate name is reachable,
//!   every `Dbgi` chunk is stripped.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, RuntimeProfile, validate_application_archive,
};
use dreamvm_core_word::AtomTable;
use erly_beam::disasm::{Operand, disassemble};
use erly_beam::{Chunk, DebugInfo, ParsedBeam, encode_chunks};
use erly_etf::Term;
use erly_release::app_resource::{
    from_source_bytes as parse_app_resource, render as render_app_resource,
};
use erly_release::boot_script::{Instruction as BootInsn, parse_bytes as parse_boot_bytes};
use erly_syntax::elixir_dbgi::{DefinitionKind, parse_module as parse_elixir_dbgi};
use flate2::Compression;
use flate2::read::{MultiGzDecoder, ZlibDecoder};
use flate2::write::ZlibEncoder;
use sha2::{Digest, Sha256};

/// Tree-shaking depth selected for `dreamvm build --shake`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShakeMode {
    /// Prune unreachable `.beam` modules across bundled archives using conservative atom closure.
    Modules,
    /// Prune unreachable `.beam` modules AND strip debug/doc chunks + unreferenced `LitT` literals.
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
    /// Number of unreferenced `LitT` literal entries pruned/compacted in `Deep` mode.
    pub literals_pruned: usize,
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

#[derive(Clone, Debug)]
struct RawZipEntry {
    name: String,
    compression: zip::CompressionMethod,
    mode: u32,
    bytes: Vec<u8>,
}

fn read_zip_entries(label: &str, zip_bytes: &[u8]) -> Result<Vec<RawZipEntry>, ShakeError> {
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(|e| ShakeError::ArchiveRead {
            archive: label.to_owned(),
            detail: e.to_string(),
        })?;
    let mut out = Vec::with_capacity(archive.len());
    for idx in 0..archive.len() {
        let mut file = archive.by_index(idx).map_err(|e| ShakeError::ArchiveRead {
            archive: label.to_owned(),
            detail: e.to_string(),
        })?;
        let name = file.name().to_owned();
        let compression = file.compression();
        let mode = file.unix_mode().unwrap_or(APPLICATION_FILE_MODE);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| ShakeError::ArchiveRead {
                archive: label.to_owned(),
                detail: e.to_string(),
            })?;
        out.push(RawZipEntry {
            name,
            compression,
            mode,
            bytes,
        });
    }
    Ok(out)
}

fn maybe_gunzip_beam(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.starts_with(b"\x1f\x8b") {
        let mut out = Vec::new();
        MultiGzDecoder::new(raw).read_to_end(&mut out).ok()?;
        Some(out)
    } else {
        None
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
        _ => {}
    }
}

fn scan_beam_dependencies(raw_bytes: &[u8], app_name: Option<&str>) -> Option<ScannedBeam> {
    let gunzipped = maybe_gunzip_beam(raw_bytes);
    let iff = gunzipped.as_deref().unwrap_or(raw_bytes);
    let parsed = ParsedBeam::parse(iff).ok()?;
    let module_name = parsed.atoms().first()?.as_str().to_owned();

    let mut atom_refs: HashSet<String> = HashSet::new();
    for a in parsed.atoms() {
        atom_refs.insert(a.as_str().to_owned());
    }
    let mut loads_nif = false;
    if let Ok(imports) = parsed.imports() {
        for imp in imports {
            if imp.module.as_str() == "erlang" && imp.name.as_str() == "load_nif" && imp.arity == 2
            {
                loads_nif = true;
            }
            atom_refs.insert(imp.module.as_str().to_owned());
        }
    }
    if let Some(Ok(lits)) = parsed.literals() {
        for lit in &lits {
            collect_term_atoms(lit, &mut atom_refs);
        }
    }
    let has_on_load = parsed.chunk(b"OnLd").is_some()
        || parsed
            .attributes()
            .and_then(Result::ok)
            .is_some_and(|attrs| match &attrs {
                Term::Map(pairs) => pairs
                    .iter()
                    .any(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == "on_load")),
                Term::List { elements, .. } => elements.iter().any(|it| {
                    matches!(
                        it,
                        Term::Tuple(kv) if kv.len() == 2 && matches!(&kv[0], Term::Atom(a) if a.as_str() == "on_load")
                    )
                }),
                _ => false,
            });

    atom_refs.remove(&module_name);
    let mut referenced_atoms: Vec<String> = atom_refs.into_iter().collect();
    referenced_atoms.sort();
    Some(ScannedBeam {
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

fn runtime_entry_app_name(entry_name: &str) -> Option<String> {
    // Matches `lib/<app>-<vsn>/ebin/...` or `lib/<app>/ebin/...`.
    let rest = entry_name.strip_prefix("lib/")?;
    let (dir_seg, tail) = rest.split_once('/')?;
    if !tail.starts_with("ebin/") {
        return None;
    }
    let app = match dir_seg.rsplit_once('-') {
        Some((prefix, vsn))
            if !prefix.is_empty() && vsn.bytes().next().is_some_and(|b| b.is_ascii_digit()) =>
        {
            prefix
        }
        _ => dir_seg,
    };
    Some(app.to_owned())
}

fn collect_operand_literals(op: &Operand, used: &mut HashSet<u32>) {
    match op {
        Operand::Literal { index, .. } => {
            used.insert(index.get());
        }
        Operand::List(items) => {
            for item in items {
                collect_operand_literals(item, used);
            }
        }
        Operand::TypedReg { reg, .. } => collect_operand_literals(reg, used),
        _ => {}
    }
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

/// Rewrites `LitT` raw payload (`[u32 uncompressed_len BE][zlib stream]`) by truncating trailing
/// unreferenced entries and replacing interior unreferenced entries (`> 2` bytes) with `NIL_EXT`
/// (`[131, 106]`) so all referenced `0`-based `LitT` indices remain invariant.
fn compact_litt_payload(
    raw_litt: &[u8],
    used_indices: &HashSet<u32>,
) -> Option<(Option<Vec<u8>>, usize)> {
    if raw_litt.len() < 4 {
        return None;
    }
    let declared_uncompressed =
        u32::from_be_bytes([raw_litt[0], raw_litt[1], raw_litt[2], raw_litt[3]]) as usize;
    if !(4..=128 * 1024 * 1024).contains(&declared_uncompressed) {
        return None;
    }
    let mut uncompressed = Vec::with_capacity(declared_uncompressed.min(64 * 1024));
    ZlibDecoder::new(&raw_litt[4..])
        .read_to_end(&mut uncompressed)
        .ok()?;
    if uncompressed.len() != declared_uncompressed || uncompressed.len() < 4 {
        return None;
    }
    let count = u32::from_be_bytes([
        uncompressed[0],
        uncompressed[1],
        uncompressed[2],
        uncompressed[3],
    ]) as usize;

    let mut pos = 4usize;
    let mut entries: Vec<&[u8]> = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        if pos + 4 > uncompressed.len() {
            return None;
        }
        let elen = u32::from_be_bytes([
            uncompressed[pos],
            uncompressed[pos + 1],
            uncompressed[pos + 2],
            uncompressed[pos + 3],
        ]) as usize;
        pos += 4;
        if pos + elen > uncompressed.len() {
            return None;
        }
        entries.push(&uncompressed[pos..pos + elen]);
        pos += elen;
    }
    if pos != uncompressed.len() {
        return None;
    }

    if used_indices.is_empty() {
        return if count > 0 { Some((None, count)) } else { None };
    }

    let max_used = *used_indices.iter().max()? as usize;
    if max_used >= count {
        return None;
    }
    let new_count = max_used + 1;
    let mut pruned = count.saturating_sub(new_count);
    const NIL_ETF: &[u8] = &[131, 106];

    let mut rebuilt_uncompressed = Vec::with_capacity(uncompressed.len());
    rebuilt_uncompressed.extend_from_slice(&(new_count as u32).to_be_bytes());
    for (idx, &orig) in entries.iter().take(new_count).enumerate() {
        let replacement = if used_indices.contains(&(idx as u32)) {
            orig
        } else {
            if orig != NIL_ETF {
                pruned += 1;
            }
            NIL_ETF
        };
        rebuilt_uncompressed.extend_from_slice(&(replacement.len() as u32).to_be_bytes());
        rebuilt_uncompressed.extend_from_slice(replacement);
    }

    if pruned == 0 || rebuilt_uncompressed.len() >= uncompressed.len() {
        return None;
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&rebuilt_uncompressed).ok()?;
    let compressed = encoder.finish().ok()?;

    let mut new_litt = Vec::with_capacity(4 + compressed.len());
    new_litt.extend_from_slice(&(rebuilt_uncompressed.len() as u32).to_be_bytes());
    new_litt.extend_from_slice(&compressed);
    if new_litt.len() >= raw_litt.len() {
        return None;
    }
    Some((Some(new_litt), pruned))
}

/// Applies `ShakeMode::Deep` chunk stripping and `LitT` compaction to a single `.beam` payload,
/// verifying the rewritten `FOR1...BEAM` IFF container via both [`ParsedBeam::parse_executable`]
/// and [`load_beam_module`].
///
/// Returns `(rewritten_iff_bytes, chunks_stripped, literals_pruned)`. Falls back to the original
/// bytes if parsing or post-rewrite verification rejects the transformation.
#[must_use]
pub fn shake_single_beam_deep(
    raw_bytes: &[u8],
    retain_elixir_macro_dbgi: bool,
) -> (Vec<u8>, usize, usize) {
    let gunzipped = maybe_gunzip_beam(raw_bytes);
    let iff = gunzipped.as_deref().unwrap_or(raw_bytes);
    let Ok(parsed) = ParsedBeam::parse(iff) else {
        return (raw_bytes.to_vec(), 0, 0);
    };

    let can_prune_litt = parsed.chunk(b"Recs").is_none() && parsed.chunk(b"DbgB").is_none();
    let used_lits: Option<HashSet<u32>> = if can_prune_litt && parsed.chunk(b"LitT").is_some() {
        disassemble(&parsed).ok().map(|dis| {
            let mut set = HashSet::new();
            for func in &dis.functions {
                for insn in &func.instructions {
                    for op in &insn.args {
                        collect_operand_literals(op, &mut set);
                    }
                }
            }
            set
        })
    } else {
        None
    };

    let has_elixir_macros = retain_elixir_macro_dbgi && parsed_beam_defines_elixir_macros(&parsed);
    let orig_chunks = parsed.to_chunks();
    let mut new_chunks: Vec<Chunk> = Vec::with_capacity(orig_chunks.len());
    let mut chunks_stripped = 0usize;
    let mut literals_pruned = 0usize;

    for chunk in orig_chunks {
        match &chunk.id {
            b"Abst" | b"Docs" | b"ExDc" => {
                chunks_stripped += 1;
            }
            b"Dbgi" => {
                if has_elixir_macros {
                    new_chunks.push(chunk);
                } else {
                    chunks_stripped += 1;
                }
            }
            b"LitT" => {
                if let Some(ref used) = used_lits
                    && let Some((maybe_new_data, n_pruned)) =
                        compact_litt_payload(&chunk.data, used)
                {
                    literals_pruned += n_pruned;
                    if let Some(data) = maybe_new_data {
                        new_chunks.push(Chunk { id: *b"LitT", data });
                    }
                } else {
                    new_chunks.push(chunk);
                }
            }
            _ => new_chunks.push(chunk),
        }
    }

    if chunks_stripped == 0 && literals_pruned == 0 {
        return (iff.to_vec(), 0, 0);
    }

    let Ok(encoded) = encode_chunks(&new_chunks) else {
        return (iff.to_vec(), 0, 0);
    };
    if ParsedBeam::parse_executable(&encoded).is_err() {
        return (iff.to_vec(), 0, 0);
    }
    let verify_atoms = AtomTable::new();
    if load_beam_module(&encoded, &verify_atoms).is_err() {
        return (iff.to_vec(), 0, 0);
    }
    (encoded, chunks_stripped, literals_pruned)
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

/// Runs conservative whole-program `.beam` reachability (`Modules`) and optional chunk/`LitT`
/// stripping (`Deep`) across `apps` and optional carried `otp_zip` / `elixir_zip` archives.
///
/// # Errors
///
/// Returns [`ShakeError`] if an input archive cannot be read or a rewritten archive fails
/// deterministic ZIP re-packing / validation.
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
        app_entries_vec.push(read_zip_entries(&app.name, &app.zip_bytes)?);
    }
    let otp_entries = match otp_zip {
        Some(b) => Some(read_zip_entries("otp.zip", b)?),
        None => None,
    };
    let elixir_entries = match elixir_zip {
        Some(b) => Some(read_zip_entries("elixir.zip", b)?),
        None => None,
    };

    // 1. Index all `.beam` modules, `.app` manifests, and `.boot` `primLoad` roots across the universe.
    let mut scanned_by_mod: HashMap<String, ScannedBeam> = HashMap::new();
    let mut runtime_apps: HashMap<String, erly_release::app_resource::App> = HashMap::new();
    let mut bundled_apps_parsed: Vec<Option<erly_release::app_resource::App>> =
        Vec::with_capacity(apps.len());
    let mut boot_primload_roots: BTreeSet<String> = BTreeSet::new();

    for (app_idx, app) in apps.iter().enumerate() {
        let app_res_path = format!("ebin/{}.app", app.name);
        let mut parsed_app = None;
        for entry in &app_entries_vec[app_idx] {
            if entry.name == app_res_path {
                parsed_app = parse_app_resource(&entry.bytes).ok();
            } else if entry.name.starts_with("ebin/")
                && Path::new(&entry.name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("beam"))
                && let Some(sc) = scan_beam_dependencies(&entry.bytes, Some(&app.name))
            {
                scanned_by_mod.insert(sc.module_name.clone(), sc);
            }
        }
        bundled_apps_parsed.push(parsed_app);
    }

    for rt_entries in [otp_entries.as_deref(), elixir_entries.as_deref()]
        .into_iter()
        .flatten()
    {
        for entry in rt_entries {
            let ext = Path::new(&entry.name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if ext.eq_ignore_ascii_case("boot") {
                if let Ok(boot) = parse_boot_bytes(&entry.bytes) {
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
                }
            } else if ext.eq_ignore_ascii_case("app") {
                if let Ok(app_res) = parse_app_resource(&entry.bytes) {
                    runtime_apps.insert(app_res.name.as_str().to_owned(), app_res);
                }
            } else if ext.eq_ignore_ascii_case("beam") {
                let owner_app = runtime_entry_app_name(&entry.name);
                if let Some(sc) = scan_beam_dependencies(&entry.bytes, owner_app.as_deref()) {
                    scanned_by_mod.entry(sc.module_name.clone()).or_insert(sc);
                }
            }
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
    for sc in scanned_by_mod.values() {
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
    let seed_mod = |m: &str,
                    known: &HashMap<String, ScannedBeam>,
                    reach: &mut HashSet<String>,
                    q: &mut VecDeque<String>| {
        if known.contains_key(m) && reach.insert(m.to_owned()) {
            q.push_back(m.to_owned());
        }
    };
    let expand_reachable_runtime_app =
        |root_app: &str,
         rt_apps: &HashMap<String, erly_release::app_resource::App>,
         on_load_map: &HashMap<String, Vec<String>>,
         known: &HashMap<String, ScannedBeam>,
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
                        seed_mod(mc.module.as_str(), known, reach_mods, mod_q);
                        let mut arg_atoms = HashSet::new();
                        collect_term_atoms(&mc.args, &mut arg_atoms);
                        for a in arg_atoms {
                            seed_mod(&a, known, reach_mods, mod_q);
                        }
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
                        seed_mod(m, known, reach_mods, mod_q);
                    }
                }
            }
        };

    for m in &boot_primload_roots {
        seed_mod(m, &scanned_by_mod, &mut reachable, &mut queue);
    }
    for &m in ALWAYS_KEEP_OTP_MODULES {
        seed_mod(m, &scanned_by_mod, &mut reachable, &mut queue);
    }
    if profile == RuntimeProfile::Elixir {
        for &m in ALWAYS_KEEP_ELIXIR_MODULES {
            seed_mod(m, &scanned_by_mod, &mut reachable, &mut queue);
        }
    }

    if let Some(entry) = roots.entry_module {
        seed_mod(entry, &scanned_by_mod, &mut reachable, &mut queue);
    }
    let mut any_explicit_app_root = !keep_modules.is_empty();
    for parsed_opt in bundled_apps_parsed.iter().flatten() {
        if let Some(ref mc) = parsed_opt.mod_callback {
            any_explicit_app_root = true;
            seed_mod(
                mc.module.as_str(),
                &scanned_by_mod,
                &mut reachable,
                &mut queue,
            );
            let mut arg_atoms = HashSet::new();
            collect_term_atoms(&mc.args, &mut arg_atoms);
            for a in arg_atoms {
                seed_mod(&a, &scanned_by_mod, &mut reachable, &mut queue);
            }
        }
    }
    // If the bundle consists purely of library applications (no `{mod, ...}` callback anywhere)
    // and the user supplied no `keep_modules`, preserve all bundled application modules as roots
    // so library-only `erl -eval` / `elixir -e` bundles never lose their entrypoints.
    if !any_explicit_app_root {
        for parsed_opt in bundled_apps_parsed.iter().flatten() {
            for m in &parsed_opt.modules {
                seed_mod(m.as_str(), &scanned_by_mod, &mut reachable, &mut queue);
            }
        }
    }

    // Every reachable runtime application, included ones too, starts through
    // its callback with the callback's arguments, which can name modules.
    for app_name in &reachable_apps {
        if let Some(res) = runtime_apps.get(app_name)
            && let Some(ref mc) = res.mod_callback
        {
            seed_mod(
                mc.module.as_str(),
                &scanned_by_mod,
                &mut reachable,
                &mut queue,
            );
            let mut arg_atoms = HashSet::new();
            collect_term_atoms(&mc.args, &mut arg_atoms);
            for a in arg_atoms {
                seed_mod(&a, &scanned_by_mod, &mut reachable, &mut queue);
            }
        }
    }

    for sc in scanned_by_mod.values() {
        if keep_modules
            .iter()
            .any(|pat| matches_keep_pattern(pat, &sc.module_name))
        {
            seed_mod(&sc.module_name, &scanned_by_mod, &mut reachable, &mut queue);
            continue;
        }
        if (sc.has_on_load || sc.loads_nif)
            && sc
                .app_name
                .as_deref()
                .is_none_or(|a| reachable_apps.contains(a))
        {
            seed_mod(&sc.module_name, &scanned_by_mod, &mut reachable, &mut queue);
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
            let Some(sc) = scanned_by_mod.get(&cur_mod) else {
                continue;
            };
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
    let mut total_literals_pruned = 0usize;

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
            if entry.name.starts_with("ebin/")
                && Path::new(&entry.name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("beam"))
            {
                app_mods_before += 1;
                let stem = Path::new(&entry.name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if !reachable.contains(stem) {
                    continue;
                }
                app_mods_after += 1;
                surviving_mod_names.insert(stem.to_owned());
                let payload = if mode == ShakeMode::Deep {
                    let (shaken_bytes, c_strip, l_prune) =
                        shake_single_beam_deep(&entry.bytes, retain_macro_dbgi);
                    total_chunks_stripped += c_strip;
                    total_literals_pruned += l_prune;
                    shaken_bytes
                } else {
                    entry.bytes.clone()
                };
                new_entries.push((entry.name.clone(), entry.compression, payload));
            } else {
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
                render_app_resource(&parsed_app).into_bytes()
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
        let mut rt_surviving_by_app: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut pending_app_files: Vec<(usize, String)> = Vec::new();

        for mut entry in entries {
            let ext = Path::new(&entry.name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if ext.eq_ignore_ascii_case("beam") {
                total_modules_before += 1;
                let stem = Path::new(&entry.name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                // Retain every `Stored` BEAM member (e.g. `no_dot_erlang.boot` `primLoad`
                // modules): the boot-set contract needs them. This retention is necessary but
                // not sufficient on its own; the embedding build path re-classifies the
                // configured archive separately (`classify_otp_archive_policy`).
                let is_stored_boot = entry.compression == zip::CompressionMethod::Stored;
                if !is_stored_boot && !reachable.contains(stem) {
                    continue;
                }
                total_modules_after += 1;
                if let Some(owner_app) = runtime_entry_app_name(&entry.name) {
                    rt_surviving_by_app
                        .entry(owner_app)
                        .or_default()
                        .insert(stem.to_owned());
                }
                if mode == ShakeMode::Deep {
                    let (shaken_bytes, c_strip, l_prune) =
                        shake_single_beam_deep(&entry.bytes, retain_macro_dbgi);
                    total_chunks_stripped += c_strip;
                    total_literals_pruned += l_prune;
                    entry.bytes = shaken_bytes;
                }
                kept.push(entry);
            } else if ext.eq_ignore_ascii_case("app") {
                if let Some(owner_app) = runtime_entry_app_name(&entry.name) {
                    let idx = kept.len();
                    kept.push(entry);
                    pending_app_files.push((idx, owner_app));
                } else {
                    kept.push(entry);
                }
            } else {
                // Non-`.beam`/non-`.app` members (priv sidecars, include files, ...) are
                // retained unconditionally: shaking prunes modules and rewrites descriptors,
                // it does not delete unrelated payload files.
                kept.push(entry);
            }
        }

        let mut drop_indices: HashSet<usize> = HashSet::new();
        for (idx, owner_app) in pending_app_files {
            if !reachable_apps.contains(&owner_app) && !rt_surviving_by_app.contains_key(&owner_app)
            {
                drop_indices.insert(idx);
                continue;
            }
            if let Ok(mut parsed_app) = parse_app_resource(&kept[idx].bytes) {
                let empty = BTreeSet::new();
                let surv = rt_surviving_by_app.get(&owner_app).unwrap_or(&empty);
                let prev_len = parsed_app.modules.len();
                parsed_app.modules.retain(|m| surv.contains(m.as_str()));
                if parsed_app.modules.len() < prev_len {
                    kept[idx].bytes = render_app_resource(&parsed_app).into_bytes();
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
        literals_pruned: total_literals_pruned,
        bytes_before,
        bytes_after,
        bytes_saved: bytes_before.saturating_sub(bytes_after),
    })
}
