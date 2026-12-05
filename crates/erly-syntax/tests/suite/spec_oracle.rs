//! ADR 0008 differential oracle: assert our `from_forms` produces a
//! `SpecDb` whose declaration inventory (spec/type/callback/export
//! names, kinds, and arities) matches OTP's view of each curated
//! Erlang source module.
//!
//! The committed `spec_oracle.toml` is a static capture (no
//! regeneration command exists today). Each entry records:
//!
//!   - `absform_etf_hex` -- `term_to_binary(Forms)` hex (the bare form
//!     list, without the `raw_abstract_v1` wrapper `beam_lib` adds for
//!     the legacy `abstract_code` chunk name).
//!   - `fingerprint` -- structural summary in the format:
//!     `"specs:[name/A,...]|types:[kind:name/A,...]|callbacks:[name/A,...]
//!       |exported:[name/A,...]|optional:[name/A,...]"`
//!
//! This test: hex-decodes `absform_etf_hex`, runs `parse_forms` to
//! produce a `Module`, runs `erly_syntax::spec::from_forms` against the form
//! list and the module's name, computes the matching fingerprint from
//! the resulting `SpecDb`, and asserts it matches the committed oracle
//! value.
//!
//! Section ordering / sort order in the fingerprint matches the capture
//! probe's `fingerprint/1` Erlang function: each section is
//! sorted lexicographically; types include their kind prefix; remote
//! specs include the `M:` qualifier.

use erly_symbols::ModuleRef;
use erly_syntax::spec::{SpecDb, TypeDeclKind};

const ORACLE_TOML: &str = include_str!("../fixtures/spec_oracle.toml");

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    absform_etf_hex: String,
    fingerprint: String,
}

fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16).unwrap() as u8;
        let lo = (bytes[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
    }
    out
}

/// Compute the matching structural fingerprint from a `SpecDb`.
///
/// Mirrors the Erlang probe's `fingerprint/1`:
///   `"specs:[<F/A>,...]|types:[<kind:F/A>,...]|callbacks:[<F/A>,...]
///     |exported:[<F/A>,...]|optional:[<F/A>,...]"`
///
/// The fingerprint is a declaration-identity projection: names, kinds, and
/// arities only. Spec clause bodies and type bodies are not in it; nested
/// content is exercised by the real-OTP round-trip suites instead.
///
/// Specs whose key module differs from the SpecDb's home module are
/// emitted with a `<M>:` qualifier so remote `-spec` declarations
/// (`-spec other:f() -> ok.`) can be distinguished from local ones.
fn fingerprint(db: &SpecDb) -> String {
    let home = &db.module;

    let mut specs: Vec<String> = db
        .specs
        .keys()
        .map(|fref| {
            if fref.module() == home {
                format!("{}/{}", fref.name().as_str(), fref.arity())
            } else {
                let m = match fref.module() {
                    ModuleRef::Erlang(a) => a.as_str().to_string(),
                    other => match other.to_atom() {
                        Ok(a) => a.as_str().to_string(),
                        Err(_) => "?".to_string(),
                    },
                };
                format!("{m}:{}/{}", fref.name().as_str(), fref.arity())
            }
        })
        .collect();
    specs.sort();

    let mut types: Vec<String> = db
        .types
        .values()
        .map(|t| {
            let kind = match t.kind {
                TypeDeclKind::Type => "type",
                TypeDeclKind::Opaque => "opaque",
                TypeDeclKind::Nominal => "nominal",
            };
            format!(
                "{kind}:{}/{}",
                t.type_ref.name().as_str(),
                t.type_ref.arity()
            )
        })
        .collect();
    types.sort();

    let mut callbacks: Vec<String> = db
        .callbacks
        .keys()
        .map(|f| format!("{}/{}", f.name().as_str(), f.arity()))
        .collect();
    callbacks.sort();

    let mut exported: Vec<String> = db
        .exported_types
        .iter()
        .map(|t| format!("{}/{}", t.name().as_str(), t.arity()))
        .collect();
    exported.sort();

    let mut optional: Vec<String> = db
        .optional_callbacks
        .iter()
        .map(|f| format!("{}/{}", f.name().as_str(), f.arity()))
        .collect();
    optional.sort();

    format!(
        "specs:[{}]|types:[{}]|callbacks:[{}]|exported:[{}]|optional:[{}]",
        specs.join(","),
        types.join(","),
        callbacks.join(","),
        exported.join(","),
        optional.join(",")
    )
}

#[test]
fn spec_oracle_matches_our_view() {
    let oracle: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!oracle.entry.is_empty(), "oracle should have entries");

    let mut failures: Vec<String> = Vec::new();

    for entry in &oracle.entry {
        let bytes = hex_decode(&entry.absform_etf_hex);

        let term = erly_etf::decode_with_prefix(&bytes).unwrap_or_else(|e| {
            panic!(
                "oracle entry {:?}: ETF decode failed: {e}",
                entry.description
            )
        });

        let module = erly_syntax::erl_ast::parse_forms(term).unwrap_or_else(|e| {
            panic!(
                "oracle entry {:?}: parse_forms failed: {e:?}",
                entry.description
            )
        });

        let module_ref = ModuleRef::Erlang(module.name.clone());
        let db = erly_syntax::spec::from_forms(module_ref, module.forms).unwrap_or_else(|e| {
            panic!(
                "oracle entry {:?}: erly_syntax::spec::from_forms failed: {e}",
                entry.description
            )
        });

        let got = fingerprint(&db);
        if got != entry.fingerprint {
            failures.push(format!(
                "oracle entry {:?} failed:\n  expected fingerprint: {}\n  got fingerprint:      {}",
                entry.description, entry.fingerprint, got
            ));
        }
    }

    if !failures.is_empty() {
        for f in &failures {
            eprintln!("{f}");
        }
        panic!("{} oracle entry(ies) failed", failures.len());
    }
}
