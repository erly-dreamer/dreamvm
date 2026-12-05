//! Differential oracle (ADR 0008 / 0010) for `erly_trace::fprof`.
//!
//! The probe drives `dbg:trace_client(file, ...)` against each
//! fixture and emits per-tag and per-MFA-call counts. We stream
//! the same fixture with `erly_trace::fprof::iter_events`, collapse
//! the decoded events the same way, and compare entry-for-entry.
//! Every fixture directory must have a `profile` row, and the
//! `prime-fold-typical` and `gc-major-collection` captures an
//! `analysis` row.
//!
//! `kind = "analysis"` entries carry `mfa_timings` captured from
//! real `fprof:analyse/1` output (cnt, acc_us, own_us per MFA).
//! The differential asserts `FprofAnalysis::compute` reproduces
//! those numbers exactly, per ADR 0008.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;

use erly_symbols::{Mfa, Pid};
use erly_trace::events::ExceptionClass;
use erly_trace::fprof::{FprofAnalysis, FprofEvent, GcKind, StreamItem, iter_events};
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
        /// Total record count as seen by OTP's `dbg:trace_client`.  This
        /// includes records that our parser rejects as structural errors (e.g.
        /// plain call records without `{cp, _}` that appear alongside
        /// `exception_from` events when `erlang:trace_pattern` with
        /// `{exception_trace}` is active).
        event_count: u32,
        /// Expected number of streaming parse errors (records that OTP
        /// `dbg:trace_client` reads but our parser rejects as structural
        /// errors).  Absent / zero for fixtures with no structural-error
        /// records.
        #[serde(default)]
        parse_errors: u32,
        tag_counts: Vec<(String, u32)>,
        top_mfa_calls: Vec<(String, u32)>,
        /// Per-event sequence oracle: first N events (up to 50) as
        /// symbolized strings `"tag,PSYM[,key=val...]"`.  Pids are
        /// symbolized in first-seen order (P1, P2, ...).  Timestamps
        /// and raw pid values are not included.
        #[serde(default)]
        event_sequence: Vec<String>,
    },
    /// Analysis-layer oracle: per-MFA timings from `fprof:analyse/1`.
    ///
    /// Each element of `mfa_timings` is `[mfa_string, cnt, acc_us, own_us]`.
    /// Times are integer microseconds (OTP's internal representation;
    /// OTP displays them as `acc * 0.001` milliseconds).
    #[serde(rename = "analysis")]
    Analysis {
        fixture: String,
        mfa_timings: Vec<(String, u64, i64, i64)>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fprof")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("fprof_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    let fixture_dirs: BTreeSet<String> = fs::read_dir(fixtures_dir())
        .expect("fixture directory readable")
        .map(|entry| entry.expect("fixture directory entry"))
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().expect("UTF-8 fixture name"))
        .collect();
    let profiled: BTreeSet<String> = oracle
        .entry
        .iter()
        .filter_map(|entry| match entry {
            OracleEntry::Profile { fixture, .. } => Some(fixture.clone()),
            OracleEntry::Analysis { .. } => None,
        })
        .collect();
    assert!(
        !fixture_dirs.is_empty(),
        "fixture directory must not be empty"
    );
    assert_eq!(
        profiled, fixture_dirs,
        "profile rows and fixture directories must name the same fixtures"
    );
    let analysed: BTreeSet<&str> = oracle
        .entry
        .iter()
        .filter_map(|entry| match entry {
            OracleEntry::Analysis { fixture, .. } => Some(fixture.as_str()),
            OracleEntry::Profile { .. } => None,
        })
        .collect();
    assert_eq!(
        analysed,
        BTreeSet::from(["gc-major-collection", "prime-fold-typical"]),
        "the OTP fprof:analyse timing rows must stay in the oracle"
    );

    for entry in &oracle.entry {
        match entry {
            OracleEntry::Profile {
                fixture,
                event_count,
                parse_errors,
                tag_counts,
                top_mfa_calls,
                event_sequence,
            } => {
                assert_profile(
                    fixture,
                    *event_count,
                    *parse_errors,
                    tag_counts,
                    top_mfa_calls,
                    event_sequence,
                );
            }
            OracleEntry::Analysis {
                fixture,
                mfa_timings,
            } => {
                assert_analysis(fixture, mfa_timings);
            }
        }
    }
}

