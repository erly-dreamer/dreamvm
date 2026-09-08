//! Metadata for NIF packages implemented inside DREAM.
//!
//! A hex/OTP package that ships a C/Rust `.so` for stock BEAM runs on DREAM
//! without changing its wrapper: DREAM supplies native Rust functions for the
//! package's functions, so the `.so` never needs to load. Two things have to
//! happen for the wrapper module to commit cleanly and then dispatch to those
//! kernels:
//!
//! 1. `erlang:load_nif/2` for the package's `.so` basename reports
//!    "already loaded" (or the module's own reload arm) instead of
//!    `{error, {load, not_supported}}`, so the wrapper's `-on_load` hook does
//!    not roll the module back. The MFA bodies are then served natively at the
//!    dispatch level (the `nif_start` -> `NifStartBifIntercept` IR rewrite and
//!    the module-scoped dispatch gates).
//! 2. The code server logs the interception when the wrapper loads, checks the
//!    wrapper version against the declared range, and exposes the package to
//!    native introspection.
//!
//! DREAM's built-in packages and registrations submitted by linked native
//! crates share the same lookups. Duplicate package names, wrapper modules, or
//! library basenames are rejected when a code server starts. Function dispatch
//! remains a separate table-construction concern; this metadata never adds a
//! per-call precedence check.

use std::cmp::Ordering;

/// How `erlang:load_nif/2` is answered for an intercepted package's `.so`.
///
/// A VM that cannot load native code normally returns
/// `{error, {load, not_supported}}` (the default for any basename not in the
/// registry). An intercepted package needs one of these instead so its wrapper
/// module commits with DREAM's native kernels live underneath.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeLoad {
    /// Report `ok`: the wrapper's `-on_load` treats the NIF as already
    /// installed and commits. Used by every package whose `on_load` returns (or
    /// bang-matches) the `load_nif` result (`crypto`, `zstd`, the password
    /// libs), and by `prim_socket`, whose `on_load` commits regardless but
    /// republishes the result as `socket:info()`'s `load_nif_result`.
    AlreadyLoaded,
    /// Report `{error, {reload, Module}}`: the module's `load/0` has a second
    /// clause that matches a reload result and succeeds, leaving DREAM's native
    /// BIFs as the live implementation (`prim_tty`).
    Reload,
}

/// The package version(s) an interception was validated against.
///
/// `provenance` is the human-readable label a `native_info` surface shows
/// (for example `"OTP 29.0.5"`, `"hex bcrypt_elixir 3.3.2"`). `min`/`max` bound
/// the validated version range for the drift check; today each interception is
/// pinned to a single validated version, so `min == max`, but the range shape
/// is what the design commits to (packages get validated across a span over
/// time).
#[derive(Debug, Clone, Copy)]
pub struct VerifiedAgainst {
    /// Human-readable provenance shown by introspection.
    pub provenance: &'static str,
    /// Inclusive lower bound of the validated version range (dotted-numeric).
    pub min: &'static str,
    /// Inclusive upper bound of the validated version range (dotted-numeric).
    pub max: &'static str,
}

impl VerifiedAgainst {
    /// Whether a loaded module's `vsn` sits outside the validated range.
    ///
    /// Returns `false` (no drift verdict) when `loaded_vsn` is not a
    /// dotted-numeric version, the common case, since an OTP/Elixir module
    /// with no explicit `-vsn` carries an MD5 fingerprint that cannot be
    /// range-checked. A drift check that cannot be made is not a drift:
    /// warn-not-fail, never a false alarm.
    pub fn is_drift(&self, loaded_vsn: &str) -> bool {
        matches!(
            (
                cmp_dotted(loaded_vsn, self.min),
                cmp_dotted(loaded_vsn, self.max),
            ),
            (Some(Ordering::Less), _) | (_, Some(Ordering::Greater))
        )
    }
}

/// One intercepted NIF-backed package.
///
/// `modules` are the Erlang/Elixir module names whose `.beam` load triggers the
/// boot-time collision announcement and the drift check; `so_basename` is the
/// `.so` library name `load_nif` fakes. For OTP-shipped packages these coincide
/// (`crypto`/`crypto`); for the Elixir password libs the wrapper module and the
/// `.so` differ (`Elixir.Bcrypt.Base` / `bcrypt_nif`).
#[derive(Debug, Clone, Copy)]
pub struct NifInterception {
    /// The hex/OTP package this interception stands in for (introspection).
    pub package: &'static str,
    /// The module name(s) whose `.beam` load collides with the interception.
    pub modules: &'static [&'static str],
    /// The `.so` basename `erlang:load_nif/2` reports as intercepted.
    pub so_basename: &'static str,
    /// The DREAM crate supplying the native kernels.
    pub native_impl: &'static str,
    /// The complete `#[bif]` surface that implements the wrapper.
    ///
    /// Linked native crates fill this with the `*_BIF` constants generated by
    /// `#[bif]`. DREAM's central built-in entries use the OTP gap and
    /// differential gates for their first-party coverage instead.
    pub functions: &'static [dreamvm_error::BifDeclaration],
    /// How `load_nif` is answered for `so_basename`.
    pub fake_load: FakeLoad,
    /// The package version(s) the interception was validated against.
    pub verified_against: VerifiedAgainst,
}

