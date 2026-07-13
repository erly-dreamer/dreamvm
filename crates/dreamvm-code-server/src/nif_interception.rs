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
/// `{error, {load, not_supported}}` (the default for any basename NOT in the
/// registry). An intercepted package needs one of these instead so its wrapper
/// module commits with DREAM's native kernels live underneath.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeLoad {
    /// Report `ok` -- the wrapper's `-on_load` treats the NIF as already
    /// installed and commits. Used by every package whose `on_load` returns (or
    /// bang-matches) the `load_nif` result (`crypto`, `zstd`, the password
    /// libs).
    AlreadyLoaded,
    /// Report `{error, {reload, Module}}` -- the module's `load/0` has a second
    /// clause that matches a reload result and succeeds, leaving DREAM's native
    /// BIFs as the live implementation (`prim_tty`).
    Reload,
}

/// The package version(s) an interception was validated against.
///
/// `provenance` is the human-readable label a `native_info` surface shows
/// (e.g. `"OTP 29.0.1"`, `"hex bcrypt_elixir 3.3.2"`). `min`/`max` bound the
/// validated version range for the drift check; today each interception is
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
    /// Whether a loaded module's `vsn` sits OUTSIDE the validated range.
    ///
    /// Returns `false` (no drift verdict) when `loaded_vsn` is not a
    /// dotted-numeric version -- the common case, since an OTP/Elixir module
    /// with no explicit `-vsn` carries an MD5 fingerprint we cannot range-check.
    /// A drift check we cannot make is not a drift: warn-not-fail, never a false
    /// alarm.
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
    /// How `load_nif` is answered for `so_basename`.
    pub fake_load: FakeLoad,
    /// The package version(s) the interception was validated against.
    pub verified_against: VerifiedAgainst,
}

/// Declare an unchanged NIF wrapper package implemented by a linked Rust crate.
///
/// Application authors normally use the re-export from `dreamvm-native`.
#[macro_export]
macro_rules! register_nif_interception {
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        load: already_loaded,
        verified: {
            min: $min:literal,
            max: $max:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library,
            $crate::nif_interception::FakeLoad::AlreadyLoaded,
            $min, $max, $provenance
        );
    };
    (
        package: $package:literal,
        modules: [$($module:literal),+ $(,)?],
        library: $library:literal,
        load: reload,
        verified: {
            min: $min:literal,
            max: $max:literal,
            provenance: $provenance:literal $(,)?
        } $(,)?
    ) => {
        $crate::register_nif_interception!(@submit
            $package, [$($module),+], $library,
            $crate::nif_interception::FakeLoad::Reload,
            $min, $max, $provenance
        );
    };
    (@submit
        $package:literal, [$($module:literal),+], $library:literal,
        $fake_load:expr, $min:literal, $max:literal, $provenance:literal
    ) => {
        $crate::inventory::submit! {
            $crate::nif_interception::NifInterception {
                package: $package,
                modules: &[$($module),+],
                so_basename: $library,
                native_impl: env!("CARGO_PKG_NAME"),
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
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.1",
            min: "29.0.1",
            max: "29.0.1",
        },
    },
    NifInterception {
        package: "zstd",
        modules: &["zstd"],
        so_basename: "zstd",
        native_impl: "dreamvm-bif-zstd",
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.1",
            min: "29.0.1",
            max: "29.0.1",
        },
    },
    NifInterception {
        package: "asn1",
        modules: &["asn1rt_nif"],
        so_basename: "asn1rt_nif",
        native_impl: "dreamvm-bif-asn1",
        fake_load: FakeLoad::AlreadyLoaded,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.1",
            min: "29.0.1",
            max: "29.0.1",
        },
    },
    NifInterception {
        package: "bcrypt_elixir",
        modules: &["Elixir.Bcrypt.Base"],
        so_basename: "bcrypt_nif",
        native_impl: "dreamvm-bif-password",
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
        fake_load: FakeLoad::Reload,
        verified_against: VerifiedAgainst {
            provenance: "OTP 29.0.1",
            min: "29.0.1",
            max: "29.0.1",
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

/// The interception for a `.so` basename, if any -- the `load_nif` lookup.
pub fn by_basename(basename: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.so_basename == basename)
}

/// The interception whose intercepted-module set contains `module`, if any --
/// the boot-time collision + drift lookup.
pub fn by_module(module: &str) -> Option<&'static NifInterception> {
    all().find(|i| i.modules.contains(&module))
}