fn assert_profile(
    fixture: &str,
    event_count: u32,
    parse_errors: u32,
    tag_counts: &[(String, u32)],
    top_mfa_calls: &[(String, u32)],
    event_sequence: &[String],
) {
    // Use streaming (iter_events) rather than open()/parse() so that fixtures
    // containing mixed content (e.g. plain call records without {cp, _}
    // alongside exception_from events) are handled correctly.  Structural
    // errors are counted separately via `parse_errors`.
    let path = fixtures_dir().join(fixture).join("fprof.trace");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("reading fixture {fixture}: {e}"));

    let mut events: Vec<FprofEvent> = Vec::new();
    let mut our_error_count: u32 = 0;
    for item in iter_events(&bytes) {
        match item {
            StreamItem::Event(ev) => events.push(ev),
            StreamItem::Error(_) => our_error_count += 1,
            StreamItem::Corruption { .. } => {}
        }
    }

    // Total OTP record count = decoded events + structural errors.
    let our_total = events.len() as u32 + our_error_count;
    assert_eq!(
        our_total,
        event_count,
        "{fixture}: total record count mismatch (decoded={} errors={} total={} oracle={})",
        events.len(),
        our_error_count,
        our_total,
        event_count
    );

    assert_eq!(
        our_error_count, parse_errors,
        "{fixture}: parse error count mismatch (ours={our_error_count} oracle={parse_errors})"
    );

    let our_tags = tally_tags(&events);
    for (tag, oracle_count) in tag_counts {
        let our_count = our_tags.get(tag.as_str()).copied().unwrap_or(0);
        assert_eq!(
            our_count, *oracle_count,
            "{fixture}: tag `{tag}` count mismatch (ours={our_count} oracle={oracle_count})"
        );
    }

    let our_mfa = tally_mfa_calls(&events);
    for (mfa_str, oracle_count) in top_mfa_calls {
        let our_count = our_mfa.get(mfa_str.as_str()).copied().unwrap_or(0);
        assert_eq!(
            our_count, *oracle_count,
            "{fixture}: MFA `{mfa_str}` call count mismatch (ours={our_count} oracle={oracle_count})"
        );
    }

    if !event_sequence.is_empty() {
        let our_seq = build_event_sequence(&events, event_sequence.len());
        assert_eq!(
            our_seq.len(),
            event_sequence.len(),
            "{fixture}: event_sequence length mismatch (ours={} oracle={})",
            our_seq.len(),
            event_sequence.len()
        );
        for (idx, (ours, oracle)) in our_seq.iter().zip(event_sequence.iter()).enumerate() {
            assert_eq!(
                ours, oracle,
                "{fixture}: event_sequence[{idx}] mismatch\n  ours:   {ours}\n  oracle: {oracle}"
            );
        }
    }
}

