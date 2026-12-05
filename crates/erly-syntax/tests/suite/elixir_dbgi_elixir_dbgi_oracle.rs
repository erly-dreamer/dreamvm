//! ADR 0008 differential oracle: assert our `parse_module` produces an
//! `ElixirDbgi` that matches the ground truth emitted by the Elixir probe.
//!
//! The committed oracle is a captured structural fingerprint: definition
//! names, arities and kinds, attribute names, struct fields and enforce
//! keys, spec/type/callback identities, selected flags, annotation line,
//! file basenames, deprecated identities, and implementation count. It is
//! an inventory witness -- it does not compare payload contents such as
//! function clause bodies, attribute values, struct defaults, or
//! deprecation reasons, and no sibling asserts those today. Sibling
//! coverage does reach some payloads: `elixir_dbgi_fixture_beam.rs`
//! checks the struct field, enforce-key, type, spec, callback, and
//! attribute identities, and `elixir_spec_cross_language_oracle.rs`
//! compares normalized type and callback clause bodies.
//!
//! This test: reads each committed `.beam` via `erly_beam`, runs
//! `parse_module`, computes a matching fingerprint from the decoded value,
//! and asserts it equals the committed oracle fingerprint. A mismatch means
//! our decoder's structural output diverges from Elixir's own view.

use std::path::Path;

use erly_beam::{DebugInfo, ParsedBeam};
use erly_etf::Term;
use erly_syntax::elixir_dbgi::{DefinitionKind, ElixirDbgi, TypeVisibility, parse_module};

const ORACLE_TOML: &str = include_str!("../fixtures/elixir_dbgi_oracle.toml");

/// Workspace root is two levels above the crate root (crates/erly-syntax).
/// We use CARGO_MANIFEST_DIR set at test-build time.
fn workspace_root() -> std::path::PathBuf {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // crates/erly-syntax -> crates -> workspace root
    manifest
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .expect("workspace root not found")
        .to_path_buf()
}

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<OracleEntry>,
}

#[derive(serde::Deserialize)]
struct OracleEntry {
    description: String,
    beam_rel: String,
    fingerprint: String,
}

/// Compute a structural fingerprint from a parsed `ElixirDbgi`, mirroring
/// the Elixir probe's `build_fingerprint/2` function.
fn fingerprint(dbgi: &ElixirDbgi) -> String {
    let module = format!("module:{}", dbgi.module.as_str());

    let mut defs: Vec<String> = dbgi
        .definitions
        .iter()
        .map(|d| {
            let kind_str = match d.kind {
                DefinitionKind::Def => "def",
                DefinitionKind::Defp => "defp",
                DefinitionKind::Defmacro => "defmacro",
                DefinitionKind::Defmacrop => "defmacrop",
            };
            format!("{}/{}:{kind_str}", d.name.as_str(), d.arity)
        })
        .collect();
    defs.sort();

    let mut attrs: Vec<String> = dbgi
        .attributes
        .iter()
        .map(|a| a.name.as_str().to_owned())
        .collect();
    attrs.sort();

    let (struct_fields, enforce_keys) = match &dbgi.struct_def {
        None => (String::new(), String::new()),
        Some(s) => {
            let sf: Vec<_> = s.fields.iter().map(|f| f.name.as_str()).collect();
            let ek: Vec<_> = s.enforce_keys.iter().map(|k| k.as_str()).collect();
            (sf.join(","), ek.join(","))
        }
    };

    let mut specs: Vec<String> = dbgi
        .specs
        .iter()
        .map(|s| format!("{}/{}", s.name.as_str(), s.arity))
        .collect();
    specs.sort();

    let mut types: Vec<String> = dbgi
        .types
        .iter()
        .map(|t| {
            let vis = match t.visibility {
                TypeVisibility::Type => "type",
                TypeVisibility::Typep => "typep",
                TypeVisibility::Opaque => "opaque",
            };
            format!("{}/{}:{vis}", t.name.as_str(), t.arity)
        })
        .collect();
    types.sort();

    let mut callbacks: Vec<String> = dbgi
        .callbacks
        .iter()
        .map(|c| {
            // ":macro" suffix when is_macro -- mirrors the Elixir probe, which
            // tags callbacks whose name carries the MACRO- prefix.
            let suffix = if c.is_macro { ":macro" } else { "" };
            format!("{}/{}{suffix}", c.name.as_str(), c.arity)
        })
        .collect();
    callbacks.sort();

    let defines_behaviour = format!("defines_behaviour:{}", dbgi.defines_behaviour);

    let anno = format!("anno:{}", describe_anno(&dbgi.anno));

    let file = format!("file:{}", path_basename(dbgi.file.as_deref()));
    let relative_file = format!(
        "relative_file:{}",
        path_basename(dbgi.relative_file.as_deref())
    );

    let mut deprecated: Vec<String> = dbgi
        .deprecated
        .iter()
        .map(|d| format!("{}/{}", d.name.as_str(), d.arity))
        .collect();
    deprecated.sort();

    let impls_count = format!("impls:{}", dbgi.impls.len());

    let mut after_verify: Vec<String> = dbgi
        .after_verify
        .iter()
        .map(|av| format!("{}:{}", av.module.as_str(), av.function.as_str()))
        .collect();
    after_verify.sort();

    let mut unreachable: Vec<String> = dbgi
        .unreachable
        .iter()
        .map(|u| format!("{}/{}", u.name.as_str(), u.arity))
        .collect();
    unreachable.sort();

    format!(
        "{module}|defs:[{defs}]|attrs:[{attrs}]|struct:[{struct_fields}]enforce:[{enforce_keys}]|\
         specs:[{specs}]|types:[{types}]|callbacks:[{callbacks}]|{defines_behaviour}|{anno}|\
         {file}|{relative_file}|deprecated:[{deprecated}]|{impls_count}|\
         after_verify:[{after_verify}]|unreachable:[{unreachable}]",
        defs = defs.join(","),
        attrs = attrs.join(","),
        specs = specs.join(","),
        types = types.join(","),
        callbacks = callbacks.join(","),
        deprecated = deprecated.join(","),
        after_verify = after_verify.join(","),
        unreachable = unreachable.join(","),
    )
}

