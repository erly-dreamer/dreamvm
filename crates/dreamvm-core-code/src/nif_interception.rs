//! Metadata and link-time registry for NIF-backed packages implemented natively in DREAM.

use std::cmp::Ordering;

use dreamvm_core_bif::BifDeclaration;

/// How `erlang:load_nif/2` answers for an intercepted package's `.so`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeLoad {
    /// Report `ok`: the wrapper's `-on_load` treats the NIF as already installed.
    AlreadyLoaded,
    /// Report `{error, {reload, Module}}` (`prim_tty`).
    Reload,
}

/// Package version an interception was validated against.
#[derive(Debug, Clone, Copy)]
pub struct VerifiedAgainst {
    /// Human-readable provenance shown by introspection.
    pub provenance: &'static str,
    /// Exact validated version (dotted-numeric) for drift checks.
    pub version: &'static str,
}

impl VerifiedAgainst {
    /// Whether `loaded_vsn` differs from `self.version` when both are dotted-numeric.
    #[must_use]
    pub fn is_drift(&self, loaded_vsn: &str) -> bool {
        matches!(
            cmp_dotted(loaded_vsn, self.version),
            Some(Ordering::Less | Ordering::Greater)
        )
    }
}

/// One intercepted NIF-backed package.
#[derive(Debug, Clone, Copy)]
pub struct NifInterception {
    /// Hex or OTP package name.
    pub package: &'static str,
    /// Module name(s) whose `.beam` load matches this interception.
    pub modules: &'static [&'static str],
    /// `.so` library basename matched by `erlang:load_nif/2`.
    pub so_basename: &'static str,
    /// Cargo package supplying the native functions.
    pub native_impl: &'static str,
    /// Complete `#[bif]` surface implementing the wrapper.
    pub functions: &'static [BifDeclaration],
    /// How `load_nif` responds for `so_basename`.
    pub fake_load: FakeLoad,
    /// Atoms the native library creates when it loads, in creation order.
    /// The intercepted `load_nif` interns them so atom indices, and with them
    /// the order of atom-keyed small maps, follow the pinned OTP.
    pub load_atoms: &'static [&'static str],
    /// Validated upstream package version.
    pub verified_against: VerifiedAgainst,
}

/// Declare an unchanged NIF wrapper package implemented by a linked Rust crate.
#[macro_export]
macro_rules! register_nif_interception {
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        functions: [$($function:path),+ $(,)?],
        load: already_loaded,
        verified: {
            version: $version:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library, [$($function),+],
            $crate::nif_interception::FakeLoad::AlreadyLoaded,
            $version, $provenance
        );
    };
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        functions: [$($function:path),+ $(,)?],
        load: reload,
        verified: {
            version: $version:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library, [$($function),+],
            $crate::nif_interception::FakeLoad::Reload,
            $version, $provenance
        );
    };
    (@submit
        $package:literal, [$($module:literal),+], $library:literal,
        [$($function:path),+],
        $fake_load:expr, $version:literal, $provenance:literal
    ) => {
        $crate::inventory::submit! {
            $crate::nif_interception::NifInterception {
                package: $package,
                modules: &[$($module),+],
                so_basename: $library,
                native_impl: env!("CARGO_PKG_NAME"),
                functions: &[$($function),+],
                fake_load: $fake_load,
                load_atoms: &[],
                verified_against: $crate::nif_interception::VerifiedAgainst {
                    provenance: $provenance,
                    version: $version,
                },
            }
        }
    };
}

/// Built-in NIF-backed packages implemented by DREAM.
pub static BUILT_IN_INTERCEPTIONS: &[NifInterception] = &[
    NifInterception {
        package: "crypto",
        modules: &["crypto"],
        so_basename: "crypto",
        native_impl: "dreamvm-bif-crypto",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "zstd",
        modules: &["zstd"],
        so_basename: "zstd",
        native_impl: "dreamvm-bif-zstd",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "zlib",
        modules: &["zlib"],
        so_basename: "zlib",
        native_impl: "dreamvm-bif-erlang",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "asn1",
        modules: &["asn1rt_nif"],
        so_basename: "asn1rt_nif",
        native_impl: "dreamvm-bif-asn1",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "bcrypt_elixir",
        modules: &["Elixir.Bcrypt.Base"],
        so_basename: "bcrypt_nif",
        native_impl: "dreamvm-bif-password",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "hex bcrypt_elixir 3.3.2",
            version: "3.3.2",
        },
    },
    NifInterception {
        package: "argon2_elixir",
        modules: &["Elixir.Argon2.Base"],
        so_basename: "argon2_nif",
        native_impl: "dreamvm-bif-password",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "hex argon2_elixir 4.1.3",
            version: "4.1.3",
        },
    },
    NifInterception {
        package: "prim_tty",
        modules: &["prim_tty"],
        so_basename: "prim_tty",
        native_impl: "dreamvm-bif-erlang",
        functions: &[],
        fake_load: FakeLoad::Reload,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "prim_net",
        modules: &["prim_net"],
        so_basename: "net",
        native_impl: "dreamvm-bif-inet",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: &[],
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
    NifInterception {
        package: "prim_socket",
        modules: &["prim_socket"],
        so_basename: "prim_socket",
        native_impl: "dreamvm-bif-inet",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        load_atoms: crate::prim_socket_load_atoms::PRIM_SOCKET_LOAD_ATOMS,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            version: "29.0.5",
        },
    },
];

inventory::collect!(NifInterception);

/// Iterate over all built-in and linked [`NifInterception`] declarations.
pub fn all() -> impl Iterator<Item = &'static NifInterception> {
    BUILT_IN_INTERCEPTIONS
        .iter()
        .chain(inventory::iter::<NifInterception>)
}

/// Look up an interception by `.so` basename (`erlang:load_nif/2`).
#[must_use]
pub fn by_basename(basename: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.so_basename == basename)
}

/// Look up an interception whose module set contains `module`.
#[must_use]
pub fn by_module(module: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.modules.contains(&module))
}

/// Module-keyed NIF interception emitted by `rustler::init!`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ModuleNifInterception {
    /// BEAM module whose `load_nif` commit is faked.
    pub module: &'static str,
    /// Declaring Cargo package name.
    pub native_impl: &'static str,
    /// Advisory package version metadata.
    pub verified_against: VerifiedAgainst,
}

inventory::collect!(ModuleNifInterception);

/// Look up the module-keyed interception registered for `module`, if any.
#[doc(hidden)]
#[must_use]
pub fn module_interception(module: &str) -> Option<&'static ModuleNifInterception> {
    inventory::iter::<ModuleNifInterception>().find(|i| i.module == module)
}

/// Whether the declaring crate linked at least one `#[bif]` under `interception.module`.
#[doc(hidden)]
#[must_use]
pub fn module_has_owned_native_bifs(interception: &ModuleNifInterception) -> bool {
    inventory::iter::<BifDeclaration>().any(|decl| {
        decl.module == interception.module && decl.native_impl == interception.native_impl
    })
}

fn cmp_dotted(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_dotted(a)?;
    let pb = parse_dotted(b)?;
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return Some(other),
        }
    }
    Some(Ordering::Equal)
}

fn parse_dotted(v: &str) -> Option<Vec<u64>> {
    v.split('.').map(|p| p.parse::<u64>().ok()).collect()
}
