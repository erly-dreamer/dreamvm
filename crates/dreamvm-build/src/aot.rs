//! Build-time `.text` AOT `.o` object emission and `aot_modules.rs` codegen (`#![forbid(unsafe_code)]`).
//!
//! Compiles eligible application and hot OTP/Elixir core `.beam` modules in a
//! [`RuntimeBundle`] against a deterministic [`FrozenAtomBase`] using either:
//! - [`AotBuildMode::OpenWorld`] (`--codegen aot` / `--codegen aot-only`): per-module
//!   relocatable `.o` compilation preserving `ExportIC` epoch hot-code reload, or
//! - [`AotBuildMode::ClosedWorld`] (`--codegen aot-closed`): whole-bundle direct
//!   `Linkage::Import` `call rel32` cross-module calls plus `<= 8`-instruction pure
//!   cross-module leaf SSA inlining.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeModule, CodePath, EmbeddedFileType, RuntimeBundle, RuntimeProfile};
use dreamvm_core_jit::{
    AotArchitecture, AotModuleMeta, AotTargetTriple, ClosedWorldAotContext, JitCompileError,
    compile_module_aot_object, compile_module_aot_object_with_world,
};
use dreamvm_core_word::{AtomTable, FrozenAtomBase, scan_beam_iff_atoms};

/// Build-time AOT compilation mode corresponding to `dreamvm.toml` `[build] codegen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AotBuildMode {
    /// Open-world `.text` AOT (`--codegen aot` and `--codegen aot-only`), preserving hot-code reload.
    OpenWorld,
    /// Closed-world `.text` AOT (`--codegen aot-closed`), emitting linker-resolved cross-module
    /// `call rel32` relocations and inlining `<= 8`-instruction pure leaf callees.
    ClosedWorld,
}

/// Failure modes during build-time AOT `.o` compilation.
#[derive(Debug, thiserror::Error)]
pub enum AotBuildError {
    /// Target triple string is invalid or unsupported for `.text` AOT (`x86_64` / `aarch64` required).
    #[error("unsupported AOT target triple {triple:?}: {detail}")]
    UnsupportedTarget {
        /// Requested target triple.
        triple: String,
        /// Diagnostic detail.
        detail: String,
    },
    /// Reading a bundled `.beam` entry from an application archive failed.
    #[error("failed to read bundled application module {path}: {detail}")]
    BundleRead {
        /// Archive-relative `.beam` path.
        path: String,
        /// Diagnostic detail.
        detail: String,
    },
    /// Scanning or building a deterministic `FrozenAtomBase` for `--no-snapshot` AOT failed.
    #[error("failed to build AOT frozen atom base: {0}")]
    FrozenAtoms(String),
    /// Lowering an admitted module into a relocatable `.o` object failed unexpectedly.
    #[error("failed to compile AOT object for module {module}: {source}")]
    Codegen {
        /// Erlang/Elixir module name.
        module: String,
        /// Underlying Cranelift/object compiler error.
        #[source]
        source: JitCompileError,
    },
}

/// One relocatable `.o` object file and its symbol manifest ready to be linked into an assembled binary.
#[derive(Clone, Debug)]
pub struct AotObjectArtifact {
    /// Deterministic ASCII stem (`<sanitized_module>_<sha256_prefix>`, matching
    /// `.dreamvm/aot/<stem>.o`). Sanitization folds every non-alphanumeric name character to `_`
    /// and only the first 8 SHA-256 bytes are kept, so distinct modules are not guaranteed
    /// unique stems.
    pub stem: String,
    /// Relocatable ELF/Mach-O/COFF `.o` bytes.
    pub object_bytes: Vec<u8>,
    /// Exported symbol manifest and `.beam` SHA-256 identity.
    pub meta: AotModuleMeta,
}

/// A bundled module that DREAM's loader rejected during AOT compilation.
#[derive(Clone, Debug)]
pub struct AotLoadFailure {
    /// Module name (the `.beam` file stem).
    pub module: String,
    /// The loader's diagnostic.
    pub reason: String,
}