/// A conflicting link-time interception declaration.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("duplicate NIF interception {kind} {value:?}: declared by {first:?} and {second:?}")]
pub(crate) struct RegistryError {
    kind: &'static str,
    value: &'static str,
    first: &'static str,
    second: &'static str,
}

/// Check that every package, wrapper module, and native-library basename has
/// exactly one owner.
///
/// [`CodeServer::new`](crate::CodeServer::new) runs this before module loading.
/// Invalid declarations are a linked-application configuration error, not a
/// precedence rule: DREAM never silently chooses one implementation.
pub(crate) fn validate() -> Result<(), RegistryError> {
    let mut entries: Vec<_> = all().collect();
    entries.sort_unstable_by_key(|entry| (entry.package, entry.native_impl));
    validate_entries(entries)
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
            return Err(RegistryError {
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

/// Extract a comparable version string from a module's `vsn` attribute.
///
/// The Attr chunk is a `[{Key, Value}]` proplist. A `-vsn("1.2.3")` directive
/// stores the value as a charlist directly (`{vsn, "1.2.3"}`, verified against
/// OTP 29.0.1's Attr chunk); an implicit vsn (no `-vsn`) stores an MD5 integer
/// (`{vsn, [MD5]}`), which is not a comparable version -- we return `None` and
/// the drift check stays silent.
pub fn vsn_from_attributes(attributes: Option<&dreamvm_term::Term>) -> Option<String> {
    use dreamvm_term::ReprView;

    // Walk the top-level proplist for the `vsn` key.
    let mut cur = attributes?;
    loop {
        match cur.view() {
            ReprView::Cons(head, tail) => {
                if let ReprView::Tuple(pair) = head.view()
                    && pair.len() == 2
                    && let ReprView::Atom(a) = pair[0].view()
                    && a.atom().as_str() == "vsn"
                {
                    return vsn_value_to_string(&pair[1]);
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Render a `vsn` attribute value as a version string.
///
/// `-vsn("x.y.z")` stores the charlist directly, which we decode; be tolerant of
/// a single-element list wrapper too. Any other shape (an MD5 integer, a
/// list-wrapped integer, a binary) is not a comparable version -> `None`.
fn vsn_value_to_string(value: &dreamvm_term::Term) -> Option<String> {
    use dreamvm_term::ReprView;
    if let Some(s) = charlist(value) {
        return Some(s);
    }
    if let ReprView::Cons(head, tail) = value.view()
        && matches!(tail.view(), ReprView::Nil)
    {
        return charlist(head);
    }
    None
}

/// Decode a flat charlist term (`[Int]`) into a `String`, or `None`.
fn charlist(term: &dreamvm_term::Term) -> Option<String> {
    use dreamvm_term::ReprView;
    let mut out = String::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) => out.push(char::from_u32(u32::try_from(n).ok()?)?),
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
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
            ["argon2_nif", "asn1rt_nif", "bcrypt_nif", "crypto", "zstd"]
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
            fake_load: FakeLoad::AlreadyLoaded,
            verified_against: VerifiedAgainst {
                provenance: "test 1.0.0",
                min: "1.0.0",
                max: "1.0.0",
            },
        };

        let error = validate_entries([&ONE, &TWO]).unwrap_err();
        assert_eq!(error.kind, "package");
        assert_eq!(error.value, "same-package");
        assert_eq!(error.first, "first-crate");
        assert_eq!(error.second, "second-crate");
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
        assert_eq!(cmp_dotted("29.0.1", "29.0.1"), Some(Ordering::Equal));
        assert_eq!(cmp_dotted("md5", "1.0.0"), None);
    }
}
