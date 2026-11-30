#![forbid(unsafe_code)]

//! Safe ELF and Mach-O binary symbol scanner detecting `RustlerPrecompiled` and foreign C NIFs
//! so `dreamvm dev` emits an actionable `:force_build` fix instead of an opaque loader error.

use std::fmt;
use std::path::Path;

/// Classification of a `.so` / `.dylib` file encountered during `erlang:load_nif/2` in dev mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForeignNifClassification {
    /// A `dreamvm_dev_reload` native `cdylib` carrying `.dreamvm_abi_stamp`.
    DreamDevCdylib,
    /// A `RustlerPrecompiled` Hex artifact downloaded without local Rust compilation.
    RustlerPrecompiled {
        /// Inferred Hex package atom name (e.g. `explorer`, `ex_secp256k1`).
        package: String,
    },
    /// An unported C `erl_nif` shared library (`enif_alloc`, `nif_init`, etc.).
    ForeignCNif {
        /// Library basename.
        library: String,
    },
    /// File does not exist or is not an ELF/Mach-O shared library.
    NotFoundOrUnrecognized,
}

/// Structured user-facing remediation message when a precompiled Rustler NIF is detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrecompiledNifDiagnostic {
    /// Hex package name, inferred from the attempted path.
    pub package: String,
    /// Path attempted by `:erlang.load_nif/2`.
    pub attempted_path: String,
    /// Exact 1-line `config/dev.exs` snippet to enable local source compilation.
    pub config_snippet: String,
}

impl PrecompiledNifDiagnostic {
    /// Builds the actionable diagnostic for `package` and `attempted_path`.
    #[must_use]
    pub fn new(package: impl Into<String>, attempted_path: impl Into<String>) -> Self {
        let package = package.into();
        let attempted_path = attempted_path.into();
        let config_snippet = format!("config :rustler_precompiled, :force_build, {package}: true");
        Self {
            package,
            attempted_path,
            config_snippet,
        }
    }
}

impl PrecompiledNifDiagnostic {
    /// One line naming the attempted path and the package inferred from it,
    /// shared by the terminal message and the `load_nif/2` error reason.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "precompiled Rustler NIF detected at {} (package `:{}`, inferred from the path)",
            self.attempted_path, self.package
        )
    }
}

impl fmt::Display for PrecompiledNifDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "dreamvm dev: {}", self.summary())?;
        writeln!(
            f,
            "  DREAM runs Rustler crates natively from Rust source instead of loading C `erl_nif` `.so` binaries."
        )?;
        writeln!(
            f,
            "  Add this line to `config/dev.exs` (or press [f] in `dreamvm dev` to force-build for this session):"
        )?;
        write!(f, "    {}", self.config_snippet)
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn is_elf_or_macho(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    // ELF: `\x7FELF`; Mach-O 64-bit LE/BE or fat binary.
    bytes.starts_with(b"\x7FELF")
        || matches!(
            [bytes[0], bytes[1], bytes[2], bytes[3]],
            [0xCF, 0xFA, 0xED, 0xFE]
                | [0xFE, 0xED, 0xFA, 0xCF]
                | [0xCA, 0xFE, 0xBA, 0xBE]
                | [0xBE, 0xBA, 0xFE, 0xCA]
        )
}

/// Infers the owning OTP/Mix application name from a NIF path such as
/// `_build/dev/lib/explorer/priv/native/libexplorer-v0.9.0-nif-2.17-...`.
#[must_use]
pub fn infer_package_from_nif_path(nif_path: &str) -> String {
    let parts: Vec<&str> = nif_path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    for window in parts.windows(3) {
        if window[0] == "lib" && window[2] == "priv" {
            return window[1].to_owned();
        }
    }
    if let Some(last) = parts.last() {
        let base = last
            .strip_prefix("lib")
            .unwrap_or(last)
            .split(['-', '.'])
            .next()
            .unwrap_or(last);
        if !base.is_empty() {
            return base.to_owned();
        }
    }
    "unknown_nif".to_owned()
}

/// Classifies the shared object at `nif_base_or_file` (probing `.so` and `.dylib` suffixes if omitted).
#[must_use]
pub fn classify_nif_artifact(nif_base_or_file: &Path) -> ForeignNifClassification {
    let candidates = [
        nif_base_or_file.to_path_buf(),
        nif_base_or_file.with_extension("so"),
        nif_base_or_file.with_extension("dylib"),
    ];
    let path_str = nif_base_or_file.to_string_lossy();
    let filename = nif_base_or_file
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    // `rustler_precompiled` names artifacts `lib<name>-v<ver>-nif-2.<x>-<target>`.
    let looks_like_precompiled_name = filename.contains("-nif-2.");

    for candidate in &candidates {
        let Ok(bytes) = std::fs::read(candidate) else {
            continue;
        };
        if !is_elf_or_macho(&bytes) {
            continue;
        }
        if contains_subslice(&bytes, b"__DREAMVM_ABI_STAMP")
            || contains_subslice(&bytes, b"DRMDEV01")
        {
            return ForeignNifClassification::DreamDevCdylib;
        }
        let has_erl_nif = contains_subslice(&bytes, b"enif_alloc")
            || contains_subslice(&bytes, b"enif_make_tuple")
            || contains_subslice(&bytes, b"nif_init");
        let has_rustler = contains_subslice(&bytes, b"rustler")
            || contains_subslice(&bytes, b"RustlerPrecompiled")
            || looks_like_precompiled_name;
        if has_rustler && (has_erl_nif || looks_like_precompiled_name) {
            return ForeignNifClassification::RustlerPrecompiled {
                package: infer_package_from_nif_path(&path_str),
            };
        }
        if has_erl_nif {
            return ForeignNifClassification::ForeignCNif {
                library: infer_package_from_nif_path(&path_str),
            };
        }
    }

    if looks_like_precompiled_name {
        return ForeignNifClassification::RustlerPrecompiled {
            package: infer_package_from_nif_path(&path_str),
        };
    }

    ForeignNifClassification::NotFoundOrUnrecognized
}