/// Summary and artifacts produced by [`compile_bundle_aot_objects`].
#[derive(Clone, Debug, Default)]
pub struct AotBundleReport {
    /// Compiled `.o` artifacts in deterministic module order.
    pub objects: Vec<AotObjectArtifact>,
    /// Modules skipped because one or more atoms were outside `frozen_atoms`.
    pub skipped_unfrozen: usize,
    /// Modules skipped because no function fits `JIT_FUNC_INSN_LIMIT` or they carry debug
    /// line breakpoints. These still run, through the interpreter.
    pub skipped_not_admitted: usize,
    /// Modules DREAM's loader rejected, so they could not be compiled (and cannot run).
    pub load_failures: Vec<AotLoadFailure>,
    /// Exported `CallConv::Tail` callees indexed in closed-world mode (`0` in `OpenWorld`).
    pub closed_callees: usize,
    /// Exported `<= 8`-instruction pure leaf callees eligible for cross-module SSA inlining (`0` in `OpenWorld`).
    pub inlined_leaves: usize,
}

/// Hot OTP & Elixir core runtime modules compiled into `.text` alongside bundled application modules.
const HOT_AOT_RUNTIME_MODULES: &[&str] = &[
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
    "string",
    "io_lib",
    "gen",
    "gen_server",
    "proc_lib",
    "supervisor",
    "Elixir.Kernel",
    "Elixir.Enum",
    "Elixir.List",
    "Elixir.Map",
    "Elixir.Keyword",
    "Elixir.Access",
    "Elixir.Range",
    "Elixir.Tuple",
    "Elixir.String.Chars",
];

/// Parses and validates a Rust target triple for `.text` AOT (`x86_64` or `aarch64`).
///
/// Returns `Ok(None)` when the target architecture does not support native Cranelift AOT
/// (so callers can fall back cleanly to interpreter-only execution), or `Ok(Some(triple))`
/// when `x86_64` or `aarch64` is selected.
///
/// # Errors
///
/// Returns [`AotBuildError::UnsupportedTarget`] if `rust_target` cannot be parsed as a valid triple.
pub fn parse_aot_target_triple(
    rust_target: &str,
) -> Result<Option<AotTargetTriple>, AotBuildError> {
    let triple =
        AotTargetTriple::from_str(rust_target).map_err(|e| AotBuildError::UnsupportedTarget {
            triple: rust_target.to_owned(),
            detail: e.to_string(),
        })?;
    let supported = matches!(
        triple.architecture,
        AotArchitecture::X86_64 | AotArchitecture::Aarch64(_)
    );
    Ok(supported.then_some(triple))
}

fn collect_bundle_aot_candidates(
    bundle: &RuntimeBundle,
) -> Result<Vec<(String, Vec<u8>, bool)>, AotBuildError> {
    let mut code_path = CodePath::new();
    bundle.install(&mut code_path);

    let mut raw_candidates: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let mut seen_stems: HashSet<String> = HashSet::new();

    for app in bundle.applications().applications() {
        let ebin = app.ebin_dir();
        let Some(mut entries) = code_path.embedded_list_dir(&ebin) else {
            continue;
        };
        entries.sort();
        for entry in entries {
            if !crate::archive::is_module_path(&format!("ebin/{entry}")) {
                continue;
            }
            let Some(mod_stem) = Path::new(&entry).file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let full_path = ebin.join(&entry);
            if !code_path
                .embedded_metadata(&full_path)
                .is_some_and(|meta| meta.file_type == EmbeddedFileType::Regular)
            {
                continue;
            }
            let bytes = code_path.embedded_read_file(&full_path).ok_or_else(|| {
                AotBuildError::BundleRead {
                    path: full_path.display().to_string(),
                    detail: "missing entry bytes in validated EmbeddedApplication".to_owned(),
                }
            })?;
            if seen_stems.insert(mod_stem.to_owned()) {
                raw_candidates.push((mod_stem.to_owned(), bytes, true));
            }
        }
    }

    if matches!(
        bundle.profile(),
        RuntimeProfile::Otp | RuntimeProfile::Elixir
    ) {
        for &mod_name in HOT_AOT_RUNTIME_MODULES {
            if mod_name.starts_with("Elixir.") && bundle.profile() != RuntimeProfile::Elixir {
                continue;
            }
            if seen_stems.contains(mod_name) {
                continue;
            }
            // A runtime that lacks the module is a clean skip; one that fails to read it is not.
            let resolved = code_path
                .resolve_module_name_cow(mod_name)
                .map_err(|error| AotBuildError::BundleRead {
                    path: mod_name.to_owned(),
                    detail: error.to_string(),
                })?;
            if let Some((_, bytes)) = resolved {
                seen_stems.insert(mod_name.to_owned());
                raw_candidates.push((mod_name.to_owned(), bytes.into_owned(), false));
            }
        }
    }
    Ok(raw_candidates)
}