/// Assert `FprofAnalysis::compute` matches OTP's `fprof:analyse/1` output.
///
/// For each `(mfa_string, cnt, acc_us, own_us)` entry captured by the probe:
/// - Parse the MFA string back to `Mfa`.
/// - Assert erly's `(cnt, acc, own)` equals the oracle's values exactly.
///
/// Pseudo-functions (`suspend`, `garbage_collect`) are excluded from the
/// oracle's `mfa_timings` (the probe only extracts `{M,F,A}` tuples from
/// the fprof analysis file); they are not asserted here.
fn assert_analysis(fixture: &str, mfa_timings: &[(String, u64, i64, i64)]) {
    let path = fixtures_dir().join(fixture).join("fprof.trace");
    // Use the streaming iterator so that fixtures containing structural errors
    // (e.g. plain 5-element call records without {cp,_} in exception-throw) are
    // handled gracefully: successfully-decoded events are collected and errors are
    // skipped.  For fixtures with no parse errors this is equivalent to open().
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("reading fixture {fixture}: {e}"));
    let events: Vec<erly_trace::fprof::FprofEvent> = iter_events(&bytes)
        .filter_map(|item| match item {
            StreamItem::Event(ev) => Some(ev),
            StreamItem::Error(_) | StreamItem::Corruption { .. } => None,
        })
        .collect();
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed fprof trace must not produce inconsistent state");

    // Collect all mismatches before panicking so we see the full picture.
    let mut all_mismatches: Vec<String> = Vec::new();
    for (mfa_str, oracle_cnt, oracle_acc, oracle_own) in mfa_timings {
        let key = parse_mfa(mfa_str)
            .unwrap_or_else(|| panic!("{fixture}: could not parse oracle MFA string `{mfa_str}`"));

        let our_timing = analysis.mfa(&key);
        let (our_cnt, our_acc, our_own) = match our_timing {
            Some(t) => (t.cnt, t.acc, t.own),
            None => (0, 0, 0),
        };

        let cnt_ok = our_cnt == *oracle_cnt;
        let acc_ok = our_acc == *oracle_acc;
        let own_ok = our_own == *oracle_own;
        if !cnt_ok || !acc_ok || !own_ok {
            let mut parts = Vec::new();
            if !cnt_ok {
                parts.push(format!("cnt ours={our_cnt} oracle={oracle_cnt}"));
            }
            if !acc_ok {
                parts.push(format!("acc ours={our_acc} oracle={oracle_acc}"));
            }
            if !own_ok {
                parts.push(format!("own ours={our_own} oracle={oracle_own}"));
            }
            all_mismatches.push(format!("  {mfa_str}: {}", parts.join(", ")));
        }
    }
    assert!(
        all_mismatches.is_empty(),
        "{fixture}: analysis mismatches:\n{}",
        all_mismatches.join("\n")
    );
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

fn format_mfa(mfa: &Mfa) -> String {
    format!(
        "{}:{}/{}",
        mfa.module.as_str(),
        mfa.function.as_str(),
        mfa.arity
    )
}

// ---------------------------------------------------------------------------
// Per-event sequence oracle (ADR 0008 per-event fidelity)
// ---------------------------------------------------------------------------

/// Build a symbolized event-sequence string list from decoded events,
/// matching the probe's `render_event_sequence` output format exactly.
///
/// Rules:
/// - Pids are symbolized in first-seen order: first distinct pid -> "P1", etc.
/// - Drop events use "_" as the pid symbol (no real pid).
/// - Unknown events use "_" as the pid symbol.
/// - At most `limit` entries are returned.
/// - Timestamps and raw pid values are excluded.
/// - Event roles only: spawn init arguments, exception MFA and reason,
///   and exit reasons are not rendered, so this sequence does not
///   check those payloads.
///
/// Entry format (matching the probe):
///   call:       "call,PSYM,callee=M:F/A[,caller=M:F/A]"
///   return_to:  "return_to,PSYM[,target=M:F/A]"
///   in:         "in,PSYM[,mfa=M:F/A]"
///   out:        "out,PSYM[,mfa=M:F/A]"
///   gc_*:       "gc_minor_start,PSYM" etc.
///   spawned:    "spawned,PSYM,parent=PSYM"
///   exception:  "exception_from,PSYM,class=error|exit|throw|<atom>"
///   exit:       "exit,PSYM"
///   drop:       "drop,_,n=N"
///   unknown:    "unknown,_"
fn build_event_sequence(events: &[FprofEvent], limit: usize) -> Vec<String> {
    let mut pid_map: HashMap<Pid, String> = HashMap::new();
    let mut pid_counter: u32 = 0;
    let mut out: Vec<String> = Vec::new();

    for ev in events {
        if out.len() >= limit {
            break;
        }
        let entry = event_to_seq_entry(ev, &mut pid_map, &mut pid_counter);
        out.push(entry);
    }
    out
}

/// Assign or look up a symbolized pid string.
fn symbolize_pid(pid: &Pid, pid_map: &mut HashMap<Pid, String>, counter: &mut u32) -> String {
    if let Some(sym) = pid_map.get(pid) {
        return sym.clone();
    }
    *counter += 1;
    let sym = format!("P{}", *counter);
    pid_map.insert(pid.clone(), sym.clone());
    sym
}