/// Render an `erl_anno` annotation, matching the Elixir probe's
/// `describe_anno/1` for the shapes this corpus contains. The compiler
/// emits `?ann(Meta) = erl_anno:new(Loc)`; `Loc` is either a line integer
/// or a `{line, column}` 2-tuple in OTP 27+, and both flatten to the line
/// integer here. Keyword-list annotations fall back to `complex`, which
/// is this projection's own simplification: the probe would flatten such
/// an annotation through `:erl_anno.line/1` when it carries a `location`
/// property (per `erl_anno.erl`'s line/location accessors). The committed
/// rows only use scalar line annotations, so nothing today depends on the
/// rich-shape branch.
fn describe_anno(anno: &Term) -> String {
    match anno {
        Term::Nil => "none".to_owned(),
        Term::SmallInteger(n) => format!("line:{n}"),
        Term::Integer(n) => format!("line:{n}"),
        // `{line, column}` shape -- take the first element if it is an
        // integer (mirrors `:erl_anno.line/1`).
        Term::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            Term::SmallInteger(n) => format!("line:{n}"),
            Term::Integer(n) => format!("line:{n}"),
            _ => "complex".to_owned(),
        },
        // Richer shapes (keyword-list annotations) fall back to `complex`;
        // the probe likewise reports `complex` when `:erl_anno.line/1` does
        // not return an integer.
        _ => "complex".to_owned(),
    }
}

/// Return the basename of a Unix path (the segment after the last `/`).
///
/// This is the slice of the Elixir probe's `Path.basename/1` behaviour the
/// generator needs: its fixture paths are POSIX, so splitting on `/` is
/// sufficient and the fingerprint stays stable across the tempdir paths
/// that the oracle generator compiles fixtures into. Windows separators
/// are not modelled.
fn path_basename(path: Option<&str>) -> String {
    match path {
        None | Some("") => String::new(),
        Some(p) => p.rsplit('/').next().unwrap_or(p).to_owned(),
    }
}

fn parse_beam_file(path: &Path) -> ElixirDbgi {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    let beam = ParsedBeam::parse(&bytes)
        .unwrap_or_else(|e| panic!("ParsedBeam::parse for {}: {e}", path.display()));
    let debug_info = beam
        .dbgi()
        .unwrap_or_else(|| panic!("no Dbgi chunk in {}", path.display()))
        .unwrap_or_else(|e| panic!("Dbgi decode for {}: {e}", path.display()));

    match debug_info {
        DebugInfo::Elixir {
            version,
            metadata,
            specs,
        } => parse_module(metadata, specs, version)
            .unwrap_or_else(|e| panic!("parse_module for {}: {e:?}", path.display())),
        other => panic!(
            "expected DebugInfo::Elixir for {}, got {other:?}",
            path.display()
        ),
    }
}

#[test]
fn elixir_dbgi_oracle_matches_our_parser() {
    let oracle: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(
        !oracle.entry.is_empty(),
        "oracle should have at least one entry"
    );

    let workspace = workspace_root();
    let mut failures: Vec<String> = Vec::new();

    for entry in &oracle.entry {
        let beam_path = workspace.join(&entry.beam_rel);
        let dbgi = parse_beam_file(&beam_path);

        let got = fingerprint(&dbgi);
        if got != entry.fingerprint {
            failures.push(format!(
                "oracle entry {:?} failed:\n  expected: {}\n  got:      {}",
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