/// Builds a deterministic [`FrozenAtomBase`] covering `base_frozen` (or `BOOTSTRAP_ATOMS` when
/// `None`) plus every `AtU8` / `Atom` entry across all AOT-candidate `.beam` modules in `bundle`.
///
/// Used when `--no-snapshot` is active so `--codegen aot | aot-only | aot-closed` compiles all
/// candidate modules with `0` unfrozen-atom skips and shares the exact same atom IDs at runtime.
///
/// # Errors
///
/// Returns [`AotBuildError`] if reading bundled `.beam` files or encoding the frozen atom table fails.
pub fn build_bundle_aot_frozen_atoms(
    bundle: &RuntimeBundle,
    base_frozen: Option<&FrozenAtomBase>,
) -> Result<Arc<FrozenAtomBase>, AotBuildError> {
    let raw_candidates = collect_bundle_aot_candidates(bundle)?;
    let mut extra_atoms = BTreeSet::<String>::new();
    for (_, bytes, _) in &raw_candidates {
        // Unwrap compiler-gzipped modules as the loader does. A module whose atoms
        // cannot be read contributes none; the loader then rejects it at compilation.
        let Ok(iff) = erly_beam::decompress_beam(bytes) else {
            continue;
        };
        let mut module_atoms = Vec::new();
        if scan_beam_iff_atoms(&iff, &mut module_atoms).is_ok() {
            extra_atoms.extend(module_atoms);
        }
    }
    let frozen = match base_frozen {
        Some(base) => base
            .extend_with_atoms(extra_atoms)
            .map_err(|e| AotBuildError::FrozenAtoms(e.to_string()))?,
        None => FrozenAtomBase::from_atoms(extra_atoms)
            .map_err(|e| AotBuildError::FrozenAtoms(e.to_string()))?,
    };
    Ok(Arc::new(frozen))
}

/// Options controlling target-feature BIF alignment and user-NIF exclusion during
/// build-host `.text` AOT compilation.
#[derive(Clone, Debug, Default)]
pub struct AotCompileOptions {
    /// Target `dreamvm-runner` Cargo feature set (e.g. `["mobile-aot"]` or `["server"]`).
    /// When set, NIF stubs patched by the build host for features absent from the target
    /// are reverted before AOT compilation so emitted `aot_key`s and machine code match
    /// the target executable.
    pub target_features: Option<Vec<String>>,
    /// Explicit module names excluded from build-host AOT (for example, pure-Rust
    /// companion modules or modules whose `#[bif]`/`#[rustler::nif]` implementations
    /// are only linked in the assembled target binary).
    pub exclude_modules: BTreeSet<String>,
    /// When `true`, bundled application modules that reference `erlang:load_nif/2` or
    /// `erlang:nif_error/1,2` are excluded from build-host AOT so user native crates
    /// never execute build-host `nif_error` stubs or ship dead `.o` `.text`.
    pub exclude_user_nif_modules: bool,
}

fn expand_runner_features(features: &[String]) -> HashSet<String> {
    let mut expanded: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = features.to_vec();
    while let Some(feat) = queue.pop() {
        if !expanded.insert(feat.clone()) {
            continue;
        }
        let implied: &[&str] = match feat.as_str() {
            "server" => &[
                "beam-std",
                "jit",
                "aot",
                "fiber",
                "ports",
                "tls",
                "password",
                "zstd",
                "os-mon",
                "rustler-compat",
                "distribution",
                "grains",
            ],
            "mobile-aot" => &["beam-std", "aot", "tls"],
            "beam-std" => &[
                "beam-core",
                "ets",
                "fs",
                "net",
                "crypto",
                "asn1",
                "json",
                "logging",
            ],
            "quic" | "dist-quic" => &["distribution", "tls"],
            "dist-tls" => &["distribution", "tls"],
            "tls" => &["asn1"],
            "jit" => &["aot"],
            "aot" | "ets" | "fs" | "net" | "ports" | "crypto" | "asn1" | "password" | "json"
            | "zstd" | "os-mon" | "rustler-compat" | "logging" | "grains" | "distribution" => {
                &["beam-core"]
            }
            "beam-core" => &["actors"],
            _ => &[],
        };
        for &dep in implied {
            queue.push(dep.to_owned());
        }
    }
    expanded
}

