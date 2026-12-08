#![forbid(unsafe_code)]

//! `dreamvm:compat_report/0`: machine-verified toolchain pins, compatibility
//! matrix counts, active runtime capabilities, and architectural boundaries.
//!
//! Both `dreamvm:compat_report/0` (returning a BEAM map inside a running VM) and
//! `dreamvm doctor --compat [--json]` (rendering a human summary or JSON report
//! on the command line) read from [`CompatReport`] so toolchain pins, linked
//! native BIF counts, documented module coverage, and architectural non-goals
//! cannot drift apart.

use std::collections::HashSet;
use std::sync::OnceLock;

#[cfg(feature = "beam-core")]
use dreamvm_bif_macro::bif;
#[cfg(feature = "beam-core")]
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv};
#[cfg(feature = "beam-core")]
use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, RawWord};

const EMBEDDED_OTP_MATRIX_TOML: &str = include_str!(concat!(env!("OUT_DIR"), "/otp-matrix.toml"));
const EMBEDDED_MISE_TOML: &str = include_str!(concat!(env!("OUT_DIR"), "/mise.toml"));
const EMBEDDED_RUST_TOOLCHAIN_TOML: &str =
    include_str!(concat!(env!("OUT_DIR"), "/rust-toolchain.toml"));
const EMBEDDED_COMPAT_MATRIX_MD: &str =
    include_str!(concat!(env!("OUT_DIR"), "/beam-compat-matrix.md"));

/// OTP-unspecified traversal orders, table identifiers, and internal sizing
/// counters where DREAM uses its own safe-Rust representation rather than
/// reproducing ERTS layout details.
pub const BUCKET2_UNSPECIFIED_ORDERINGS: &[&str] = &[
    "atom_table_ids",
    "ets_hash_iteration",
    "exact_reduction_counts",
    "map_iteration",
    "physical_heap_word_sizes",
];

/// Pinned language and build-tool versions embedded from `otp-matrix.toml` and `mise.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainPins {
    /// Crate version of the DREAM runtime (`Cargo.toml` workspace version).
    pub dreamvm_version: &'static str,
    /// Canonical OTP release from `otp-matrix.toml` (`"29.1.2"`).
    pub otp_release: &'static str,
    /// ERTS version reported by `erlang:system_info(version)` (`"17.1.1"`).
    pub erts_version: &'static str,
    /// Canonical Elixir version from `otp-matrix.toml` (`"1.20.5-otp-29"`).
    pub elixir_version: &'static str,
    /// Canonical Gleam version from `otp-matrix.toml` (`"1.19.2"`).
    pub gleam_version: &'static str,
    /// Pinned `rebar3` producer version from `mise.toml` (`"3.25.1"`).
    pub rebar3_version: &'static str,
    /// Pinned Rust toolchain version from `rust-toolchain.toml` (`"1.100.0"`).
    pub rust_toolchain: &'static str,
}

/// Module coverage rows from `docs/reference/beam-compat-matrix.md` paired with
/// live BIF registrations linked into the current executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatrixCounts {
    /// Total distinct module rows in `docs/reference/beam-compat-matrix.md`.
    pub documented_modules: usize,
    /// Matrix modules marked `faithful`, `partial`, or `supported` (native or hybrid backing).
    pub faithful_or_partial_modules: usize,
    /// Matrix modules marked `auto-loaded` (executing real OTP/Elixir `.beam` bytecode).
    pub auto_loaded_modules: usize,
    /// Matrix modules marked `DREAM-internal`, `stubbed`, or `unimplemented`.
    pub internal_or_unimplemented_modules: usize,
    /// Distinct `(module, function, arity)` native BIFs linked into this executable.
    pub registered_native_bifs: usize,
    /// Distinct BEAM module names owning at least one linked native BIF.
    pub native_bif_modules: usize,
    /// Public `dreamvm:*` extension BIFs linked into this executable.
    pub dreamvm_extension_bifs: usize,
}

