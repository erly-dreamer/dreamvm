//! Metadata and link-time registry for NIF-backed packages implemented natively in DREAM.

use dreamvm_core_bif::BifDeclaration;

/// How `erlang:load_nif/2` answers for an intercepted library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeLoad {
    /// Report `ok`: the wrapper's `-on_load` treats the NIF as already installed.
    AlreadyLoaded,
    /// Report `{error, {reload, Module}}` (`prim_tty`).
    Reload,
}

/// Upstream package version and provenance recorded for an interception.
#[derive(Debug, Clone, Copy)]
pub struct VerifiedAgainst {
    /// Human-readable provenance shown by introspection.
    pub provenance: &'static str,
    /// Recorded upstream version shown by introspection.
    pub version: &'static str,
}

/// One intercepted NIF-backed package.
#[derive(Debug, Clone, Copy)]
pub struct NifInterception {
    /// Hex or OTP package name.
    pub package: &'static str,
    /// Module name(s) whose `.beam` load matches this interception.
    pub modules: &'static [&'static str],
    /// Library basename after stripping the path and a recognized
    /// `.so`, `.dll`, or `.dylib` suffix.
    pub so_basename: &'static str,
    /// Cargo package supplying the native functions.
    pub native_impl: &'static str,
    /// BIFs listed by this declaration. Built-in entries leave this empty;
    /// their functions are registered separately.
    pub functions: &'static [BifDeclaration],
    /// How `load_nif` responds for `so_basename`.
    pub fake_load: FakeLoad,
    /// Recorded upstream version and provenance.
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
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "zstd",
        modules: &["zstd"],
        so_basename: "zstd",
        native_impl: "dreamvm-bif-crypto",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "zlib",
        modules: &["zlib"],
        so_basename: "zlib",
        native_impl: "dreamvm-bif-stdlib",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "asn1",
        modules: &["asn1rt_nif"],
        so_basename: "asn1rt_nif",
        native_impl: "dreamvm-bif-stdlib",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "bcrypt_elixir",
        modules: &["Elixir.Bcrypt.Base"],
        so_basename: "bcrypt_nif",
        native_impl: "dreamvm-bif-crypto",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "hex bcrypt_elixir 3.3.2",
            version: "3.3.2",
        },
    },
    NifInterception {
        package: "argon2_elixir",
        modules: &["Elixir.Argon2.Base"],
        so_basename: "argon2_nif",
        native_impl: "dreamvm-bif-crypto",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "hex argon2_elixir 4.1.3",
            version: "4.1.3",
        },
    },
    NifInterception {
        package: "lazy_html",
        modules: &["Elixir.LazyHTML.NIF"],
        so_basename: "liblazy_html",
        native_impl: "dreamvm-bif-stdlib",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "hex lazy_html 0.1.14",
            version: "0.1.14",
        },
    },
    NifInterception {
        package: "prim_tty",
        modules: &["prim_tty"],
        so_basename: "prim_tty",
        native_impl: "dreamvm-bif-stdlib",
        functions: &[],
        fake_load: FakeLoad::Reload,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "prim_net",
        modules: &["prim_net"],
        so_basename: "net",
        native_impl: "dreamvm-bif-io",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
    NifInterception {
        package: "prim_socket",
        modules: &["prim_socket"],
        so_basename: "prim_socket",
        native_impl: "dreamvm-bif-io",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.1.2",
            version: "29.1.2",
        },
    },
];

inventory::collect!(NifInterception);

/// Iterate over package interceptions, with built-ins before linked
/// declarations. Module-keyed Rustler declarations use their own inventory.
pub fn all() -> impl Iterator<Item = &'static NifInterception> {
    BUILT_IN_INTERCEPTIONS
        .iter()
        .chain(inventory::iter::<NifInterception>)
}

/// Return the first package interception matching the normalized library basename.
#[must_use]
pub fn by_basename(basename: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.so_basename == basename)
}

/// Return the first package interception whose module set contains `module`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_interception_is_found_by_its_library_and_each_module() {
        for interception in all() {
            assert_eq!(
                by_basename(interception.so_basename).map(|found| found.package),
                Some(interception.package)
            );
            for module in interception.modules {
                assert_eq!(
                    by_module(module).map(|found| found.package),
                    Some(interception.package)
                );
            }
        }
        assert!(by_basename("no_such_nif").is_none());
        assert!(by_module("no_such_module").is_none());
    }

    #[test]
    fn no_library_or_module_is_intercepted_twice() {
        let mut libraries = std::collections::BTreeSet::new();
        let mut modules = std::collections::BTreeSet::new();
        for interception in all() {
            assert!(
                libraries.insert(interception.so_basename),
                "two interceptions claim {}",
                interception.so_basename
            );
            for module in interception.modules {
                assert!(modules.insert(*module), "two interceptions claim {module}");
            }
        }
        assert!(
            !libraries.is_empty(),
            "the built-in interceptions are listed"
        );
    }
}
