//! Differential oracle (ADR 0008) for the cprof reader.
//!
//! The probe drove `cprof:analyse` against each fixture workload and
//! captured `term_to_binary(Result)` bytes; a companion probe decoded
//! those bytes via OTP's `binary_to_term/1` and emitted the committed
//! TOML reduction. The probe and its generator are not part of this
//! tree; the TOML is maintained committed data.
//!
//! Here we parse each fixture's ETF bytes with `erly_trace::cprof::parse_bytes`,
//! collapse the result to the same shape as the oracle, and compare
//! entry-for-entry. Comparison is exact-equal on integer counts (cprof
//! counts are deterministic for a fixed workload).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use erly_trace::cprof::parse_bytes;
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Oracle schema (mirrors oracle.rs output in xtask)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        total_call_count: u64,
        modules: Vec<OracleModule>,
    },
}

#[derive(Debug, Deserialize)]
struct OracleModule {
    module: String,
    mod_call_count: u64,
    top_funcs: Vec<(String, u64)>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cprof")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("cprof_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Analysis {
            fixture,
            total_call_count: oracle_total,
            modules: oracle_modules,
        } = entry;

        let etf_path = fixtures_dir().join(fixture).join("cprof.etf");
        let bytes =
            fs::read(&etf_path).unwrap_or_else(|e| panic!("reading {}: {e}", etf_path.display()));
        let analysis = parse_bytes(&bytes).unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

        // Total call count.
        assert_eq!(
            analysis.total_call_count(),
            *oracle_total,
            "{fixture}: total_call_count mismatch (ours={} oracle={oracle_total})",
            analysis.total_call_count()
        );

        // Module count.
        assert_eq!(
            analysis.modules().len(),
            oracle_modules.len(),
            "{fixture}: module count mismatch (ours={} oracle={})",
            analysis.modules().len(),
            oracle_modules.len()
        );

        // Build a map of module name -> our module for lookup.
        let our_by_mod: HashMap<String, &erly_trace::cprof::CprofModule> = analysis
            .modules()
            .iter()
            .map(|m| (m.module.as_str().to_string(), m))
            .collect();

        for oracle_mod in oracle_modules {
            let our_mod = our_by_mod.get(&oracle_mod.module).unwrap_or_else(|| {
                panic!(
                    "{fixture}: module {} not found in parsed output",
                    oracle_mod.module
                )
            });

            assert_eq!(
                our_mod.mod_call_count, oracle_mod.mod_call_count,
                "{fixture} module={}: mod_call_count mismatch (ours={} oracle={})",
                oracle_mod.module, our_mod.mod_call_count, oracle_mod.mod_call_count
            );

            // Compare top_funcs (MFA string -> call count).
            let our_by_mfa: HashMap<String, u64> = our_mod
                .functions
                .iter()
                .map(|f| {
                    let key = format!(
                        "{}:{}/{}",
                        f.mfa.module.as_str(),
                        f.mfa.function.as_str(),
                        f.mfa.arity
                    );
                    (key, f.call_count)
                })
                .collect();

            for (mfa_str, oracle_count) in &oracle_mod.top_funcs {
                // Membership first: defaulting a missing MFA to zero
                // would let an expected function vanish from our parse
                // and still agree with a zero-count oracle row.
                let our_count = *our_by_mfa.get(mfa_str).unwrap_or_else(|| {
                    panic!(
                        "{fixture} module={} mfa={mfa_str}: expected function missing \
                         from parsed output (oracle_count={oracle_count})",
                        oracle_mod.module
                    )
                });
                assert_eq!(
                    our_count, *oracle_count,
                    "{fixture} module={} mfa={mfa_str}: call_count mismatch \
                     (ours={our_count} oracle={oracle_count})",
                    oracle_mod.module
                );
            }
        }
    }
}