/// Convert one `FprofEvent` to the probe's sequence-entry string format.
fn event_to_seq_entry(
    ev: &FprofEvent,
    pid_map: &mut HashMap<Pid, String>,
    counter: &mut u32,
) -> String {
    match ev {
        FprofEvent::Call {
            pid,
            callee,
            caller,
            ..
        } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            let callee_str = format_mfa(callee);
            match caller {
                Some(mfa) => {
                    let caller_str = format_mfa(mfa);
                    format!("call,{psym},callee={callee_str},caller={caller_str}")
                }
                None => format!("call,{psym},callee={callee_str}"),
            }
        }
        FprofEvent::ReturnTo { pid, target, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            match target {
                Some(mfa) => format!("return_to,{psym},target={}", format_mfa(mfa)),
                None => format!("return_to,{psym}"),
            }
        }
        FprofEvent::In { pid, mfa, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            match mfa {
                Some(m) => format!("in,{psym},mfa={}", format_mfa(m)),
                None => format!("in,{psym}"),
            }
        }
        FprofEvent::Out { pid, mfa, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            match mfa {
                Some(m) => format!("out,{psym},mfa={}", format_mfa(m)),
                None => format!("out,{psym}"),
            }
        }
        FprofEvent::GcStart { pid, kind, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            let tag = match kind {
                GcKind::Minor => "gc_minor_start",
                GcKind::Major => "gc_major_start",
                GcKind::Unspecified => "gc_start",
            };
            format!("{tag},{psym}")
        }
        FprofEvent::GcEnd { pid, kind, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            let tag = match kind {
                GcKind::Minor => "gc_minor_end",
                GcKind::Major => "gc_major_end",
                GcKind::Unspecified => "gc_end",
            };
            format!("{tag},{psym}")
        }
        FprofEvent::Spawned { pid, parent, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            let parent_sym = symbolize_pid(parent, pid_map, counter);
            format!("spawned,{psym},parent={parent_sym}")
        }
        FprofEvent::ExceptionFrom { pid, class, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            let class_str = match class {
                ExceptionClass::Error => "error".to_string(),
                ExceptionClass::Exit => "exit".to_string(),
                ExceptionClass::Throw => "throw".to_string(),
                ExceptionClass::Other(a) => a.as_str().to_string(),
            };
            format!("exception_from,{psym},class={class_str}")
        }
        FprofEvent::Exit { pid, .. } => {
            let psym = symbolize_pid(pid, pid_map, counter);
            format!("exit,{psym}")
        }
        FprofEvent::Drop { dropped } => {
            format!("drop,_,n={dropped}")
        }
        FprofEvent::Unknown { .. } => "unknown,_".to_string(),
    }
}

/// Parse an MFA string of the form `"module:function/arity"` back to
/// `Mfa`. Returns `None` if the string does not match that shape.
///
/// This is the inverse of the probe's plain `M:F/A` rendering, which
/// concatenates raw atom names without quoting. It is exact only for
/// the committed corpus, whose module atoms contain no `:` (the
/// arity is split on the *last* `/`, so unquoted fun names containing
/// `/`, such as `-run/0-fun-0-`, round-trip). A module atom
/// containing a colon, or a function atom containing a bare colon,
/// is ambiguous under this rendering: two distinct MFAs can collapse
/// to one key and the lookup can silently select the wrong entry.
/// Recapturing the corpus with a quoting-safe probe rendering is the
/// fix if such atoms ever appear.
fn parse_mfa(s: &str) -> Option<Mfa> {
    use erly_symbols::Atom;

    // Split on the last `/` to separate the arity.
    let slash = s.rfind('/')?;
    let arity: u32 = s[slash + 1..].parse().ok()?;
    let mf = &s[..slash];

    // Split on the first `:` to separate module and function.
    let colon = mf.find(':')?;
    let module_str = &mf[..colon];
    let function_str = &mf[colon + 1..];

    let module = Atom::from_utf8(module_str.as_bytes()).ok()?;
    let function = Atom::from_utf8(function_str.as_bytes()).ok()?;

    Some(Mfa {
        module,
        function,
        arity,
    })
}