/// Active runtime and compile-time capabilities of the current DREAM binary or VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeCapabilities {
    /// Cranelift register-pinned JIT support on this target.
    pub jit: bool,
    /// Tier-1 `.text` object AOT emission and static binding support on this target.
    pub aot: bool,
    /// Erlang distribution protocol support (`cluster` Cargo feature / `net_kernel`).
    pub distribution: bool,
    /// Source-compatible Rustler NIF bridge (`dreamvm-rustler-shim`).
    pub rustler: bool,
    /// First-class Rust actor homes (`async_task`, `thread`, `fiber`, `TypedGenServer`).
    pub native_processes: bool,
    /// Optional OpenSSL 3.x C backend (`c-openssl` Cargo feature).
    pub c_openssl: bool,
    /// Pure-Rust PCRE2 10.47 regular expression engine (`erly-pcre2`).
    pub pcre2: bool,
    /// Selected runtime archive profile (`"minimal"`, `"otp"`, `"elixir"`, or `"host"`).
    pub runtime_profile: String,
}

/// Explicit architectural boundaries and documented OTP implementation differences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchitecturalBoundaries {
    /// Dynamic `.so` / `.dylib` C `ErlNifEnv` loading (`erlang:load_nif/2` dlopen); always `false`.
    pub c_nif_dlopen: bool,
    /// Dynamic C linked-in port driver loading (`erl_ddll` dlopen); always `false`.
    pub erl_ddll_dlopen: bool,
    /// In-process hostile-bytecode multi-tenant sandboxing; always `false`.
    pub hostile_tenant_in_process_sandbox: bool,
    /// Signed immediate integer width in `RawWord` (`61` bits vs ERTS's `60` bits).
    pub small_integer_bits: u8,
    /// OTP-unspecified traversal orders, table identifiers, and internal sizing counters.
    pub bucket2_unspecified_orderings: &'static [&'static str],
    /// Authoritative per-module compatibility matrix path.
    pub compat_matrix_doc: &'static str,
    /// Authoritative live OTP parity-gap register path.
    pub parity_gaps_doc: &'static str,
}

/// Complete compatibility report served by `dreamvm:compat_report/0` and `dreamvm doctor --compat`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatReport {
    /// Pinned toolchain versions.
    pub toolchain: ToolchainPins,
    /// Documented module matrix and live BIF registration counts.
    pub matrix: MatrixCounts,
    /// Active runtime and feature capabilities.
    pub capabilities: RuntimeCapabilities,
    /// Documented architectural boundaries and implementation-defined traversal orders.
    pub boundaries: ArchitecturalBoundaries,
}

