//! Differential oracle (ADR 0008) for `erly_trace::msacc`.
//!
//! Compares `erly_trace::msacc`'s parsed output against the OTP-driven
//! probe reduction at `tests/fixtures/msacc/msacc_oracle.toml`. Because msacc
//! counter values drift run-to-run for a fixed workload, we compare
//! structural shape (kind, thread count, type histogram, state-key
//! set) rather than absolute counter values.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use erly_trace::msacc::{MsaccKind, MsaccState};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "msacc")]
    Msacc {
        fixture: String,
        msacc_kind: String,
        thread_count: u32,
        type_histogram: Vec<(String, u32)>,
        state_keys: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/msacc")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("msacc_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn thread_type_name(t: erly_trace::msacc::MsaccThreadType) -> &'static str {
    use erly_trace::msacc::MsaccThreadType::*;
    match t {
        Aux => "aux",
        Async => "async",
        DirtyCpuScheduler => "dirty_cpu_scheduler",
        DirtyIoScheduler => "dirty_io_scheduler",
        Poll => "poll",
        Scheduler => "scheduler",
    }
}

fn state_name(s: &MsaccState) -> String {
    match s {
        MsaccState::Alloc => "alloc".to_string(),
        MsaccState::Aux => "aux".to_string(),
        MsaccState::Bif => "bif".to_string(),
        MsaccState::BusyWait => "busy_wait".to_string(),
        MsaccState::CheckIo => "check_io".to_string(),
        MsaccState::Emulator => "emulator".to_string(),
        MsaccState::Ets => "ets".to_string(),
        MsaccState::Gc => "gc".to_string(),
        // OTP wire atom is "gc_full" (erl_msacc.h:119); the "gc_fullsweep"
        // form is a type-spec doc artifact. Matches parse.rs:211-213.
        MsaccState::GcFullsweep => "gc_full".to_string(),
        MsaccState::Nif => "nif".to_string(),
        MsaccState::Other => "other".to_string(),
        MsaccState::Port => "port".to_string(),
        MsaccState::Send => "send".to_string(),
        MsaccState::Sleep => "sleep".to_string(),
        MsaccState::Timers => "timers".to_string(),
    }
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Msacc {
            fixture,
            msacc_kind: oracle_kind,
            thread_count: oracle_threads,
            type_histogram: oracle_hist,
            state_keys: oracle_states,
        } = entry;

        let path = fixtures_dir().join(fixture).join("msacc.etf");
        let bytes = fs::read(&path).expect("fixture readable");
        let data = erly_trace::msacc::parse_bytes(&bytes)
            .unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

        // Kind.
        let our_kind = match data.kind() {
            MsaccKind::Data => "msacc_data",
            MsaccKind::Stats => "msacc_stats",
        };
        assert_eq!(
            our_kind, oracle_kind,
            "{fixture}: kind mismatch (ours={our_kind} oracle={oracle_kind})"
        );

        // Thread count.
        assert_eq!(
            data.threads().len() as u32,
            *oracle_threads,
            "{fixture}: thread_count mismatch"
        );

        // Type histogram (lex-sorted).
        let mut our_hist: BTreeMap<&'static str, u32> = BTreeMap::new();
        for t in data.threads() {
            *our_hist.entry(thread_type_name(t.thread_type)).or_insert(0) += 1;
        }
        let our_hist_vec: Vec<(String, u32)> = our_hist
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        assert_eq!(
            our_hist_vec, *oracle_hist,
            "{fixture}: type_histogram mismatch"
        );

        // State-key set.
        let mut our_keys: BTreeSet<String> = BTreeSet::new();
        for t in data.threads() {
            for (s, _) in &t.counters {
                our_keys.insert(state_name(s));
            }
        }
        let our_keys_vec: Vec<String> = our_keys.into_iter().collect();
        assert_eq!(
            our_keys_vec, *oracle_states,
            "{fixture}: state_keys mismatch"
        );
    }
}