/// Declare an unchanged NIF wrapper package implemented by a linked Rust crate.
///
/// Application authors normally use the re-export from `dreamvm-native` and
/// list the `*_BIF` constants generated by `#[bif]`:
///
/// ```ignore
/// register_nif_interception! {
///     package: "counter",
///     modules: ["Elixir.Counter.Native"],
///     library: "counter_nif",
///     functions: [ADD_BIF, RESET_BIF],
///     load: already_loaded,
///     verified: {
///         min: "1.0.0",
///         max: "1.0.0",
///         provenance: "counter 1.0.0",
///     },
/// }
/// ```
///
/// The constants keep this declaration tied to the `#[bif]` MFAs without
/// repeating strings or arities. DREAM rejects startup when the list contains
/// a function from another crate or wrapper module, omits a linked BIF in one
/// of the wrapper modules, or names a descriptor that was not linked.
#[macro_export]
macro_rules! register_nif_interception {
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        functions: [$($function:path),+ $(,)?],
        load: already_loaded,
        verified: {
            min: $min:literal,
            max: $max:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library, [$($function),+],
            $crate::nif_interception::FakeLoad::AlreadyLoaded,
            $min, $max, $provenance
        );
    };
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        functions: [$($function:path),+ $(,)?],
        load: reload,
        verified: {
            min: $min:literal,
            max: $max:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library, [$($function),+],
            $crate::nif_interception::FakeLoad::Reload,
            $min, $max, $provenance
        );
    };
    (@submit
        $package:literal, [$($module:literal),+], $library:literal,
        [$($function:path),+],
        $fake_load:expr, $min:literal, $max:literal, $provenance:literal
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
                    min: $min,
                    max: $max,
                },
            }
        }
    };
}

/// NIF-backed packages implemented by DREAM itself. Linked application crates
/// add their entries through the public SDK registration macro.
pub static BUILT_IN_INTERCEPTIONS: &[NifInterception] = &[
    NifInterception {
        package: "crypto",
        modules: &["crypto"],
        so_basename: "crypto",
        native_impl: "dreamvm-bif-crypto",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            min: "29.0.5",
            max: "29.0.5",
        },
    },
    NifInterception {
        package: "zstd",
        modules: &["zstd"],
        so_basename: "zstd",
        native_impl: "dreamvm-bif-zstd",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            min: "29.0.5",
            max: "29.0.5",
        },
    },
    NifInterception {
        package: "asn1",
        modules: &["asn1rt_nif"],
        so_basename: "asn1rt_nif",
        native_impl: "dreamvm-bif-asn1",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            min: "29.0.5",
            max: "29.0.5",
        },
    },
    NifInterception {
        package: "bcrypt_elixir",
        modules: &["Elixir.Bcrypt.Base"],
        so_basename: "bcrypt_nif",
        native_impl: "dreamvm-bif-password",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "hex bcrypt_elixir 3.3.2",
            min: "3.3.2",
            max: "3.3.2",
        },
    },
    NifInterception {
        package: "argon2_elixir",
        modules: &["Elixir.Argon2.Base"],
        so_basename: "argon2_nif",
        native_impl: "dreamvm-bif-password",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "hex argon2_elixir 4.1.3",
            min: "4.1.3",
            max: "4.1.3",
        },
    },
    NifInterception {
        package: "prim_tty",
        modules: &["prim_tty"],
        so_basename: "prim_tty",
        native_impl: "dreamvm-bif-erlang",
        functions: &[],
        fake_load: FakeLoad::Reload,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            min: "29.0.5",
            max: "29.0.5",
        },
    },
    // `prim_socket`'s `on_load/1` commits either way -- it stores the load
    // result and then runs `init()`, which returns `ok`. What the result
    // changes is what the module REPORTS: `prim_socket:info()` (and through it
    // `socket:info()`) publishes it as `load_nif_result`, and OTP's own socket
    // suites read that key to decide whether an esock backend exists at all.
    // DREAM's esock backend does exist -- `dreamvm-bif-inet`'s `prim_socket`
    // BIFs open, bind, send and receive real sockets -- so
    // `{error, {load, not_supported}}` was a false negative that skipped every
    // `socket_*_SUITE`.
    NifInterception {
        package: "prim_socket",
        modules: &["prim_socket"],
        so_basename: "prim_socket",
        native_impl: "dreamvm-bif-inet",
        functions: &[],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.5",
            min: "29.0.5",
            max: "29.0.5",
        },
    },
];

inventory::collect!(NifInterception);

/// All built-in and linked interception declarations.
pub fn all() -> impl Iterator<Item = &'static NifInterception> {
    BUILT_IN_INTERCEPTIONS
        .iter()
        .chain(inventory::iter::<NifInterception>)
}

