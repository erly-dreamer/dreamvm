//! Build-time `.rodata` heap snapshot capture for assembled DREAM bundles.

#![forbid(unsafe_code)]

use dreamvm_core_code::{CodePath, EmbeddedFileType, RuntimeBundle, RuntimeProfile};
use dreamvm_core_exec::BEAM_INTERP_STACK_SIZE;
use dreamvm_host_runtime::{
    IsolateBootError, PrevalidatedBootImage, SnapshotCaptureError, VmIsolate, VmIsolateConfig,
};

/// Failure modes when capturing a build-time [`PrevalidatedBootImage`] from a [`RuntimeBundle`].
#[derive(Debug, thiserror::Error)]
pub enum SnapshotBuildError {
    /// Initializing or loading a bundled `.beam` module failed.
    #[error("failed to warm runtime bundle for snapshot capture: {0}")]
    Warmup(#[from] IsolateBootError),
    /// Pre-listen snapshot capture failed closed.
    #[error("snapshot capture refused at before_listen barrier: {0}")]
    Capture(#[from] SnapshotCaptureError),
    /// The captured image is too large for the snapshot format's length prefixes.
    #[error("cannot encode the boot snapshot: {0}")]
    Encode(#[from] dreamvm_host_runtime::snapshot::SnapshotEncodeError),
    /// Spawning the bounded build-time VM thread failed.
    #[error("failed to spawn build-time snapshot worker thread: {0}")]
    ThreadSpawn(std::io::Error),
    /// Reading a bundled `.beam` entry from an application archive failed.
    #[error("failed to read bundled application module {path}: {detail}")]
    BundleRead {
        /// Archive-relative `.beam` path.
        path: String,
        /// Diagnostic detail.
        detail: String,
    },
    /// The Rust module prefix supplied for `.rodata` codegen is not a valid Rust path.
    #[error("invalid Rust crate_prefix for snapshot codegen: {0:?}")]
    InvalidCratePrefix(String),
}

/// Core OTP modules pre-lowered into `.rodata` when `RuntimeProfile::Otp` or `Elixir` is selected.
const OTP_SNAPSHOT_CORE_MODULES: &[&str] = &[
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
];

/// Core Elixir startup cohort pre-lowered into `.rodata` when `RuntimeProfile::Elixir` is selected.
const ELIXIR_SNAPSHOT_CORE_MODULES: &[&str] = &[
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
    "Elixir.Map",
    "Elixir.Keyword",
    "Elixir.Access",
    "Elixir.IO",
    "Elixir.System",
    "Elixir.Application",
    "Elixir.Supervisor",
    "Elixir.Logger",
];

/// Pre-warms `bundle` on an isolated single-scheduler [`VmIsolate`] up to the pre-I/O readiness
/// barrier (`before_listen`) and returns a validated [`PrevalidatedBootImage`].
///
/// # Errors
///
/// Returns [`SnapshotBuildError`] if any bundled `.beam` fails validation, an `-on_load` hook
/// leaves external I/O handles (sockets, ports, files) open at capture time or an
/// unserializable `ColdEntry::Resource` live, or compaction fails.
///
/// A panic in the capture worker thread propagates to the caller via
/// [`std::panic::resume_unwind`] instead of being converted to [`SnapshotBuildError`].
pub fn capture_bundle_snapshot(
    bundle: &RuntimeBundle,
) -> Result<PrevalidatedBootImage, SnapshotBuildError> {
    capture_bundle_snapshot_with_support(bundle, &[])
}

/// Pre-warms `bundle` plus `extra_support_modules` (`(label, beam_bytes)`) and returns a
/// [`PrevalidatedBootImage`].
///
/// # Errors
///
/// Returns [`SnapshotBuildError`] if warmup or `capture_snapshot_before_listen` fails.
/// A panic in the capture worker thread propagates to the caller via
/// [`std::panic::resume_unwind`] instead of being converted to [`SnapshotBuildError`].
pub fn capture_bundle_snapshot_with_support(
    bundle: &RuntimeBundle,
    extra_support_modules: &[(&str, &[u8])],
) -> Result<PrevalidatedBootImage, SnapshotBuildError> {
    std::thread::scope(|scope| {
        let handle = std::thread::Builder::new()
            .name("dreamvm-build-snapshot".to_owned())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(scope, || capture_inner(bundle, extra_support_modules))
            .map_err(SnapshotBuildError::ThreadSpawn)?;
        match handle.join() {
            Ok(res) => res,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

fn is_valid_rust_ident(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let valid_first = first.is_ascii_alphabetic() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid_first && valid_rest && ident != "_"
}

fn is_rust_keyword(segment: &str) -> bool {
    matches!(
        segment,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "gen"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
    )
}

fn validate_crate_prefix(crate_prefix: &str) -> Result<(), SnapshotBuildError> {
    let (has_leading_sep, trimmed) = match crate_prefix.strip_prefix("::") {
        Some(rest) => (true, rest),
        None => (false, crate_prefix),
    };
    if trimmed.is_empty() {
        return Err(SnapshotBuildError::InvalidCratePrefix(
            crate_prefix.to_owned(),
        ));
    }
    let mut allow_super = !has_leading_sep;
    for (idx, segment) in trimmed.split("::").enumerate() {
        let valid = if let Some(raw_ident) = segment.strip_prefix("r#") {
            allow_super = false;
            is_valid_rust_ident(raw_ident)
                && !matches!(raw_ident, "crate" | "self" | "super" | "Self")
        } else if segment == "crate" || segment == "self" {
            let ok = idx == 0 && !has_leading_sep;
            allow_super = ok && segment == "self";
            ok
        } else if segment == "super" {
            allow_super
        } else {
            allow_super = false;
            is_valid_rust_ident(segment) && !is_rust_keyword(segment)
        };
        if !valid {
            return Err(SnapshotBuildError::InvalidCratePrefix(
                crate_prefix.to_owned(),
            ));
        }
    }
    Ok(())
}

/// Captures `bundle` and formats a self-contained `64 B`-aligned safe-Rust `.rodata` module
/// (`pub static BOOT_SNAPSHOT: LazyLock<PrevalidatedBootImage>`).
///
/// `crate_prefix` is the Rust module path the generated `use` imports the
/// runtime items from (`AlignedBytes`, `AlignedInsns`, `AlignedWords`, `Insn`,
/// `PrevalidatedBootImage`, `RawWord`, `StaticActorOldSpec`,
/// `StaticBootImageSpec` and `StaticModuleSpec`). Each of its segments must be
/// an ASCII identifier (or `crate`, `self`, `super`, or a `r#` raw identifier),
/// and that path must re-export those items as seen from the module that
/// includes the generated source.
///
/// # Errors
///
/// Returns [`SnapshotBuildError`] if `crate_prefix` is not a valid Rust module
/// path, if warmup or snapshot capture fails, or if the image is too large to
/// encode.
pub fn capture_bundle_snapshot_rodata(
    bundle: &RuntimeBundle,
    crate_prefix: &str,
) -> Result<String, SnapshotBuildError> {
    validate_crate_prefix(crate_prefix)?;
    let image = capture_bundle_snapshot(bundle)?;
    Ok(image.try_emit_rust_rodata_module(crate_prefix)?)
}

/// Captures `bundle` with `extra_support_modules` and formats the `.rodata` Rust module source.
///
/// `crate_prefix` is the Rust module path the generated `use` imports the
/// runtime items from (`AlignedBytes`, `AlignedInsns`, `AlignedWords`, `Insn`,
/// `PrevalidatedBootImage`, `RawWord`, `StaticActorOldSpec`,
/// `StaticBootImageSpec` and `StaticModuleSpec`). Each of its segments must be
/// an ASCII identifier (or `crate`, `self`, `super`, or a `r#` raw identifier),
/// and that path must re-export those items as seen from the module that
/// includes the generated source.
///
/// # Errors
///
/// Returns [`SnapshotBuildError`] if `crate_prefix` is not a valid Rust module
/// path, if warmup or snapshot capture fails, or if the image is too large to
/// encode.
pub fn capture_bundle_snapshot_rodata_with_support(
    bundle: &RuntimeBundle,
    extra_support_modules: &[(&str, &[u8])],
    crate_prefix: &str,
) -> Result<String, SnapshotBuildError> {
    validate_crate_prefix(crate_prefix)?;
    let image = capture_bundle_snapshot_with_support(bundle, extra_support_modules)?;
    Ok(image.try_emit_rust_rodata_module(crate_prefix)?)
}

fn capture_inner(
    bundle: &RuntimeBundle,
    extra_support_modules: &[(&str, &[u8])],
) -> Result<PrevalidatedBootImage, SnapshotBuildError> {
    let cfg = VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        max_turns: 1_000_000,
        unicode_stdio: true,
        seed: 0x5EED_5A91_2026_0001,
        ..VmIsolateConfig::default()
    };
    let mut vm = VmIsolate::with_config(cfg);

    let mut code_path = CodePath::new();
    bundle.install(&mut code_path);
    vm.configure_code_path(code_path.clone());

    vm.preload_boot_support_modules()?;
    for &(label, bytes) in extra_support_modules {
        vm.load_bytes(bytes, label)?;
    }

    if matches!(
        bundle.profile(),
        RuntimeProfile::Otp | RuntimeProfile::Elixir
    ) {
        for &mod_name in OTP_SNAPSHOT_CORE_MODULES {
            let atom = erly_symbols::Atom::from_utf8(mod_name.as_bytes()).map_err(|err| {
                SnapshotBuildError::BundleRead {
                    path: mod_name.to_owned(),
                    detail: err.to_string(),
                }
            })?;
            if vm
                .atoms()
                .lookup(mod_name)
                .and_then(|id| vm.code_server().active_id_of(id))
                .is_none()
            {
                let resolved = code_path.resolve_module(&atom).map_err(|err| {
                    SnapshotBuildError::BundleRead {
                        path: format!("{mod_name}.beam"),
                        detail: err.to_string(),
                    }
                })?;
                if let Some(resolved) = resolved {
                    vm.load_bytes(&resolved.bytes, &format!("{mod_name}.beam"))?;
                }
            }
        }
        if bundle.profile() == RuntimeProfile::Elixir {
            for &mod_name in ELIXIR_SNAPSHOT_CORE_MODULES {
                let atom = erly_symbols::Atom::from_utf8(mod_name.as_bytes()).map_err(|err| {
                    SnapshotBuildError::BundleRead {
                        path: mod_name.to_owned(),
                        detail: err.to_string(),
                    }
                })?;
                if vm
                    .atoms()
                    .lookup(mod_name)
                    .and_then(|id| vm.code_server().active_id_of(id))
                    .is_none()
                {
                    let resolved = code_path.resolve_module(&atom).map_err(|err| {
                        SnapshotBuildError::BundleRead {
                            path: format!("{mod_name}.beam"),
                            detail: err.to_string(),
                        }
                    })?;
                    if let Some(resolved) = resolved {
                        vm.load_bytes(&resolved.bytes, &format!("{mod_name}.beam"))?;
                    }
                }
            }
        }
    } else if code_path_has_otp_kernel_io(&code_path)? {
        // A minimal bundle carries no separate OTP archive, but its installed
        // applications may supply the kernel/stdlib modules. When they do, pre-start
        // the minimal kernel I/O stand-ins directly into `.rodata`. A sentinel module
        // that cannot be read fails the capture instead of reading as absent.
        vm.ensure_kernel_io()?;
    }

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
            let full_path = ebin.join(&entry);
            if !code_path
                .embedded_metadata(&full_path)
                .is_some_and(|meta| meta.file_type == EmbeddedFileType::Regular)
            {
                continue;
            }
            let bytes = code_path.embedded_read_file(&full_path).ok_or_else(|| {
                SnapshotBuildError::BundleRead {
                    path: full_path.display().to_string(),
                    detail: "missing entry bytes in validated EmbeddedApplication".to_owned(),
                }
            })?;
            if let Some(deferred_atoms) = deferred_on_load_nif_atoms(&bytes) {
                for atom in deferred_atoms {
                    let _ = vm.atoms().intern(&atom);
                }
                continue;
            }
            vm.load_bytes(&bytes, &entry)?;
        }
    }

    Ok(vm.capture_snapshot_before_listen()?)
}

/// Returns all atoms from `bytes` when the module has an `on_load` hook
/// (`OnLd` chunk or `on_load` BEAM instruction) AND imports `erlang:load_nif/2`.
///
/// Such modules must not be executed on the build host during snapshot capture
/// so their `on_load` NIF loader does not fail on the build host and runs
/// `rustler::init!(..., load = ...)` properly on the target VM on first use.
/// Pre-interning its `AtU8`/`Atom` chunk keeps frozen snapshot atom IDs complete.
fn deferred_on_load_nif_atoms(bytes: &[u8]) -> Option<Vec<String>> {
    let parsed = erly_beam::ParsedBeam::parse_executable(bytes).ok()?;
    let imports = parsed.imports().ok()?;
    let imports_load_nif = imports.iter().any(|imp| {
        imp.module.as_str() == "erlang" && imp.name.as_str() == "load_nif" && imp.arity == 2
    });
    if !imports_load_nif {
        return None;
    }
    let has_on_load = if parsed.chunk(b"OnLd").is_some() {
        true
    } else {
        let literals = parsed.literals().transpose().ok()?.unwrap_or_default();
        let lines = parsed.lines().transpose().ok()?;
        erly_beam::disasm::disassemble_executable(
            &parsed,
            erly_beam::disasm::ExecutableTables {
                imports: &imports,
                literals: &literals,
                lines: lines.as_ref(),
            },
        )
        .ok()
        .is_some_and(|code| {
            code.functions
                .iter()
                .flat_map(|f| &f.instructions)
                .any(|insn| insn.op.name == "on_load")
        })
    };
    if !has_on_load {
        return None;
    }
    Some(
        parsed
            .atoms()
            .iter()
            .map(|a| a.as_str().to_owned())
            .collect(),
    )
}

fn code_path_has_otp_kernel_io(code_path: &CodePath) -> Result<bool, SnapshotBuildError> {
    for name in ["lists", "erl_prim_loader", "erts_code_purger"] {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).map_err(|err| {
            SnapshotBuildError::BundleRead {
                path: name.to_owned(),
                detail: err.to_string(),
            }
        })?;
        let resolved =
            code_path
                .resolve_module(&atom)
                .map_err(|err| SnapshotBuildError::BundleRead {
                    path: format!("{name}.beam"),
                    detail: err.to_string(),
                })?;
        if resolved.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_code::ApplicationBundle;

    #[test]
    fn validate_crate_prefix_accepts_valid_rust_paths() {
        for valid in [
            "dreamvm",
            "::dreamvm",
            "crate::runtime",
            "self::runtime",
            "super::runtime",
            "super::super::rt",
            "self::super::rt",
            "r#my_crate::sub",
            "r#match::r#type::__snapshot_rt",
            "dreamvm_cli::__snapshot_rt",
        ] {
            assert!(
                validate_crate_prefix(valid).is_ok(),
                "expected valid crate_prefix {valid:?} to be accepted"
            );
        }
    }

    #[test]
    fn validate_crate_prefix_rejects_invalid_paths_before_capture() {
        let empty_bundle = RuntimeBundle::minimal(ApplicationBundle::empty());
        for invalid in [
            "",
            "::",
            "bad-crate",
            "foo::",
            "foo::::bar",
            "foo; bar",
            "123abc",
            "_",
            "::crate",
            "::self",
            "::super",
            "foo::crate",
            "foo::self",
            "foo::super",
            "r#",
            "r#_",
            "r#crate",
            "r#self",
            "r#super",
            "r#Self",
            "fn::bar",
        ] {
            let err = capture_bundle_snapshot_rodata(&empty_bundle, invalid).expect_err(&format!(
                "expected invalid crate_prefix {invalid:?} to fail"
            ));
            assert!(
                matches!(err, SnapshotBuildError::InvalidCratePrefix(ref s) if s == invalid),
                "unexpected error for {invalid:?}: {err:?}"
            );
            let err2 = capture_bundle_snapshot_rodata_with_support(&empty_bundle, &[], invalid)
                .expect_err(&format!(
                    "expected invalid crate_prefix {invalid:?} to fail"
                ));
            assert!(
                matches!(err2, SnapshotBuildError::InvalidCratePrefix(ref s) if s == invalid),
                "unexpected error for {invalid:?}: {err2:?}"
            );
        }
    }
}
