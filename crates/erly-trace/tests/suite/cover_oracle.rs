//! Differential oracle (ADR 0008) for the cover reader.
//!
//! The committed oracle was produced by a probe that reimplemented
//! `cover.erl::get_term/1`, driven against each fixture's
//! `.coverdata` file to emit a TOML reduction with one row per
//! `(module, function, arity, clause, line) -> count` bump. The
//! probe and its generator are not part of this tree; the TOML is
//! maintained committed data.
//!
//! Here we parse each fixture with `erly_trace::cover::open`, collapse the
//! result to the same shape as the oracle, and compare entry-for-
//! entry. Comparison is exact-equal on integer counts: cover bump
//! counts are deterministic for a fixed workload.

use std::fs;
use std::path::PathBuf;

use erly_trace::cover::Bump;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "cover")]
    Cover {
        fixture: String,
        bump_count: u64,
        bumps: Vec<OracleBump>,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct OracleBump {
    module: String,
    function: String,
    arity: u32,
    clause: u32,
    line: u32,
    count: u64,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cover")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("cover_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

/// Lex-sort key over a [`Bump`], matching the ordering the probe
/// applies. Same shape as the oracle's TOML entries.
fn bump_key(b: &Bump) -> (String, String, u32, u32, u32) {
    (
        b.module.as_str().to_string(),
        b.function.as_str().to_string(),
        b.arity,
        b.clause,
        b.line,
    )
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Cover {
            fixture,
            bump_count: oracle_count,
            bumps: oracle_bumps,
        } = entry;

        let path = fixtures_dir().join(fixture).join("cover.coverdata");
        let data = erly_trace::cover::open(&path)
            .unwrap_or_else(|e| panic!("opening {}: {e}", path.display()));

        // Collect our bumps in the same lex order the probe uses.
        let mut our_bumps: Vec<&Bump> = data.bumps().collect();
        our_bumps.sort_by_key(|b| bump_key(b));

        // Bump count must match exactly.
        assert_eq!(
            our_bumps.len() as u64,
            *oracle_count,
            "{fixture}: bump count mismatch (ours={} oracle={oracle_count})",
            our_bumps.len()
        );

        // Per-bump comparison. Same lex order on both sides.
        assert_eq!(
            our_bumps.len(),
            oracle_bumps.len(),
            "{fixture}: bump-vector length divergence \
             (ours={} oracle={})",
            our_bumps.len(),
            oracle_bumps.len()
        );

        for (ours, oracle_bump) in our_bumps.iter().zip(oracle_bumps.iter()) {
            let translated = OracleBump {
                module: ours.module.as_str().to_string(),
                function: ours.function.as_str().to_string(),
                arity: ours.arity,
                clause: ours.clause,
                line: ours.line,
                count: ours.count,
            };
            assert_eq!(
                &translated, oracle_bump,
                "{fixture}: bump mismatch -- ours={translated:?} oracle={oracle_bump:?}"
            );
        }
    }
}

/// `CoverData::modules` and `bumps` are presentation iterators over
/// the same item sequence. Sanity-check that every bump's module
/// appears in at least one preceding (or any) FileDecl.
#[test]
fn every_bump_module_has_a_filedecl() {
    let oracle = load_oracle();
    for entry in &oracle.entry {
        let OracleEntry::Cover { fixture, .. } = entry;
        let path = fixtures_dir().join(fixture).join("cover.coverdata");
        let data = erly_trace::cover::open(&path).unwrap();
        let declared: std::collections::HashSet<String> = data
            .modules()
            .map(|(m, _)| m.as_str().to_string())
            .collect();
        for bump in data.bumps() {
            let m = bump.module.as_str().to_string();
            assert!(
                declared.contains(&m),
                "{fixture}: bump module {m:?} has no preceding FileDecl"
            );
        }
    }
}