/// The interception for a `.so` basename, if any: the `load_nif` lookup.
pub fn by_basename(basename: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.so_basename == basename)
}

/// The interception whose intercepted-module set contains `module`, if any:
/// the boot-time collision and drift lookup.
pub fn by_module(module: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.modules.contains(&module))
}

/// A module-keyed NIF interception: the drop-in-shim counterpart to
/// [`NifInterception`].
///
/// A basename-keyed [`NifInterception`] answers `load_nif` for a `.so` whose
/// name and full `#[bif]` function set are known at registration time: the
/// curated OTP-NIF replacements, and `register_nif_interception!` declarations
/// that list every generated `*_BIF`. The `rustler` drop-in shim can supply
/// neither. `rustler::init!("Mod")` names only the BEAM module; there is no
/// `.so` basename (nothing is loaded) and no enumerated function list.
///
/// So this variant keys purely on the module. It is intentionally exempt from
/// the exact function-coverage check [`NifInterception`] undergoes
/// (`validate_function_coverage`): the module's functions are the `#[bif]`s the
/// shim's `#[nif]` lowering compiled into this DREAM build, discovered from the
/// linked [`BifDeclaration`](dreamvm_error::BifDeclaration) inventory at load
/// time (see [`module_has_owned_native_bifs`]) rather than enumerated here.
///
/// ## Trust model
///
/// Faking module `M`'s `load_nif` is sound because `M`'s functions are
/// natively registered `#[bif]`s compiled into this DREAM executable (the
/// developer's own code, confirmed present before the fake fires), not an
/// untrusted `.so` being loaded. Consequences:
///
/// - No `.so` loads, so the `.so` basename is irrelevant (a curated
///   [`NifInterception`] keys on it precisely because a real `.so` exists on
///   stock BEAM; here there is nothing to key on).
/// - A permissive version range is correct: this is the user's own crate built
///   in the same compilation, not a curated stand-in for a third-party OTP NIF
///   whose ABI could drift, so there is no external version to range-check.
/// - The fake is narrowly triggered: the declaring crate must link an owned
///   `#[bif]`, automatic resource declaration, or explicit load callback. A
///   bare empty `init!` gets `{error, {load, not_supported}}`.
///
/// # Rustler compatibility only
///
/// This module-keyed form exists only because Rustler's `init!` declaration
/// does not enumerate a library basename or function set. DREAM-native code
/// should declare a basename-keyed [`NifInterception`] with
/// `register_nif_interception!`. The public fields are cross-crate proc-macro
/// plumbing and should not be constructed by application code.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct ModuleNifInterception {
    /// Rustler compatibility key: the BEAM module whose `load_nif` commit is
    /// faked. Generated Rustler code supplies this field.
    pub module: &'static str,
    /// Rustler compatibility owner. Generated Rustler code supplies this
    /// field; DREAM-native registrations use [`NifInterception`].
    pub native_impl: &'static str,
    /// Optional Rustler load callback erased to DREAM's registration substrate.
    ///
    /// Automatic resource declarations are staged before this callback runs.
    /// The interpreter invokes it outside the code-server lock and publishes
    /// its transaction only when it returns `true` without panicking.
    pub load: Option<ModuleNifLoadCallback>,
    /// The package version(s) the Rustler shim consumer declared. Advisory
    /// only for a module-keyed interception (nothing external to range-check).
    pub verified_against: VerifiedAgainst,
}

/// Erased load callback generated by the Rustler shim's `init!` macro.
///
/// The process capability represents the real caller of `load_nif/2`, matching
/// OTP's `erts_pre_nif` load path. It is valid only for this callback and is
/// deliberately narrower than a general process environment.
///
/// Rustler compatibility seam. DREAM-native initialization should use its
/// explicit runtime assembly or basename-keyed [`NifInterception`] rather than
/// implement this callback type.
#[doc(hidden)]
pub type ModuleNifLoadCallback = fn(
    &mut dreamvm_resources::NativeResourceTransaction,
    &std::sync::Arc<dreamvm_resources::NativeResourceDomain>,
    &mut dyn dreamvm_resources::NativeLoadTimeslice,
    &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
    dreamvm_term::Term,
) -> bool;

/// Erased selected load callback generated by the Rustler shim's `init!`
/// macro.
///
/// The semantic document owns no process or storage capability. The callback
/// may retain values only inside its branded call arena and returns a scalar
/// acceptance decision.
#[doc(hidden)]
pub type SelectedModuleNifLoadCallback = fn(
    &mut dreamvm_resources::NativeResourceTransaction,
    &std::sync::Arc<dreamvm_resources::NativeResourceDomain>,
    &mut dyn dreamvm_resources::NativeLoadTimeslice,
    &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
    dreamvm_bif_traits::NifLoadTermDocument,
) -> bool;