impl CompatReport {
    /// Builds a [`CompatReport`] for an in-process VM (`dreamvm:compat_report/0`),
    /// reading any stamped `dreamvm build` runtime profile from `dreamvm_resources::build_info()`.
    #[must_use]
    pub fn for_host_vm() -> Self {
        let runtime_profile = dreamvm_resources::build_info()
            .map(|info| info.runtime_profile.clone())
            .unwrap_or_else(|| "host".to_owned());
        let native_target = cfg!(feature = "beam-core")
            && cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));
        let c_openssl = {
            #[cfg(feature = "crypto")]
            {
                dreamvm_bif_crypto::C_OPENSSL_ENABLED
            }
            #[cfg(not(feature = "crypto"))]
            {
                false
            }
        };
        let pcre2 = {
            #[cfg(feature = "beam-core")]
            {
                dreamvm_bif_stdlib::PCRE2_ENABLED
            }
            #[cfg(not(feature = "beam-core"))]
            {
                false
            }
        };
        Self::with_capabilities(RuntimeCapabilities {
            jit: cfg!(feature = "jit") && native_target,
            aot: cfg!(feature = "aot") && native_target,
            distribution: cfg!(feature = "cluster"),
            rustler: cfg!(feature = "rustler-compat"),
            native_processes: cfg!(feature = "actors"),
            c_openssl,
            pcre2,
            runtime_profile,
        })
    }

    /// Builds a [`CompatReport`] with caller-supplied [`RuntimeCapabilities`]
    /// (used by `dreamvm doctor --compat` to report CLI feature gates and bundle profile).
    #[must_use]
    pub fn with_capabilities(capabilities: RuntimeCapabilities) -> Self {
        Self {
            toolchain: cached_toolchain_pins().clone(),
            matrix: compute_matrix_counts(),
            capabilities,
            boundaries: ArchitecturalBoundaries {
                c_nif_dlopen: false,
                erl_ddll_dlopen: false,
                hostile_tenant_in_process_sandbox: false,
                small_integer_bits: 61,
                bucket2_unspecified_orderings: BUCKET2_UNSPECIFIED_ORDERINGS,
                compat_matrix_doc: "docs/reference/beam-compat-matrix.md",
                parity_gaps_doc: "docs/reference/otp-parity-gaps.md",
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParsedDocMatrixCounts {
    documented_modules: usize,
    faithful_or_partial_modules: usize,
    auto_loaded_modules: usize,
    internal_or_unimplemented_modules: usize,
}

fn cached_toolchain_pins() -> &'static ToolchainPins {
    static PINS: OnceLock<ToolchainPins> = OnceLock::new();
    PINS.get_or_init(|| ToolchainPins {
        dreamvm_version: env!("CARGO_PKG_VERSION"),
        otp_release: extract_toml_string(EMBEDDED_OTP_MATRIX_TOML, "canonical", "erlang")
            .unwrap_or("unknown"),
        erts_version: crate::config_pins::PINNED_ERTS_VERSION,
        elixir_version: extract_toml_string(EMBEDDED_OTP_MATRIX_TOML, "canonical", "elixir")
            .unwrap_or("unknown"),
        gleam_version: extract_toml_string(EMBEDDED_OTP_MATRIX_TOML, "canonical", "gleam")
            .unwrap_or("unknown"),
        rebar3_version: extract_toml_string(EMBEDDED_MISE_TOML, "tools", "rebar")
            .unwrap_or("unknown"),
        rust_toolchain: extract_toml_string(EMBEDDED_RUST_TOOLCHAIN_TOML, "toolchain", "channel")
            .unwrap_or("unknown"),
    })
}

fn cached_doc_matrix_counts() -> ParsedDocMatrixCounts {
    static COUNTS: OnceLock<ParsedDocMatrixCounts> = OnceLock::new();
    *COUNTS.get_or_init(|| parse_compat_matrix_counts(EMBEDDED_COMPAT_MATRIX_MD))
}

/// Extract one `key = "value"` entry from an embedded pin file.
///
/// Only the plain grammar the embedded pins use is recognized: single-line
/// `[section]` headers and one-line string values; a `#` inside a value would
/// be treated as a comment start. Missing entries return `None` (the report
/// falls back to `unknown`).
fn extract_toml_string(source: &'static str, section: &str, key: &str) -> Option<&'static str> {
    let mut in_section = false;
    for raw_line in source.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_section = rest.trim() == section;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(rhs) = line
            .strip_prefix(key)
            .map(str::trim_start)
            .and_then(|s| s.strip_prefix('='))
            .map(str::trim_start)
            .and_then(|s| s.strip_prefix('"'))
            && let Some((val, _)) = rhs.split_once('"')
        {
            return Some(val);
        }
    }
    None
}

fn is_erlang_module_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && first != '_' {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn parse_compat_matrix_counts(markdown: &str) -> ParsedDocMatrixCounts {
    let mut seen = HashSet::new();
    let mut faithful_or_partial_modules = 0usize;
    let mut auto_loaded_modules = 0usize;
    let mut internal_or_unimplemented_modules = 0usize;

    for line in markdown.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cells.len() < 4 {
            continue;
        }
        let module_cell = cells[1];
        let status_cell = cells[2];
        if !module_cell.starts_with('`')
            || !module_cell.ends_with('`')
            || module_cell.len() < 3
            || status_cell.starts_with("---")
            || status_cell == "Status"
        {
            continue;
        }
        let module_name = &module_cell[1..module_cell.len() - 1];
        if !is_erlang_module_name(module_name) || !seen.insert(module_name) {
            continue;
        }
        let lower = status_cell.to_ascii_lowercase();
        if lower.contains("unimplemented")
            || lower.contains("dream-internal")
            || (lower.contains("stubbed") && !lower.contains("partial"))
        {
            internal_or_unimplemented_modules += 1;
        } else if lower.contains("auto-loaded") || lower.contains("auto loaded") {
            auto_loaded_modules += 1;
        } else {
            faithful_or_partial_modules += 1;
        }
    }

    ParsedDocMatrixCounts {
        documented_modules: seen.len(),
        faithful_or_partial_modules,
        auto_loaded_modules,
        internal_or_unimplemented_modules,
    }
}

fn compute_matrix_counts() -> MatrixCounts {
    let doc = cached_doc_matrix_counts();
    let (registered_native_bifs, native_bif_modules, dreamvm_extension_bifs) =
        live_linked_bif_counts();
    MatrixCounts {
        documented_modules: doc.documented_modules,
        faithful_or_partial_modules: doc.faithful_or_partial_modules,
        auto_loaded_modules: doc.auto_loaded_modules,
        internal_or_unimplemented_modules: doc.internal_or_unimplemented_modules,
        registered_native_bifs,
        native_bif_modules,
        dreamvm_extension_bifs,
    }
}

#[cfg(feature = "beam-core")]
fn live_linked_bif_counts() -> (usize, usize, usize) {
    let mut mfas: HashSet<(&'static str, &'static str, u32)> = HashSet::new();
    let mut modules: HashSet<&'static str> = HashSet::new();
    let mut dreamvm_public: HashSet<(&'static str, u32)> = HashSet::new();

    for entry in dreamvm_core_bif::CORE_BIF_TABLE {
        mfas.insert((entry.module, entry.name, u32::from(entry.arity)));
        modules.insert(entry.module);
    }
    for entry in dreamvm_core_bif::CoreBifRegistry::contrib_bif_entries() {
        mfas.insert((entry.module, entry.name, u32::from(entry.arity)));
        modules.insert(entry.module);
    }
    #[cfg(feature = "net")]
    for entry in dreamvm_bif_io::core_inet::CORE_INET_BIF_TABLE {
        mfas.insert((entry.module, entry.name, u32::from(entry.arity)));
        modules.insert(entry.module);
    }
    for reg in inventory::iter::<dreamvm_core_bif::CoreBifRegistration>() {
        mfas.insert((reg.module, reg.function, reg.arity));
        modules.insert(reg.module);
        if reg.module == "dreamvm" && reg.is_public {
            dreamvm_public.insert((reg.function, reg.arity));
        }
    }
    (mfas.len(), modules.len(), dreamvm_public.len())
}

#[cfg(not(feature = "beam-core"))]
fn live_linked_bif_counts() -> (usize, usize, usize) {
    (0, 0, 0)
}

#[cfg(feature = "beam-core")]
fn build_compat_report<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    report: &CompatReport,
) -> Result<RawWord, BifErr> {
    let bool_w = |flag: bool| -> Result<RawWord, BifErr> {
        Ok(RawWord::atom(if flag { ATOM_TRUE } else { ATOM_FALSE }))
    };
    let toolchain_pairs = [
        (
            env.intern_atom("dreamvm_version")?,
            env.alloc_bytes(report.toolchain.dreamvm_version.as_bytes())?,
        ),
        (
            env.intern_atom("elixir_version")?,
            env.alloc_bytes(report.toolchain.elixir_version.as_bytes())?,
        ),
        (
            env.intern_atom("erts_version")?,
            env.alloc_bytes(report.toolchain.erts_version.as_bytes())?,
        ),
        (
            env.intern_atom("gleam_version")?,
            env.alloc_bytes(report.toolchain.gleam_version.as_bytes())?,
        ),
        (
            env.intern_atom("otp_release")?,
            env.alloc_bytes(report.toolchain.otp_release.as_bytes())?,
        ),
        (
            env.intern_atom("rebar3_version")?,
            env.alloc_bytes(report.toolchain.rebar3_version.as_bytes())?,
        ),
        (
            env.intern_atom("rust_toolchain")?,
            env.alloc_bytes(report.toolchain.rust_toolchain.as_bytes())?,
        ),
    ];
    let toolchain_map = env.alloc_map_from_pairs(&toolchain_pairs)?;

    let matrix_pairs = [
        (
            env.intern_atom("auto_loaded_modules")?,
            env.alloc_u64(report.matrix.auto_loaded_modules as u64),
        ),
        (
            env.intern_atom("documented_modules")?,
            env.alloc_u64(report.matrix.documented_modules as u64),
        ),
        (
            env.intern_atom("dreamvm_extension_bifs")?,
            env.alloc_u64(report.matrix.dreamvm_extension_bifs as u64),
        ),
        (
            env.intern_atom("faithful_or_partial_modules")?,
            env.alloc_u64(report.matrix.faithful_or_partial_modules as u64),
        ),
        (
            env.intern_atom("internal_or_unimplemented_modules")?,
            env.alloc_u64(report.matrix.internal_or_unimplemented_modules as u64),
        ),
        (
            env.intern_atom("native_bif_modules")?,
            env.alloc_u64(report.matrix.native_bif_modules as u64),
        ),
        (
            env.intern_atom("registered_native_bifs")?,
            env.alloc_u64(report.matrix.registered_native_bifs as u64),
        ),
    ];
    let matrix_map = env.alloc_map_from_pairs(&matrix_pairs)?;

    let capability_pairs = [
        (env.intern_atom("aot")?, bool_w(report.capabilities.aot)?),
        (
            env.intern_atom("c_openssl")?,
            bool_w(report.capabilities.c_openssl)?,
        ),
        (
            env.intern_atom("pcre2")?,
            bool_w(report.capabilities.pcre2)?,
        ),
        (
            env.intern_atom("distribution")?,
            bool_w(report.capabilities.distribution)?,
        ),
        (env.intern_atom("jit")?, bool_w(report.capabilities.jit)?),
        (
            env.intern_atom("native_processes")?,
            bool_w(report.capabilities.native_processes)?,
        ),
        (
            env.intern_atom("runtime_profile")?,
            env.alloc_bytes(report.capabilities.runtime_profile.as_bytes())?,
        ),
        (
            env.intern_atom("rustler")?,
            bool_w(report.capabilities.rustler)?,
        ),
    ];
    let capabilities_map = env.alloc_map_from_pairs(&capability_pairs)?;

    let mut ordering_atoms =
        Vec::with_capacity(report.boundaries.bucket2_unspecified_orderings.len());
    for item in report.boundaries.bucket2_unspecified_orderings {
        ordering_atoms.push(env.intern_atom(item)?);
    }
    let ordering_list = env.alloc_proper_list(&ordering_atoms)?;

    let boundary_pairs = [
        (
            env.intern_atom("bucket2_unspecified_orderings")?,
            ordering_list,
        ),
        (
            env.intern_atom("c_nif_dlopen")?,
            bool_w(report.boundaries.c_nif_dlopen)?,
        ),
        (
            env.intern_atom("compat_matrix_doc")?,
            env.alloc_bytes(report.boundaries.compat_matrix_doc.as_bytes())?,
        ),
        (
            env.intern_atom("erl_ddll_dlopen")?,
            bool_w(report.boundaries.erl_ddll_dlopen)?,
        ),
        (
            env.intern_atom("hostile_tenant_in_process_sandbox")?,
            bool_w(report.boundaries.hostile_tenant_in_process_sandbox)?,
        ),
        (
            env.intern_atom("parity_gaps_doc")?,
            env.alloc_bytes(report.boundaries.parity_gaps_doc.as_bytes())?,
        ),
        (
            env.intern_atom("small_integer_bits")?,
            env.alloc_u64(u64::from(report.boundaries.small_integer_bits)),
        ),
    ];
    let boundaries_map = env.alloc_map_from_pairs(&boundary_pairs)?;

    let root_pairs = [
        (env.intern_atom("boundaries")?, boundaries_map),
        (env.intern_atom("capabilities")?, capabilities_map),
        (env.intern_atom("matrix")?, matrix_map),
        (env.intern_atom("toolchain")?, toolchain_map),
    ];
    env.alloc_map_from_pairs(&root_pairs)
}

/// `dreamvm:compat_report/0`: machine-verified toolchain pins, compatibility
/// matrix counts, runtime capabilities, and architectural boundaries.
///
/// stability: experimental
#[cfg(feature = "beam-core")]
#[bif(raw, module = "dreamvm", name = "compat_report", arity = 0)]
fn compat_report<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let report = CompatReport::for_host_vm();
    match build_compat_report(env, &report) {
        Ok(m) => env.ret_raw(m),
        Err(e) => BifRet::err(e),
    }
}

/// Retains the `dreamvm:compat_report/0` BIF registration in every VM linking this crate.
#[cfg(feature = "beam-core")]
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([compat_report_shim as *const ()]).len()
}

