//! Differential oracle (ADR 0008) for `erly_trace::eprof`.
//!
//! The probe drives `eprof:analyze` against each fixture workload and
//! writes a structured oracle TOML capturing: mode, per-process pid
//! string + total calls + total time, and per-MFA (calls, time_us)
//! for the top 20 MFAs by call count sorted lexically by MFA string.
//!
//! We open the same fixture with `erly_trace::eprof::open`, collapse the
//! parsed analysis to the same shape, and compare entry-for-entry.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use erly_trace::eprof::{EprofMode, open};
use serde::Deserialize;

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
        mode: String,
        processes: Vec<OracleProcess>,
    },
}

#[derive(Debug, Deserialize)]
struct OracleProcess {
    pid: String,
    total_calls: u64,
    total_us: u64,
    top_mfa_calls: Vec<(String, u64, u64)>,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/eprof")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("eprof_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Analysis {
            fixture,
            mode,
            processes,
        } = entry;

        let path = fixtures_dir().join(fixture).join("eprof.log");
        let analysis = open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));

        // Check mode.
        let our_mode = match analysis.mode() {
            EprofMode::Procs => "procs",
            EprofMode::Total => "total",
        };
        assert_eq!(
            our_mode,
            mode.as_str(),
            "{fixture}: mode mismatch (ours={our_mode} oracle={mode})"
        );

        // For each oracle process, find the matching process in our analysis.
        assert_eq!(
            analysis.processes().len(),
            processes.len(),
            "{fixture}: process count mismatch (ours={} oracle={})",
            analysis.processes().len(),
            processes.len()
        );

        for oracle_proc in processes {
            // Find our process by pid string (or use first for Total mode).
            let our_proc = if oracle_proc.pid == "total" {
                // Total mode: single synthetic process with no pid.
                let our_proc = analysis
                    .processes()
                    .first()
                    .expect("total mode needs a process");
                assert!(
                    our_proc.pid().is_none(),
                    "total mode: the synthetic aggregate process must carry no pid"
                );
                our_proc
            } else {
                analysis
                    .processes()
                    .iter()
                    .find(|p| {
                        p.pid()
                            .map(|pid| format!("<{}.{}.{}>", pid.node_index, pid.id, pid.serial))
                            .as_deref()
                            == Some(oracle_proc.pid.as_str())
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "{fixture}: could not find process with pid {}",
                            oracle_proc.pid
                        )
                    })
            };

            assert_eq!(
                our_proc.total().calls,
                oracle_proc.total_calls,
                "{fixture} pid={}: total_calls mismatch (ours={} oracle={})",
                oracle_proc.pid,
                our_proc.total().calls,
                oracle_proc.total_calls
            );
            assert_eq!(
                our_proc.total().time_us,
                oracle_proc.total_us,
                "{fixture} pid={}: total_us mismatch (ours={} oracle={})",
                oracle_proc.pid,
                our_proc.total().time_us,
                oracle_proc.total_us
            );

            // Compare top MFAs.
            let our_by_mfa: HashMap<String, (u64, u64)> = our_proc
                .rows()
                .iter()
                .map(|r| (r.mfa.to_string(), (r.calls, r.time_us)))
                .collect();

            // The oracle captures the top 20 MFAs by call count. When a
            // workload produced fewer than 20 MFAs the oracle lists every
            // row, so our row cardinality must match exactly; the
            // filtered-empty fixture's empty expected list is what pins
            // "no detail rows" rather than "unchecked".
            if oracle_proc.top_mfa_calls.len() < 20 {
                assert_eq!(
                    our_proc.rows().len(),
                    oracle_proc.top_mfa_calls.len(),
                    "{fixture} pid={}: row count mismatch (ours={} oracle={})",
                    oracle_proc.pid,
                    our_proc.rows().len(),
                    oracle_proc.top_mfa_calls.len()
                );
            }

            for (mfa_str, oracle_calls, oracle_us) in &oracle_proc.top_mfa_calls {
                let (our_calls, our_us) =
                    our_by_mfa.get(mfa_str.as_str()).copied().unwrap_or((0, 0));
                assert_eq!(
                    our_calls, *oracle_calls,
                    "{fixture} pid={} mfa={mfa_str}: calls mismatch (ours={our_calls} oracle={oracle_calls})",
                    oracle_proc.pid
                );
                assert_eq!(
                    our_us, *oracle_us,
                    "{fixture} pid={} mfa={mfa_str}: time_us mismatch (ours={our_us} oracle={oracle_us})",
                    oracle_proc.pid
                );
            }
        }
    }
}