/// Source-free callback half of one generated Rustler module interception.
///
/// This lives in a separate inventory record so the longstanding
/// `ModuleNifInterception` shape and DREAM-native test declarations remain
/// unchanged. Lookup joins both immutable records by module and native crate.
#[doc(hidden)]
pub struct SelectedModuleNifLoadInterception {
    /// BEAM module named by the matching Rustler `init!` declaration.
    pub module: &'static str,
    /// Native crate that owns the matching module interception.
    pub native_impl: &'static str,
    /// Source-free selected callback.
    pub load: SelectedModuleNifLoadCallback,
}

inventory::collect!(SelectedModuleNifLoadInterception);

/// Resolve the selected callback paired with one exact module interception.
#[doc(hidden)]
pub fn selected_module_load_callback(
    interception: &ModuleNifInterception,
) -> Option<SelectedModuleNifLoadCallback> {
    inventory::iter::<SelectedModuleNifLoadInterception>()
        .find(|selected| {
            selected.module == interception.module
                && selected.native_impl == interception.native_impl
        })
        .map(|selected| selected.load)
}

inventory::collect!(ModuleNifInterception);

/// The module-keyed interception for `module`, if a drop-in shim registered one.
///
/// Rustler compatibility seam. Native code should use the basename-keyed
/// [`interception`] lookup and [`NifInterception`] declarations.
#[doc(hidden)]
pub fn module_interception(module: &str) -> Option<&'static ModuleNifInterception> {
    inventory::iter::<ModuleNifInterception>().find(|i| i.module == module)
}

/// Whether the declaring crate linked at least one `#[bif]` under the
/// intercepted module.
///
/// The narrow trigger for a module-keyed `load_nif` fake (see
/// [`ModuleNifInterception`]): DREAM reports a module's NIF as loaded only when
/// the exact native implementation that submitted `init!` also supplied a
/// linked function. A different crate's BIF under the same BEAM module cannot
/// validate the declaration.
///
/// Rustler compatibility seam. Native registrations use
/// [`NifInterception::functions`] and the normal coverage validator.
#[doc(hidden)]
pub fn module_has_owned_native_bifs(interception: &ModuleNifInterception) -> bool {
    inventory::iter::<dreamvm_error::BifDeclaration>().any(|decl| {
        decl.module == interception.module && decl.native_impl == interception.native_impl
    })
}

/// Whether the declaring crate linked an automatic resource declaration for
/// this exact module owner.
///
/// Rustler compatibility seam. DREAM-native resources use
/// [`dreamvm_resources::Resource`] rather than module-keyed load emulation.
#[doc(hidden)]
pub fn module_has_owned_native_resources(interception: &ModuleNifInterception) -> bool {
    inventory::iter::<dreamvm_resources::NativeResourceDeclaration>().any(|declaration| {
        declaration.module == interception.module
            && declaration.native_impl == interception.native_impl
    })
}

/// Whether a declaration has any linked surface that makes faking load sound.
///
/// Rustler compatibility seam used by module-keyed load emulation. Native
/// registrations use [`NifInterception`] validation.
#[doc(hidden)]
pub fn module_has_owned_native_surface(interception: &ModuleNifInterception) -> bool {
    module_has_owned_native_bifs(interception)
        || module_has_owned_native_resources(interception)
        || interception.load.is_some()
}

/// An invalid link-time interception declaration.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum RegistryError {
    /// Two packages claim the same registry key.
    #[error("duplicate NIF interception {kind} {value:?}: declared by {first:?} and {second:?}")]
    Duplicate {
        kind: &'static str,
        value: &'static str,
        first: &'static str,
        second: &'static str,
    },
    /// A function constant came from a different native crate.
    #[error(
        "NIF interception package {package:?} is declared by {native_impl:?}, but function \
         `{function}` belongs to {function_impl:?}; list only *_BIF constants generated in the \
         declaring crate"
    )]
    ForeignFunction {
        package: &'static str,
        native_impl: &'static str,
        function: dreamvm_error::BifDeclaration,
        function_impl: &'static str,
    },
    /// A listed BIF belongs to a module the wrapper declaration does not name.
    #[error(
        "NIF interception package {package:?} lists native function `{function}`, but its wrapper \
         modules are {modules:?}; fix the #[bif(module = ...)] value or the interception's modules"
    )]
    FunctionOutsideWrapper {
        package: &'static str,
        function: dreamvm_error::BifDeclaration,
        modules: &'static [&'static str],
    },
    /// The same generated function descriptor was listed twice.
    #[error(
        "NIF interception package {package:?} lists native function `{function}` more than once"
    )]
    DuplicateFunction {
        package: &'static str,
        function: dreamvm_error::BifDeclaration,
    },
    /// A hand-built descriptor did not correspond to linked `#[bif]` output.
    #[error(
        "NIF interception package {package:?} lists `{function}`, but no matching #[bif] \
         declaration was linked; use the *_BIF constant generated by #[bif]"
    )]
    MissingFunction {
        package: &'static str,
        function: dreamvm_error::BifDeclaration,
    },
    /// A BIF in an intercepted module was omitted from the declared surface.
    #[error(
        "NIF interception package {package:?} does not list linked native function `{function}`; \
         add its generated *_BIF constant to functions"
    )]
    UnlistedFunction {
        package: &'static str,
        function: dreamvm_error::BifDeclaration,
    },
}