fn target_feature_required_for_bif_module(module_name: &str) -> Option<&'static str> {
    match module_name {
        "zstd" => Some("zstd"),
        "Elixir.Bcrypt.Base" | "Elixir.Argon2.Base" | "bcrypt_elixir" | "argon2_elixir" => {
            Some("password")
        }
        "os_mon" | "memsup" | "cpu_sup" => Some("os-mon"),
        "crypto" => Some("crypto"),
        "asn1rt_nif" => Some("asn1"),
        "jiffy" | "json" => Some("json"),
        "prim_file" => Some("fs"),
        "prim_net" | "prim_socket" => Some("net"),
        "ets" => Some("ets"),
        "dreamvm_grain" | "__dreamvm_grain_host" => Some("grains"),
        _ => None,
    }
}

fn module_calls_nif_stub_hooks(code_mod: &CodeModule, atoms: &AtomTable) -> bool {
    code_mod.imports_table.iter().any(|imp| {
        atoms
            .resolve(imp.mod_atom)
            .zip(atoms.resolve(imp.fun_atom))
            .is_some_and(|(m, f)| {
                m == "erlang"
                    && ((f == "load_nif" && imp.arity == 2)
                        || (f == "nif_error" && matches!(imp.arity, 1 | 2)))
            })
    })
}

/// Compiles all AOT-eligible bundled application `.beam` modules (plus hot OTP/Elixir core runtime
/// modules when `Otp` or `Elixir` profile is active) against `frozen_atoms`.
///
/// Modules containing atoms outside `frozen_atoms` or not admitted by the JIT are skipped and
/// counted in [`AotBundleReport`]; modules the loader rejects are listed by name and reason.
///
/// # Errors
///
/// Returns [`AotBuildError`] if an application archive cannot be read or Cranelift object emission
/// fails with an internal codegen/loader invariant error.
pub fn compile_bundle_aot_objects(
    bundle: &RuntimeBundle,
    frozen_atoms: &Arc<FrozenAtomBase>,
    target_triple: Option<AotTargetTriple>,
    mode: AotBuildMode,
) -> Result<AotBundleReport, AotBuildError> {
    compile_bundle_aot_objects_with_options(
        bundle,
        frozen_atoms,
        target_triple,
        mode,
        &AotCompileOptions::default(),
    )
}

