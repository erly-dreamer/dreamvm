//! Differential oracle (ADR 0008 / 0010) for rizer-fprof.
//!
//! The probe drives `dbg:trace_client(file, ...)` against each
//! fixture and emits per-tag and per-MFA-call counts. We open
//! the same fixture with `rizer_fprof::open`, collapse the
//! decoded events the same way, and compare entry-for-entry.

use std::fs;
use std::path::PathBuf;

use rizer_fprof::{FprofEvent, FprofMfa, GcKind, open};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "profile")]
    Profile {
        fixture: String,
        event_count: u32,
        tag_counts: Vec<(String, u32)>,
        top_mfa_calls: Vec<(String, u32)>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("fprof_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Profile {
            fixture,
            event_count,
            tag_counts,
            top_mfa_calls,
        } = entry;

        let path = fixtures_dir().join(fixture).join("fprof.trace");
        let profile = open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));
        let events = profile.events();

        assert_eq!(
            events.len() as u32,
            *event_count,
            "{fixture}: event count mismatch (ours={} oracle={})",
            events.len(),
            event_count
        );

        let our_tags = tally_tags(events);
        for (tag, oracle_count) in tag_counts {
            let our_count = our_tags.get(tag.as_str()).copied().unwrap_or(0);
            assert_eq!(
                our_count, *oracle_count,
                "{fixture}: tag `{tag}` count mismatch (ours={our_count} oracle={oracle_count})"
            );
        }

        let our_mfa = tally_mfa_calls(events);
        for (mfa_str, oracle_count) in top_mfa_calls {
            let our_count = our_mfa.get(mfa_str.as_str()).copied().unwrap_or(0);
            assert_eq!(
                our_count, *oracle_count,
                "{fixture}: MFA `{mfa_str}` call count mismatch (ours={our_count} oracle={oracle_count})"
            );
        }
    }
}

/// Group events by their tag-name in the same vocabulary the
/// probe uses (`call`, `return_to`, `in`, `out`, `gc_minor_*`,
/// `gc_major_*`, `gc_*`, `spawned`, `exit`, `drop`,
/// `unknown`).
fn tally_tags(events: &[FprofEvent]) -> std::collections::HashMap<&'static str, u32> {
    let mut out = std::collections::HashMap::new();
    for ev in events {
        let tag = match ev {
            FprofEvent::Call { .. } => "call",
            FprofEvent::ReturnTo { .. } => "return_to",
            FprofEvent::In { .. } => "in",
            FprofEvent::Out { .. } => "out",
            FprofEvent::GcStart { kind, .. } => match kind {
                GcKind::Minor => "gc_minor_start",
                GcKind::Major => "gc_major_start",
                GcKind::Unspecified => "gc_start",
            },
            FprofEvent::GcEnd { kind, .. } => match kind {
                GcKind::Minor => "gc_minor_end",
                GcKind::Major => "gc_major_end",
                GcKind::Unspecified => "gc_end",
            },
            FprofEvent::ExceptionFrom { .. } => "exception_from",
            FprofEvent::Spawned { .. } => "spawned",
            FprofEvent::Exit { .. } => "exit",
            FprofEvent::Drop { .. } => "drop",
            FprofEvent::Unknown { .. } => "unknown",
        };
        *out.entry(tag).or_insert(0) += 1;
    }
    out
}

/// Per-MFA call count keyed by the same `"M:F/A"` string the
/// probe emits. Variants other than `Call` are ignored.
fn tally_mfa_calls(events: &[FprofEvent]) -> std::collections::HashMap<String, u32> {
    let mut out = std::collections::HashMap::new();
    for ev in events {
        if let FprofEvent::Call { callee, .. } = ev {
            let key = format_mfa(callee);
            *out.entry(key).or_insert(0) += 1;
        }
    }
    out
}

fn format_mfa(mfa: &FprofMfa) -> String {
    format!(
        "{}:{}/{}",
        mfa.module.as_str(),
        mfa.function.as_str(),
        mfa.arity
    )
}