/// Check registry uniqueness and exact native-function coverage.
///
/// [`CodeServer::new`](crate::CodeServer::new) runs this before module loading.
/// Invalid declarations are a linked-application configuration error, not a
/// precedence rule: DREAM never silently chooses one implementation.
pub(crate) fn validate() -> Result<(), RegistryError> {
    let mut entries: Vec<_> = all().collect();
    entries.sort_unstable_by_key(|entry| (entry.package, entry.native_impl));
    validate_entries(entries)?;

    let mut linked_entries: Vec<_> = inventory::iter::<NifInterception>().collect();
    linked_entries.sort_unstable_by_key(|entry| (entry.package, entry.native_impl));
    let mut functions: Vec<_> = inventory::iter::<dreamvm_error::BifDeclaration>()
        .copied()
        .collect();
    functions.sort_unstable();
    validate_function_coverage(linked_entries, &functions)?;

    validate_module_interceptions(inventory::iter::<ModuleNifInterception>(), all())
}

/// Check module-keyed interceptions for uniqueness and non-overlap with the
/// basename-keyed set.
///
/// Two shims claiming the same module, or a module claimed by both a
/// basename-keyed and a module-keyed interception, is a linked-application
/// configuration error: DREAM must never silently choose one native
/// implementation over another for the same module.
fn validate_module_interceptions(
    module_entries: impl IntoIterator<Item = &'static ModuleNifInterception>,
    basename_entries: impl IntoIterator<Item = &'static NifInterception>,
) -> Result<(), RegistryError> {
    use std::collections::BTreeMap;

    let mut basename_modules: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for entry in basename_entries {
        for module in entry.modules {
            basename_modules.insert(module, entry.native_impl);
        }
    }

    let mut seen: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    for entry in module_entries {
        if let Some(first) = basename_modules.get(entry.module) {
            return Err(RegistryError::Duplicate {
                kind: "wrapper module",
                value: entry.module,
                first,
                second: entry.native_impl,
            });
        }
        if let Some(first) = seen.insert(entry.module, entry.native_impl) {
            return Err(RegistryError::Duplicate {
                kind: "module interception",
                value: entry.module,
                first,
                second: entry.native_impl,
            });
        }
    }
    Ok(())
}

fn validate_entries(
    entries: impl IntoIterator<Item = &'static NifInterception>,
) -> Result<(), RegistryError> {
    use std::collections::BTreeMap;

    fn insert_unique(
        seen: &mut BTreeMap<&'static str, &'static str>,
        kind: &'static str,
        value: &'static str,
        owner: &'static str,
    ) -> Result<(), RegistryError> {
        if let Some(first) = seen.insert(value, owner) {
            return Err(RegistryError::Duplicate {
                kind,
                value,
                first,
                second: owner,
            });
        }
        Ok(())
    }

    let mut packages = BTreeMap::new();
    let mut modules = BTreeMap::new();
    let mut basenames = BTreeMap::new();
    for entry in entries {
        insert_unique(&mut packages, "package", entry.package, entry.native_impl)?;
        insert_unique(
            &mut basenames,
            "library basename",
            entry.so_basename,
            entry.native_impl,
        )?;
        for module in entry.modules {
            insert_unique(&mut modules, "wrapper module", module, entry.native_impl)?;
        }
    }
    Ok(())
}

fn validate_function_coverage(
    entries: impl IntoIterator<Item = &'static NifInterception>,
    linked_functions: &[dreamvm_error::BifDeclaration],
) -> Result<(), RegistryError> {
    use std::collections::BTreeSet;

    let available: BTreeSet<_> = linked_functions.iter().copied().collect();
    for entry in entries {
        let mut declared = BTreeSet::new();
        for &function in entry.functions {
            if function.native_impl != entry.native_impl {
                return Err(RegistryError::ForeignFunction {
                    package: entry.package,
                    native_impl: entry.native_impl,
                    function,
                    function_impl: function.native_impl,
                });
            }
            if !entry.modules.contains(&function.module) {
                return Err(RegistryError::FunctionOutsideWrapper {
                    package: entry.package,
                    function,
                    modules: entry.modules,
                });
            }
            if !declared.insert(function) {
                return Err(RegistryError::DuplicateFunction {
                    package: entry.package,
                    function,
                });
            }
            if !available.contains(&function) {
                return Err(RegistryError::MissingFunction {
                    package: entry.package,
                    function,
                });
            }
        }

        for &function in linked_functions.iter().filter(|function| {
            function.native_impl == entry.native_impl && entry.modules.contains(&function.module)
        }) {
            if !declared.contains(&function) {
                return Err(RegistryError::UnlistedFunction {
                    package: entry.package,
                    function,
                });
            }
        }
    }
    Ok(())
}

