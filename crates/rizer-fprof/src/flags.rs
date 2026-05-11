//! Observed trace-flag inference from a parsed fprof event stream.

use crate::event::FprofEvent;

/// Set of trace-flag categories inferred from the `trace_ts` tag names
/// that appeared in the parsed event stream.
///
/// This is pure inference from the event vocabulary; it is not metadata
/// carried in the trace file (the file has no flag sidecar). Engines use
/// it to reason about what was traced -- for example, absence of `in`/`out`
/// events means the `running` trace flag was off, so own-time cannot be
/// separated from wall-clock time.
///
/// Each field documents the trace flag it corresponds to, using the OTP
/// flag name from `erlang:trace/3` or `fprof:trace/1`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObservedFlags {
    /// `call` trace flag: `{trace_ts, Pid, call, ...}` events present.
    pub call: bool,

    /// `return_to` trace flag: `{trace_ts, Pid, return_to, ...}` events
    /// present. Always paired with `call` in fprof recordings; fprof sets
    /// both at trace start (`fprof.erl:2143-2148`).
    pub return_to: bool,

    /// `running` (or `running_procs`) trace flag: implied by the presence
    /// of `in` or `out` scheduling events. When absent, own-time cannot be
    /// distinguished from scheduler-wait time.
    pub running_procs: bool,

    /// `procs` trace flag: implied by `spawned` (or pre-OTP-19 `spawn`)
    /// events. Controls whether process lifecycle events are written.
    pub procs_spawn: bool,

    /// `procs` trace flag: implied by `exit` events. Same flag as
    /// `procs_spawn`; split into two fields so engines can distinguish
    /// "procs flag on but no exits observed" from "exits observed".
    pub procs_exit: bool,

    /// `garbage_collection` trace flag: implied by `gc_minor_start`,
    /// `gc_minor_end`, `gc_major_start`, `gc_major_end`, `gc_start`,
    /// or `gc_end` events.
    pub garbage_collection: bool,

    /// `exception_from` events present, produced by `exception_trace`
    /// match-spec actions on traced functions. Not a standalone
    /// `erlang:trace/3` flag; requires trace-pattern breakpoints with
    /// the `{exception_trace}` match-spec action.
    pub exception_from: bool,

    /// `{drop, N}` framing events present. Indicates trace messages were
    /// dropped under load; timing data in the recording is unreliable for
    /// the affected window.
    pub drop: bool,
}

impl ObservedFlags {
    /// Compute observed flags by scanning the decoded event stream.
    pub(crate) fn from_events(events: &[FprofEvent]) -> Self {
        let mut flags = ObservedFlags::default();
        for ev in events {
            match ev {
                FprofEvent::Call { .. } => flags.call = true,
                FprofEvent::ReturnTo { .. } => flags.return_to = true,
                FprofEvent::In { .. } | FprofEvent::Out { .. } => {
                    flags.running_procs = true;
                }
                FprofEvent::GcStart { .. } | FprofEvent::GcEnd { .. } => {
                    flags.garbage_collection = true;
                }
                FprofEvent::Spawned { .. } => flags.procs_spawn = true,
                FprofEvent::Exit { .. } => flags.procs_exit = true,
                FprofEvent::ExceptionFrom { .. } => flags.exception_from = true,
                FprofEvent::Drop { .. } => flags.drop = true,
                FprofEvent::Unknown { .. } => {}
            }
        }
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_etf::Term;
    use rizer_symbols::{Atom, Pid};
    use rizer_trace_events::{ExceptionClass, Timestamp};

    use crate::event::{FprofMfa, FprofMfaArgs, GcKind};

    fn pid() -> Pid {
        Pid::new(Atom::from_utf8(b"node@host").expect("valid atom"), 1, 0, 1)
    }

    fn mfa(m: &str, f: &str, a: u32) -> FprofMfa {
        FprofMfa {
            module: Atom::from_utf8(m.as_bytes()).expect("valid atom"),
            function: Atom::from_utf8(f.as_bytes()).expect("valid atom"),
            arity: a,
        }
    }

    fn ts() -> Timestamp {
        Timestamp::NowStyle {
            mega_seconds: 0,
            seconds: 0,
            micro_seconds: 0,
        }
    }

    #[test]
    fn empty_stream_is_all_false() {
        let flags = ObservedFlags::from_events(&[]);
        assert_eq!(flags, ObservedFlags::default());
    }

    #[test]
    fn call_sets_call_flag() {
        let ev = FprofEvent::Call {
            pid: pid(),
            callee: mfa("m", "f", 0),
            caller: None,
            timestamp: ts(),
        };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.call);
        assert!(!flags.return_to);
        assert!(!flags.running_procs);
        assert!(!flags.garbage_collection);
        assert!(!flags.exception_from);
        assert!(!flags.drop);
    }