/// Retains all `dreamvm-host-runtime` BIF registrations for CLI inventory inspection.
#[must_use]
pub fn retain_host_bif_registrations() -> usize {
    #[cfg(feature = "beam-core")]
    {
        #[allow(unused_mut)]
        let mut total = crate::native_children::native_child_bif_link_anchor()
            + dreamvm_bif_stdlib::core_bif_link_anchor()
            + dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor();
        #[cfg(any(feature = "crypto", feature = "password", feature = "zstd"))]
        {
            total += dreamvm_bif_crypto::core_bif_link_anchor();
        }
        #[cfg(any(feature = "fs", feature = "net", feature = "ports", feature = "os-mon"))]
        {
            total += dreamvm_bif_io::core_bif_link_anchor();
        }
        #[cfg(feature = "ets")]
        {
            total += dreamvm_ets::core_bif_link_anchor();
        }
        #[cfg(feature = "logging")]
        {
            total += crate::logging::core_bif_link_anchor();
        }
        total
    }
    #[cfg(not(feature = "beam-core"))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_toolchain_pins_match_canonical_manifests() {
        let _ = retain_host_bif_registrations();
        let report = CompatReport::for_host_vm();
        assert_eq!(report.toolchain.otp_release, "29.1.2");
        assert_eq!(report.toolchain.erts_version, "17.1.1");
        assert_eq!(report.toolchain.elixir_version, "1.20.5-otp-29");
        assert_eq!(report.toolchain.gleam_version, "1.19.2");
        assert_eq!(report.toolchain.rebar3_version, "3.25.1");
        assert_eq!(report.toolchain.rust_toolchain, "1.100.0");
        assert_eq!(
            extract_toml_string(EMBEDDED_MISE_TOML, "tools", "erlang"),
            Some(report.toolchain.otp_release)
        );
        assert_eq!(
            extract_toml_string(EMBEDDED_MISE_TOML, "tools", "elixir"),
            Some(report.toolchain.elixir_version)
        );
        assert_eq!(
            extract_toml_string(EMBEDDED_MISE_TOML, "tools", "gleam"),
            Some(report.toolchain.gleam_version)
        );
    }

    #[test]
    fn packaged_compat_inputs_match_workspace_sources() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let ws_root = manifest.parent().and_then(std::path::Path::parent);
        let Some(ws_root) = ws_root else {
            return;
        };
        let pairs: &[(&str, &str)] = &[
            ("otp-matrix.toml", "otp-matrix.toml"),
            ("mise.toml", "mise.toml"),
            ("rust-toolchain.toml", "rust-toolchain.toml"),
            (
                "docs/reference/beam-compat-matrix.md",
                "beam-compat-matrix.md",
            ),
        ];
        for &(ws_rel, out_name) in pairs {
            let ws_src = ws_root.join(ws_rel);
            if !ws_src.is_file() {
                continue;
            }
            let packaged = manifest.join("compat_inputs").join(out_name);
            assert!(
                packaged.is_file(),
                "packaged copy missing: {}",
                packaged.display()
            );
            let ws_bytes = std::fs::read(&ws_src).unwrap();
            let pkg_bytes = std::fs::read(&packaged).unwrap();
            assert_eq!(
                ws_bytes, pkg_bytes,
                "compat_inputs/{out_name} has drifted from {ws_rel}"
            );
        }
    }

    #[test]
    fn compat_matrix_partition_sums_to_documented_modules() {
        let _ = retain_host_bif_registrations();
        let report = CompatReport::for_host_vm();
        assert!(report.matrix.documented_modules >= 80);
        assert_eq!(
            report.matrix.faithful_or_partial_modules
                + report.matrix.auto_loaded_modules
                + report.matrix.internal_or_unimplemented_modules,
            report.matrix.documented_modules
        );
        #[cfg(feature = "beam-core")]
        {
            assert!(report.matrix.registered_native_bifs >= 300);
            assert!(report.matrix.native_bif_modules >= 20);
            assert!(report.matrix.dreamvm_extension_bifs >= 6);
            #[cfg(feature = "crypto")]
            assert_eq!(
                report.capabilities.c_openssl,
                dreamvm_bif_crypto::C_OPENSSL_ENABLED
            );
            assert_eq!(report.capabilities.pcre2, dreamvm_bif_stdlib::PCRE2_ENABLED);
        }
        assert!(!report.boundaries.c_nif_dlopen);
        assert!(!report.boundaries.erl_ddll_dlopen);
        assert_eq!(report.boundaries.small_integer_bits, 61);
        assert!(
            report
                .boundaries
                .bucket2_unspecified_orderings
                .contains(&"map_iteration")
        );
    }
}