/// Extract a comparable version string from a module's `vsn` attribute.
///
/// The Attr chunk is a `[{Key, Value}]` proplist held as one root in the
/// module's portable term image. Reading that image directly keeps metadata
/// observation independent of a VM, process heap, or activated generation.
///
/// A missing Attr chunk, a locus branded for another image, or a non-ETF
/// image entry has no comparable version. Those malformed states stay silent
/// instead of fabricating a drift verdict.
pub(crate) fn vsn_from_module(module: &dreamvm_ir::DreamModule) -> Option<String> {
    match module.literal_image.get(module.metadata.attributes?)? {
        dreamvm_ir::PortableModuleTermRef::Etf(attributes) => vsn_from_attributes(attributes),
        dreamvm_ir::PortableModuleTermRef::LocalFun(_) => None,
    }
}

/// Read the first `vsn` value from an Attr proplist.
fn vsn_from_attributes(attributes: &erly_etf::Term) -> Option<String> {
    let erly_etf::Term::List { elements, tail } = attributes else {
        return None;
    };
    if !matches!(**tail, erly_etf::Term::Nil) {
        return None;
    }
    elements
        .iter()
        .find_map(|entry| match entry {
            erly_etf::Term::Tuple(pair) if pair.len() == 2 => {
                matches!(&pair[0], erly_etf::Term::Atom(key) if key.as_str() == "vsn")
                    .then(|| &pair[1])
            }
            _ => None,
        })
        .and_then(vsn_value_to_string)
}

/// Render a `vsn` attribute value as a version string.
///
/// The compiler stores a `-vsn(...)` value verbatim when it is already a list
/// and wraps it in a one-element list otherwise, so both `{vsn, "1.2.3"}` and
/// `{vsn, [<<"1.2.3">>]}` reach here. The binary form is what every Elixir
/// module carries: `@vsn "1.2.3"` is an Elixir string, that is, a binary
/// (verified on OTP 29.0.5 / Elixir 1.20.3 -- `-vsn("1.2.3")` yields
/// `[{vsn,"1.2.3"}]`, `-vsn(<<"4.5.6">>)` and `@vsn "7.8.9"` both yield
/// `[{vsn,[<<"...">>]}]`). Decoding only the charlist form left every
/// Elixir-compiled NIF module without a comparable version, silently skipping
/// the drift check.
///
/// Any other shape, including the implicit MD5 integer, a list-wrapped
/// integer, or a non-UTF-8 binary, is not a comparable version.
fn vsn_value_to_string(value: &erly_etf::Term) -> Option<String> {
    if let Some(version) = version_text(value) {
        return Some(version);
    }
    match value {
        erly_etf::Term::List { elements, tail }
            if elements.len() == 1 && matches!(**tail, erly_etf::Term::Nil) =>
        {
            version_text(&elements[0])
        }
        _ => None,
    }
}

/// Decode a version string held as either a charlist or a UTF-8 binary.
fn version_text(term: &erly_etf::Term) -> Option<String> {
    if let erly_etf::Term::Binary(bytes) = term {
        return std::str::from_utf8(bytes).ok().map(str::to_owned);
    }
    charlist(term)
}

/// Decode a proper list of codepoints into a `String`, or `None`.
fn charlist(term: &erly_etf::Term) -> Option<String> {
    match term {
        erly_etf::Term::Nil => Some(String::new()),
        erly_etf::Term::List { elements, tail } if matches!(**tail, erly_etf::Term::Nil) => {
            elements.iter().map(codepoint).collect()
        }
        _ => None,
    }
}

fn codepoint(term: &erly_etf::Term) -> Option<char> {
    let value = match term {
        erly_etf::Term::SmallInteger(value) => u32::from(*value),
        erly_etf::Term::Integer(value) => u32::try_from(*value).ok()?,
        _ => return None,
    };
    char::from_u32(value)
}

/// Compare two dotted-numeric version strings (`"3.3.2"` vs `"3.3.10"`),
/// component by component, treating a missing component as `0`. Returns `None`
/// if either side is not dotted-numeric (so the caller declines to judge).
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

#[cfg(test)]
mod tests {
    use super::*;

    fn list(elements: Vec<erly_etf::Term>) -> erly_etf::Term {
        erly_etf::Term::List {
            elements,
            tail: Box::new(erly_etf::Term::Nil),
        }
    }

    fn charlist_term(text: &str) -> erly_etf::Term {
        list(text.bytes().map(erly_etf::Term::SmallInteger).collect())
    }