/// Compiles AOT-eligible `.beam` modules with explicit target-feature and user-NIF options.
///
/// # Errors
///
/// Returns [`AotBuildError`] if an application archive cannot be read or Cranelift object emission
/// fails with an internal codegen/loader invariant error.
pub fn compile_bundle_aot_objects_with_options(
    bundle: &RuntimeBundle,
    frozen_atoms: &Arc<FrozenAtomBase>,
    target_triple: Option<AotTargetTriple>,
    mode: AotBuildMode,
    options: &AotCompileOptions,
) -> Result<AotBundleReport, AotBuildError> {
    let raw_candidates = collect_bundle_aot_candidates(bundle)?;
    let expanded_features = options
        .target_features
        .as_deref()
        .map(expand_runner_features);

    let atoms = AtomTable::with_frozen_base(Arc::clone(frozen_atoms));
    let mut loaded_modules: Vec<(String, CodeModule)> = Vec::with_capacity(raw_candidates.len());
    let mut report = AotBundleReport::default();

    for (label, bytes, is_app_module) in raw_candidates {
        if options.exclude_modules.contains(&label) {
            report.skipped_not_admitted += 1;
            continue;
        }
        match load_beam_module(&bytes, &atoms) {
            Ok(mut code_mod) => {
                if is_app_module
                    && options.exclude_user_nif_modules
                    && module_calls_nif_stub_hooks(&code_mod, &atoms)
                {
                    report.skipped_not_admitted += 1;
                    continue;
                }
                if let Some(ref target_feats) = expanded_features
                    && !code_mod.nif_stub_entries.is_empty()
                    && let Some(mod_name) = atoms.resolve(code_mod.name_atom)
                    && let Some(req_feat) = target_feature_required_for_bif_module(&mod_name)
                    && !target_feats.contains(req_feat)
                {
                    code_mod.unpatch_unlinked_nif_stubs(|_, _| false);
                }
                if !dreamvm_core_jit::admits(&code_mod) {
                    report.skipped_not_admitted += 1;
                    continue;
                }
                loaded_modules.push((label, code_mod));
            }
            Err(error) => report.load_failures.push(AotLoadFailure {
                module: label,
                reason: crate::archive::format_beam_load_error(&error),
            }),
        }
    }

    let world_opt = if mode == AotBuildMode::ClosedWorld {
        let refs: Vec<&CodeModule> = loaded_modules.iter().map(|(_, m)| m).collect();
        let world = ClosedWorldAotContext::from_modules(&refs, frozen_atoms);
        report.closed_callees = world.callee_count();
        report.inlined_leaves = world.inlinable_leaf_count();
        Some(world)
    } else {
        None
    };

    for (label, code_mod) in &loaded_modules {
        let res = match &world_opt {
            Some(world) => compile_module_aot_object_with_world(
                code_mod,
                frozen_atoms,
                target_triple.clone(),
                Some(world),
            ),
            None => compile_module_aot_object(code_mod, frozen_atoms, target_triple.clone()),
        };
        match res {
            Ok(compiled) => {
                let stem = compiled
                    .meta
                    .entry_symbol
                    .strip_prefix("dreamvm_aot_entry_")
                    .unwrap_or(&compiled.meta.entry_symbol)
                    .to_owned();
                report.objects.push(AotObjectArtifact {
                    stem,
                    object_bytes: compiled.object_bytes,
                    meta: compiled.meta,
                });
            }
            Err(JitCompileError::UnfrozenAtom { .. }) => {
                report.skipped_unfrozen += 1;
            }
            Err(JitCompileError::NotAdmitted { .. }) => {
                report.skipped_not_admitted += 1;
            }
            Err(source) => {
                return Err(AotBuildError::Codegen {
                    module: label.clone(),
                    source,
                });
            }
        }
    }

    Ok(report)
}

/// Generates `<crate_dir>/build.rs` passing every `.dreamvm/aot/<stem>.o` object to the Rust linker.
#[must_use]
pub fn emit_aot_build_rs(objects: &[AotObjectArtifact]) -> String {
    emit_aot_build_rs_with_frozen_atoms(objects, false)
}

/// [`emit_aot_build_rs`] with optional `.dreamvm/aot/frozen_atoms.bin` rerun-if-changed tracking.
#[must_use]
pub fn emit_aot_build_rs_with_frozen_atoms(
    objects: &[AotObjectArtifact],
    has_frozen_atoms_file: bool,
) -> String {
    let mut out = String::from(
        "//! GENERATED by `dreamvm build`. Do not edit.\n\
         fn main() {\n\
         \x20   println!(\"cargo:rerun-if-changed=build.rs\");\n",
    );
    if has_frozen_atoms_file {
        out.push_str("    println!(\"cargo:rerun-if-changed=.dreamvm/aot/frozen_atoms.bin\");\n");
    }
    if !objects.is_empty() {
        out.push_str(
            "    let manifest_dir = std::path::PathBuf::from(\n\
             \x20       std::env::var_os(\"CARGO_MANIFEST_DIR\").expect(\"CARGO_MANIFEST_DIR\"),\n\
             \x20   );\n",
        );
        for obj in objects {
            let rel = format!(".dreamvm/aot/{}.o", obj.stem);
            let _ = writeln!(
                out,
                "    println!(\"cargo:rerun-if-changed={{}}\", {rel:?});"
            );
            let _ = writeln!(
                out,
                "    println!(\"cargo:rustc-link-arg={{}}\", manifest_dir.join({rel:?}).display());"
            );
        }
    }
    out.push_str("}\n");
    out
}