    #[test]
    fn in_out_set_running_procs_flag() {
        let in_ev = FprofEvent::In {
            pid: pid(),
            mfa: None,
            timestamp: ts(),
        };
        let out_ev = FprofEvent::Out {
            pid: pid(),
            mfa: None,
            timestamp: ts(),
        };
        let flags_in = ObservedFlags::from_events(&[in_ev]);
        let flags_out = ObservedFlags::from_events(&[out_ev]);
        assert!(flags_in.running_procs);
        assert!(flags_out.running_procs);
    }

    #[test]
    fn gc_sets_garbage_collection_flag() {
        let ev = FprofEvent::GcStart {
            pid: pid(),
            kind: GcKind::Minor,
            info: Term::Nil,
            timestamp: ts(),
        };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.garbage_collection);
    }

    #[test]
    fn spawned_sets_procs_spawn_flag() {
        let ev = FprofEvent::Spawned {
            pid: pid(),
            parent: pid(),
            init: FprofMfaArgs::Arity(mfa("m", "f", 0)),
            timestamp: ts(),
        };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.procs_spawn);
        assert!(!flags.procs_exit);
    }

    #[test]
    fn exit_sets_procs_exit_flag() {
        let ev = FprofEvent::Exit {
            pid: pid(),
            reason: Term::Nil,
            timestamp: ts(),
        };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.procs_exit);
        assert!(!flags.procs_spawn);
    }

    #[test]
    fn exception_from_sets_exception_from_flag() {
        let ev = FprofEvent::ExceptionFrom {
            pid: pid(),
            mfa: mfa("m", "f", 0),
            class: ExceptionClass::Throw,
            value: Term::Nil,
            timestamp: ts(),
        };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.exception_from);
    }

    #[test]
    fn drop_sets_drop_flag() {
        let ev = FprofEvent::Drop { dropped: 5 };
        let flags = ObservedFlags::from_events(&[ev]);
        assert!(flags.drop);
    }

    #[test]
    fn unknown_does_not_set_any_flag() {
        let ev = FprofEvent::Unknown { term: Term::Nil };
        let flags = ObservedFlags::from_events(&[ev]);
        assert_eq!(flags, ObservedFlags::default());
    }

    #[test]
    fn all_variants_in_one_stream() {
        let events = vec![
            FprofEvent::Call {
                pid: pid(),
                callee: mfa("m", "f", 0),
                caller: None,
                timestamp: ts(),
            },
            FprofEvent::ReturnTo {
                pid: pid(),
                target: None,
                timestamp: ts(),
            },
            FprofEvent::In {
                pid: pid(),
                mfa: None,
                timestamp: ts(),
            },
            FprofEvent::GcStart {
                pid: pid(),
                kind: GcKind::Minor,
                info: Term::Nil,
                timestamp: ts(),
            },
            FprofEvent::Spawned {
                pid: pid(),
                parent: pid(),
                init: FprofMfaArgs::Arity(mfa("m", "f", 0)),
                timestamp: ts(),
            },
            FprofEvent::Exit {
                pid: pid(),
                reason: Term::Nil,
                timestamp: ts(),
            },
            FprofEvent::ExceptionFrom {
                pid: pid(),
                mfa: mfa("m", "f", 0),
                class: ExceptionClass::Error,
                value: Term::Nil,
                timestamp: ts(),
            },
            FprofEvent::Drop { dropped: 1 },
        ];
        let flags = ObservedFlags::from_events(&events);
        assert!(flags.call);
        assert!(flags.return_to);
        assert!(flags.running_procs);
        assert!(flags.garbage_collection);
        assert!(flags.procs_spawn);
        assert!(flags.procs_exit);
        assert!(flags.exception_from);
        assert!(flags.drop);
    }
}