    fn attributes_with_vsn(value: erly_etf::Term) -> erly_etf::Term {
        list(vec![erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(b"vsn").expect("ascii atom")),
            value,
        ])])
    }

    /// The three shapes a `vsn` attribute actually arrives in, verified on
    /// OTP 29.0.5 / Elixir 1.20.3: `-vsn("1.2.3")` is stored verbatim because
    /// it is already a list; `-vsn(<<"4.5.6">>)` and Elixir's `@vsn "7.8.9"`
    /// (an Elixir string is a binary) are wrapped in a one-element list.
    /// Decoding only the charlist form left every Elixir NIF module without a
    /// comparable version, so the drift check never fired for them.
    #[test]
    fn vsn_decodes_charlist_and_binary_attribute_values() {
        assert_eq!(
            vsn_from_attributes(&attributes_with_vsn(charlist_term("1.2.3"))),
            Some("1.2.3".to_owned())
        );
        assert_eq!(
            vsn_from_attributes(&attributes_with_vsn(list(vec![erly_etf::Term::Binary(
                b"4.5.6".to_vec(),
            )]))),
            Some("4.5.6".to_owned())
        );
    }

    /// A module with no `-vsn` directive carries its MD5 as a 128-bit integer
    /// (`no_vsn:module_info(attributes)` on OTP 29.0.5 yields
    /// `[{vsn,[274113822941274235462029125469797555956]}]`), which is not a
    /// comparable version; nor is a non-UTF-8 binary. Both stay silent rather
    /// than fabricating one.
    #[test]
    fn vsn_rejects_values_that_are_not_version_strings() {
        let md5 = erly_etf::Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![1],
        });
        assert_eq!(
            vsn_from_attributes(&attributes_with_vsn(list(vec![md5]))),
            None
        );
        assert_eq!(
            vsn_from_attributes(&attributes_with_vsn(list(vec![erly_etf::Term::Binary(
                vec![0xff, 0xfe],
            )]))),
            None
        );

        let improper_attributes = erly_etf::Term::List {
            elements: vec![erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(b"vsn").expect("ascii atom")),
                charlist_term("1.2.3"),
            ])],
            tail: Box::new(erly_etf::Term::SmallInteger(1)),
        };
        assert_eq!(vsn_from_attributes(&improper_attributes), None);
    }

    /// Freeze DREAM's built-in `load_nif` behavior. Application registrations
    /// are tested by their linked consumers instead.
    #[test]
    fn registry_matches_shipped_set() {
        let mut already: Vec<&str> = all()
            .filter(|i| i.fake_load == FakeLoad::AlreadyLoaded)
            .map(|i| i.so_basename)
            .collect();
        already.sort_unstable();
        assert_eq!(
            already,
            [
                "argon2_nif",
                "asn1rt_nif",
                "bcrypt_nif",
                "crypto",
                "prim_socket",
                "zstd"
            ]
        );

        let reload: Vec<&str> = all()
            .filter(|i| i.fake_load == FakeLoad::Reload)
            .map(|i| i.so_basename)
            .collect();
        assert_eq!(reload, ["prim_tty"]);
    }

    /// Every entry is reachable by both lookup keys, and the two keys agree.
    #[test]
    fn lookups_are_consistent() {
        for i in all() {
            assert_eq!(
                by_basename(i.so_basename).map(|e| e.package),
                Some(i.package)
            );
            for m in i.modules {
                assert_eq!(by_module(m).map(|e| e.package), Some(i.package));
            }
        }
        assert!(by_basename("definitely_not_a_nif").is_none());
        assert!(by_module("gen_server").is_none());
    }

    #[test]
    fn duplicate_registration_keys_fail_loudly() {
        static ONE: NifInterception = NifInterception {
            package: "same-package",
            modules: &["one_wrapper"],
            so_basename: "one_nif",
            native_impl: "first-crate",
            functions: &[],
            fake_load: FakeLoad::AlreadyLoaded,
            verified_against: VerifiedAgainst {
                provenance: "test 1.0.0",
                min: "1.0.0",
                max: "1.0.0",
            },
        };
        static TWO: NifInterception = NifInterception {
            package: "same-package",
            modules: &["two_wrapper"],
            so_basename: "two_nif",
            native_impl: "second-crate",
            functions: &[],
            fake_load: FakeLoad::AlreadyLoaded,
            verified_against: VerifiedAgainst {
                provenance: "test 1.0.0",
                min: "1.0.0",
                max: "1.0.0",
            },
        };

        let error = validate_entries([&ONE, &TWO]).unwrap_err();
        assert_eq!(
            error,
            RegistryError::Duplicate {
                kind: "package",
                value: "same-package",
                first: "first-crate",
                second: "second-crate",
            }
        );
    }

    const ECHO: dreamvm_error::BifDeclaration = dreamvm_error::BifDeclaration {
        module: "Elixir.Covered.Native",
        function: "echo",
        arity: 1,
        native_impl: "covered-native",
    };
    const VERSION: dreamvm_error::BifDeclaration = dreamvm_error::BifDeclaration {
        module: "Elixir.Covered.Native",
        function: "version",
        arity: 0,
        native_impl: "covered-native",
    };
    static COVERED: NifInterception = NifInterception {
        package: "covered",
        modules: &["Elixir.Covered.Native"],
        so_basename: "covered_nif",
        native_impl: "covered-native",
        functions: &[ECHO, VERSION],
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "covered 1.0.0",
            min: "1.0.0",
            max: "1.0.0",
        },
    };

    #[test]
    fn exact_function_coverage_is_valid() {
        validate_function_coverage([&COVERED], &[VERSION, ECHO]).unwrap();
    }

    #[test]
    fn wrapper_module_mismatch_names_both_values() {
        const WRONG_MODULE: dreamvm_error::BifDeclaration = dreamvm_error::BifDeclaration {
            module: "Elixir.Wrong.Native",
            ..ECHO
        };
        static MISMATCHED: NifInterception = NifInterception {
            functions: &[WRONG_MODULE],
            ..COVERED
        };

        let error = validate_function_coverage([&MISMATCHED], &[WRONG_MODULE]).unwrap_err();
        assert_eq!(
            error,
            RegistryError::FunctionOutsideWrapper {
                package: "covered",
                function: WRONG_MODULE,
                modules: &["Elixir.Covered.Native"],
            }
        );
        assert!(error.to_string().contains("fix the #[bif(module = ...)]"));
    }

    #[test]
    fn omitted_native_function_fails_exact_coverage() {
        static INCOMPLETE: NifInterception = NifInterception {
            functions: &[ECHO],
            ..COVERED
        };

        let error = validate_function_coverage([&INCOMPLETE], &[ECHO, VERSION]).unwrap_err();
        assert_eq!(
            error,
            RegistryError::UnlistedFunction {
                package: "covered",
                function: VERSION,
            }
        );
        assert!(
            error
                .to_string()
                .contains("add its generated *_BIF constant")
        );
    }

    static SHIM_ONE: ModuleNifInterception = ModuleNifInterception {
        module: "Elixir.Ported.Native",
        native_impl: "first-shim",
        load: None,
        verified_against: VerifiedAgainst {
            provenance: "shim 1.0.0",
            min: "1.0.0",
            max: "1.0.0",
        },
    };

    #[test]
    fn disjoint_module_interception_is_valid() {
        validate_module_interceptions([&SHIM_ONE], [&COVERED]).unwrap();
    }

    #[test]
    fn module_interception_colliding_with_basename_module_fails() {
        static COLLIDING: ModuleNifInterception = ModuleNifInterception {
            module: "Elixir.Covered.Native",
            native_impl: "shim-crate",
            ..SHIM_ONE
        };

        let error = validate_module_interceptions([&COLLIDING], [&COVERED]).unwrap_err();
        assert_eq!(
            error,
            RegistryError::Duplicate {
                kind: "wrapper module",
                value: "Elixir.Covered.Native",
                first: "covered-native",
                second: "shim-crate",
            }
        );
    }

    #[test]
    fn two_shims_claiming_the_same_module_fail() {
        static SECOND: ModuleNifInterception = ModuleNifInterception {
            native_impl: "second-shim",
            ..SHIM_ONE
        };

        let error = validate_module_interceptions([&SHIM_ONE, &SECOND], [&COVERED]).unwrap_err();
        assert_eq!(
            error,
            RegistryError::Duplicate {
                kind: "module interception",
                value: "Elixir.Ported.Native",
                first: "first-shim",
                second: "second-shim",
            }
        );
    }

    #[test]
    fn module_native_bif_probe_has_no_false_positive() {
        // A module name no linked #[bif] could carry -> the narrow trigger stays
        // shut, so a bare `init!` with no `#[nif]` never gets a faked load.
        static MISSING: ModuleNifInterception = ModuleNifInterception {
            module: "Elixir.Definitely.Not.A.Native.Module.XYZ",
            native_impl: "missing-native",
            load: None,
            verified_against: VerifiedAgainst {
                provenance: "test",
                min: "0",
                max: "0",
            },
        };
        assert!(!module_has_owned_native_bifs(&MISSING));
    }

    #[test]
    fn drift_only_fires_outside_the_range() {
        let v = VerifiedAgainst {
            provenance: "hex bcrypt_elixir 3.3.2",
            min: "3.3.2",
            max: "3.3.2",
        };
        assert!(v.is_drift("0.0.1"), "older vsn drifts");
        assert!(v.is_drift("3.4.0"), "newer vsn drifts");
        assert!(!v.is_drift("3.3.2"), "the validated vsn does not drift");
        // An MD5/opaque vsn is not range-checkable -- no false alarm.
        assert!(!v.is_drift("270534...md5..."), "opaque vsn is silent");
        assert!(!v.is_drift(""), "empty vsn is silent");
    }

    #[test]
    fn dotted_compare_is_numeric_not_lexical() {
        // "3.3.10" > "3.3.2" numerically (a lexical compare would get this wrong).
        assert_eq!(cmp_dotted("3.3.10", "3.3.2"), Some(Ordering::Greater));
        assert_eq!(cmp_dotted("3.3", "3.3.0"), Some(Ordering::Equal));
        assert_eq!(cmp_dotted("29.0.5", "29.0.5"), Some(Ordering::Equal));
        assert_eq!(cmp_dotted("md5", "1.0.0"), None);
    }
}