/// Generates `<crate_dir>/src/aot_modules.rs` (`#![allow(unsafe_code)]` scoped strictly to this
/// generated symbol-binding module while `src/main.rs` retains `#![deny(unsafe_code)]`).
#[must_use]
pub fn emit_aot_modules_rs(objects: &[AotObjectArtifact]) -> String {
    emit_aot_modules_rs_with_frozen_atoms(objects, false)
}

/// [`emit_aot_modules_rs`] with optional embedded `.dreamvm/aot/frozen_atoms.bin` for `--no-snapshot`.
#[must_use]
pub fn emit_aot_modules_rs_with_frozen_atoms(
    objects: &[AotObjectArtifact],
    has_frozen_atoms_file: bool,
) -> String {
    let mut out = String::from(
        "//! GENERATED by `dreamvm build`. Do not edit.\n\
         #![allow(unsafe_code)]\n\n\
         use dreamvm_runner::StaticAotModuleSpec;\n",
    );
    if !objects.is_empty() {
        out.push_str("use dreamvm_runner::__aot_rt::{JitModuleEntryFn, StaticNativeArtifact};\n\n");
        out.push_str("unsafe extern \"C\" {\n");
        for obj in objects {
            let _ = writeln!(out, "    fn {}();", obj.meta.entry_symbol);
            for sym in obj.meta.func_fast_symbols.iter().flatten() {
                let _ = writeln!(out, "    fn {sym}();");
            }
        }
        out.push_str("}\n\n");

        for (idx, obj) in objects.iter().enumerate() {
            let _ = writeln!(
                out,
                "fn make_aot_artifact_{idx}() -> StaticNativeArtifact {{"
            );
            let _ = writeln!(
                out,
                "    let entry_addr = {} as *const () as usize;",
                obj.meta.entry_symbol
            );
            out.push_str(
                "    // SAFETY: `entry_addr` and all non-zero `fast_addrs` are 16-byte-aligned `.text`\n\
                 \x20   // symbols emitted by `dreamvm-core-jit` for this exact `.beam` SHA-256 and `FrozenAtomBase`.\n\
                 \x20   let entry_fn: JitModuleEntryFn = unsafe { core::mem::transmute::<usize, JitModuleEntryFn>(entry_addr) };\n",
            );
            if obj.meta.func_fast_symbols.is_empty() {
                out.push_str("    let fast_addrs: Box<[u64]> = Box::new([]);\n");
            } else {
                out.push_str("    let fast_addrs: Box<[u64]> = Box::new([\n");
                for sym_opt in &obj.meta.func_fast_symbols {
                    match sym_opt {
                        Some(sym) => {
                            let _ = writeln!(out, "        {sym} as *const () as usize as u64,");
                        }
                        None => out.push_str("        0,\n"),
                    }
                }
                out.push_str("    ]);\n");
            }
            out.push_str(
                "    unsafe { StaticNativeArtifact::from_linked_text(entry_fn, fast_addrs) }\n\
                 \x20       .expect(\"16-byte aligned static .text AOT entries\")\n\
                 }\n\n",
            );
        }
    } else {
        out.push('\n');
    }

    if has_frozen_atoms_file {
        out.push_str(
            "pub static AOT_FROZEN_ATOMS_BYTES: Option<&'static [u8]> = Some(include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/frozen_atoms.bin\")));\n\n",
        );
    } else {
        out.push_str("pub static AOT_FROZEN_ATOMS_BYTES: Option<&'static [u8]> = None;\n\n");
    }

    out.push_str("pub static STATIC_AOT_SPECS: &[StaticAotModuleSpec] = &[\n");
    for (idx, obj) in objects.iter().enumerate() {
        let mut sha_lit = String::with_capacity(140);
        sha_lit.push('[');
        for (bi, &b) in obj.meta.aot_key.iter().enumerate() {
            if bi > 0 {
                sha_lit.push_str(", ");
            }
            let _ = write!(sha_lit, "0x{b:02x}");
        }
        sha_lit.push(']');
        let _ = writeln!(
            out,
            "    StaticAotModuleSpec {{\n        module_name: {:?},\n        aot_key: {sha_lit},\n        make_artifact: make_aot_artifact_{idx},\n    }},",
            obj.meta.module_name,
        );
    }
    out.push_str("];\n");
    out
}
