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

#[cfg(feature = "beam")]
use dreamvm_bif_macro::bif;
#[cfg(feature = "beam")]
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatNativeBuild, CompatNativeCall, CompatOutcome,
};

const EMBEDDED_OTP_MATRIX_TOML: &str = include_str!("../../../otp-matrix.toml");
const EMBEDDED_MISE_TOML: &str = include_str!("../../../mise.toml");
const EMBEDDED_RUST_TOOLCHAIN_TOML: &str = include_str!("../../../rust-toolchain.toml");
const EMBEDDED_COMPAT_MATRIX_MD: &str =
    include_str!("../../../docs/reference/beam-compat-matrix.md");

/// ERTS release shipped by the `mise.toml`-pinned OTP (`OTP 29.1.2` -> `erts-17.1.1`).
pub const PINNED_ERTS_VERSION: &str = "17.1.1";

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
    /// Erlang distribution protocol support (`dreamvm-distribution` / `net_kernel`).
    pub distribution: bool,
    /// Source-compatible Rustler NIF bridge (`dreamvm-rustler-shim`).
    pub rustler: bool,
    /// First-class Rust actor homes (`async_task`, `thread`, `fiber`, `TypedGenServer`).
    pub native_processes: bool,
    /// Optional OpenSSL 3.x C backend (`c-openssl` Cargo feature).
    pub c_openssl: bool,
    /// Optional bundled PCRE2 C backend (`c-pcre2` Cargo feature).
    pub c_pcre2: bool,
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
        let native_target =
            cfg!(feature = "beam") && cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));
        #[cfg(feature = "beam")]
        let (c_openssl, c_pcre2) = (
            dreamvm_bif_crypto::C_OPENSSL_ENABLED,
            dreamvm_bif_erlang::C_PCRE2_ENABLED,
        );
        #[cfg(not(feature = "beam"))]
        let (c_openssl, c_pcre2) = (false, false);
        Self::with_capabilities(RuntimeCapabilities {
            jit: native_target,
            aot: native_target,
            distribution: cfg!(feature = "beam"),
            rustler: cfg!(feature = "beam"),
            native_processes: cfg!(feature = "native-processes"),
            c_openssl,
            c_pcre2,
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
        erts_version: PINNED_ERTS_VERSION,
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

#[cfg(feature = "beam")]
fn live_linked_bif_counts() -> (usize, usize, usize) {
    let mut mfas: HashSet<(&'static str, &'static str, u32)> = HashSet::new();
    let mut modules: HashSet<&'static str> = HashSet::new();
    let mut dreamvm_public: HashSet<(&'static str, u32)> = HashSet::new();

    for entry in dreamvm_core_bif::CORE_BIF_TABLE {
        mfas.insert((entry.module, entry.name, u32::from(entry.arity)));
        modules.insert(entry.module);
    }
    for entry in dreamvm_core_bif::EXT_STDLIB_BIF_TABLE {
        mfas.insert((entry.module, entry.name, u32::from(entry.arity)));
        modules.insert(entry.module);
    }
    for entry in dreamvm_bif_inet::CORE_INET_BIF_TABLE {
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

#[cfg(not(feature = "beam"))]
fn live_linked_bif_counts() -> (usize, usize, usize) {
    (0, 0, 0)
}

#[cfg(feature = "beam")]
fn bool_atom<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    flag: bool,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    b.atom_str(if flag { "true" } else { "false" })
}

/// `dreamvm:compat_report/0`: machine-verified toolchain pins, compatibility
/// matrix counts, runtime capabilities, and architectural boundaries.
///
/// stability: experimental
#[cfg(feature = "beam")]
#[bif(module = "dreamvm", name = "compat_report", arity = 0, cost = 4)]
fn compat_report<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let report = CompatReport::for_host_vm();
    call.return_built(|b| {
        let toolchain_pairs = [
            (
                b.atom_str("dreamvm_version")?,
                b.bytes(report.toolchain.dreamvm_version.as_bytes())?,
            ),
            (
                b.atom_str("elixir_version")?,
                b.bytes(report.toolchain.elixir_version.as_bytes())?,
            ),
            (
                b.atom_str("erts_version")?,
                b.bytes(report.toolchain.erts_version.as_bytes())?,
            ),
            (
                b.atom_str("gleam_version")?,
                b.bytes(report.toolchain.gleam_version.as_bytes())?,
            ),
            (
                b.atom_str("otp_release")?,
                b.bytes(report.toolchain.otp_release.as_bytes())?,
            ),
            (
                b.atom_str("rebar3_version")?,
                b.bytes(report.toolchain.rebar3_version.as_bytes())?,
            ),
            (
                b.atom_str("rust_toolchain")?,
                b.bytes(report.toolchain.rust_toolchain.as_bytes())?,
            ),
        ];
        let toolchain_map = b.map_from_pairs(&toolchain_pairs)?;

        let matrix_pairs = [
            (
                b.atom_str("auto_loaded_modules")?,
                b.u64(report.matrix.auto_loaded_modules as u64)?,
            ),
            (
                b.atom_str("documented_modules")?,
                b.u64(report.matrix.documented_modules as u64)?,
            ),
            (
                b.atom_str("dreamvm_extension_bifs")?,
                b.u64(report.matrix.dreamvm_extension_bifs as u64)?,
            ),
            (
                b.atom_str("faithful_or_partial_modules")?,
                b.u64(report.matrix.faithful_or_partial_modules as u64)?,
            ),
            (
                b.atom_str("internal_or_unimplemented_modules")?,
                b.u64(report.matrix.internal_or_unimplemented_modules as u64)?,
            ),
            (
                b.atom_str("native_bif_modules")?,
                b.u64(report.matrix.native_bif_modules as u64)?,
            ),
            (
                b.atom_str("registered_native_bifs")?,
                b.u64(report.matrix.registered_native_bifs as u64)?,
            ),
        ];
        let matrix_map = b.map_from_pairs(&matrix_pairs)?;

        let capability_pairs = [
            (b.atom_str("aot")?, bool_atom(b, report.capabilities.aot)?),
            (
                b.atom_str("c_openssl")?,
                bool_atom(b, report.capabilities.c_openssl)?,
            ),
            (
                b.atom_str("c_pcre2")?,
                bool_atom(b, report.capabilities.c_pcre2)?,
            ),
            (
                b.atom_str("distribution")?,
                bool_atom(b, report.capabilities.distribution)?,
            ),
            (b.atom_str("jit")?, bool_atom(b, report.capabilities.jit)?),
            (
                b.atom_str("native_processes")?,
                bool_atom(b, report.capabilities.native_processes)?,
            ),
            (
                b.atom_str("runtime_profile")?,
                b.bytes(report.capabilities.runtime_profile.as_bytes())?,
            ),
            (
                b.atom_str("rustler")?,
                bool_atom(b, report.capabilities.rustler)?,
            ),
        ];
        let capabilities_map = b.map_from_pairs(&capability_pairs)?;

        let mut ordering_atoms =
            Vec::with_capacity(report.boundaries.bucket2_unspecified_orderings.len());
        for item in report.boundaries.bucket2_unspecified_orderings {
            ordering_atoms.push(b.atom_str(item)?);
        }
        let ordering_list = b.proper_list(&ordering_atoms)?;

        let boundary_pairs = [
            (b.atom_str("bucket2_unspecified_orderings")?, ordering_list),
            (
                b.atom_str("c_nif_dlopen")?,
                bool_atom(b, report.boundaries.c_nif_dlopen)?,
            ),
            (
                b.atom_str("compat_matrix_doc")?,
                b.bytes(report.boundaries.compat_matrix_doc.as_bytes())?,
            ),
            (
                b.atom_str("erl_ddll_dlopen")?,
                bool_atom(b, report.boundaries.erl_ddll_dlopen)?,
            ),
            (
                b.atom_str("hostile_tenant_in_process_sandbox")?,
                bool_atom(b, report.boundaries.hostile_tenant_in_process_sandbox)?,
            ),
            (
                b.atom_str("parity_gaps_doc")?,
                b.bytes(report.boundaries.parity_gaps_doc.as_bytes())?,
            ),
            (
                b.atom_str("small_integer_bits")?,
                b.u64(u64::from(report.boundaries.small_integer_bits))?,
            ),
        ];
        let boundaries_map = b.map_from_pairs(&boundary_pairs)?;

        let root_pairs = [
            (b.atom_str("boundaries")?, boundaries_map),
            (b.atom_str("capabilities")?, capabilities_map),
            (b.atom_str("matrix")?, matrix_map),
            (b.atom_str("toolchain")?, toolchain_map),
        ];
        b.map_from_pairs(&root_pairs)
    })
}

/// Retains the `dreamvm:compat_report/0` BIF registration in every VM linking this crate.
#[cfg(feature = "beam")]
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([compat_report_shim as *const ()]).len()
}

/// Retains all `dreamvm-host-runtime` BIF registrations for CLI inventory inspection.
#[must_use]
pub fn retain_host_bif_registrations() -> usize {
    #[cfg(feature = "beam")]
    {
        crate::native_children::native_child_bif_link_anchor()
            + dreamvm_bif_asn1::core_bif_link_anchor()
            + dreamvm_bif_crypto::core_bif_link_anchor()
            + dreamvm_bif_erlang::core_bif_link_anchor()
            + dreamvm_bif_file::core_bif_link_anchor()
            + dreamvm_bif_inet::core_bif_link_anchor()
            + dreamvm_bif_jiffy::core_bif_link_anchor()
            + dreamvm_bif_lists::core_bif_link_anchor()
            + dreamvm_bif_maps::core_bif_link_anchor()
            + dreamvm_bif_password::core_bif_link_anchor()
            + dreamvm_bif_zstd::core_bif_link_anchor()
            + dreamvm_ets::core_bif_link_anchor()
            + dreamvm_logging::core_bif_link_anchor()
            + dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
    }
    #[cfg(not(feature = "beam"))]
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
        #[cfg(feature = "beam")]
        {
            assert!(report.matrix.registered_native_bifs >= 300);
            assert!(report.matrix.native_bif_modules >= 20);
            assert!(report.matrix.dreamvm_extension_bifs >= 6);
            assert_eq!(
                report.capabilities.c_openssl,
                dreamvm_bif_crypto::C_OPENSSL_ENABLED
            );
            assert_eq!(
                report.capabilities.c_pcre2,
                dreamvm_bif_erlang::C_PCRE2_ENABLED
            );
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
