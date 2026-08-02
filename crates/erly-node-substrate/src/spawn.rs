//! Inbound spawn-request value types.
//!
//! A host receives a
//! [`SubstrateEvent::SpawnRequest`](crate::SubstrateEvent::SpawnRequest)
//! carrying a [`SpawnRequest`] and replies via
//! [`NodeSubstrate::reply_spawn_request`](crate::NodeSubstrate::reply_spawn_request)
//! with a [`SpawnResponse`]. The substrate owns the deferred reply
//! slot keyed by request ref; the host replies by that ref.

use erly_etf::{BigInt, Sign, Term, term_to_u64};
use erly_symbols::{Atom, Pid};

/// The module, function, and arity of a spawn request.
#[derive(Debug, Clone)]
pub struct SpawnMfa {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Arity.
    pub arity: u32,
}

/// Spawn options extracted from a `SPAWN_REQUEST` message's opts list.
#[derive(Debug, Clone, Default)]
pub struct SpawnOpts {
    /// Whether to link the spawned process to the requester.
    pub link: bool,
    /// Whether to monitor the spawned process from the requester.
    pub monitor: bool,
    /// `{priority, Priority}`.
    pub priority: Option<Atom>,
    /// `{async_dist, true | false}`.
    pub async_dist: Option<bool>,
    /// `{message_queue_data, on_heap | off_heap}`.
    pub message_queue_data: Option<Atom>,
    /// `{min_heap_size, N}`.
    pub min_heap_size: Option<u64>,
    /// `{max_heap_size, Max}`. Kept as a raw term because OTP accepts both
    /// integer and map forms.
    pub max_heap_size: Option<Term>,
    /// `{min_bin_vheap_size, N}`.
    pub min_bin_vheap_size: Option<u64>,
    /// `{fullsweep_after, N}`.
    pub fullsweep_after: Option<u64>,
    /// `{scheduler, N}`.
    pub scheduler: Option<u64>,
    /// `{reply, yes | no | success_only | error_only}`.
    pub reply: Option<Atom>,
    /// `{reply_tag, Tag}`.
    pub reply_tag: Option<Term>,
    /// `{link, Options}`.
    pub link_options: Option<Term>,
    /// `{monitor, Options}`.
    pub monitor_options: Option<Term>,
    /// Any option terms not recognised by the substrate.
    pub other: Vec<Term>,
    /// The non-`nil` tail of an improper `Opts` list, when the peer sent
    /// one (or sent an `Opts` field that was not a list at all).
    ///
    /// OTP answers such a request with a `spawn_reply` carrying `badopt`
    /// and keeps the connection --
    /// `erts_parse_spawn_opts` returns `1`
    /// (`erts/emulator/beam/erl_process.c:12425-12427`) and
    /// `dist.c:2931-2935` folds that into the reply. A host wanting that
    /// parity replies [`SpawnResponse::refused`] with `badopt` whenever
    /// this is `Some`.
    ///
    /// When this is `Some` no other field here is meaningful: OTP
    /// discards its own parse on hitting the tail, and so does this one.
    pub improper_tail: Option<Term>,
}

impl SpawnOpts {
    /// Convert erldist-decoded spawn options into the substrate-facing shape.
    ///
    /// `erly-erldist` preserves option terms it does not yet type. This parser
    /// recognizes OTP's option keys from either the typed erldist variants or
    /// those preserved raw terms, and leaves malformed or unsupported entries
    /// in `other`.
    ///
    /// An improper `Opts` list yields a `SpawnOpts` carrying only
    /// [`improper_tail`](SpawnOpts::improper_tail); see that field.
    pub fn from_erldist_options(options: erly_erldist::SpawnOptList) -> SpawnOpts {
        let options = match options.into_options() {
            Ok(options) => options,
            Err(tail) => {
                return SpawnOpts {
                    improper_tail: Some(tail),
                    ..SpawnOpts::default()
                };
            }
        };
        let mut out = SpawnOpts::default();
        for opt in options {
            match opt {
                erly_erldist::SpawnOption::Link => out.link = true,
                erly_erldist::SpawnOption::Monitor => out.monitor = true,
                erly_erldist::SpawnOption::Priority(priority) => out.priority = Some(priority),
                erly_erldist::SpawnOption::MaxHeapSize(max) => {
                    out.max_heap_size = Some(u64_to_term(max));
                }
                erly_erldist::SpawnOption::Other(term) => out.apply_term(term),
                _ => {}
            }
        }
        out
    }

    fn apply_term(&mut self, term: Term) {
        if let Term::Atom(atom) = &term {
            match atom.as_str() {
                "link" => {
                    self.link = true;
                    return;
                }
                "monitor" => {
                    self.monitor = true;
                    return;
                }
                _ => {}
            }
        }

        let Term::Tuple(elements) = &term else {
            self.other.push(term);
            return;
        };
        if elements.len() != 2 {
            self.other.push(term);
            return;
        }
        let Term::Atom(key) = &elements[0] else {
            self.other.push(term);
            return;
        };
        let value = elements[1].clone();
        match key.as_str() {
            "priority" => self.set_atom_option(term, &value, |this, atom| {
                this.priority = Some(atom);
            }),
            "async_dist" => match bool_atom(&value) {
                Some(enabled) => self.async_dist = Some(enabled),
                None => self.other.push(term),
            },
            "message_queue_data" => self.set_atom_option(term, &value, |this, atom| {
                this.message_queue_data = Some(atom);
            }),
            "min_heap_size" => self.set_u64_option(term, &value, |this, n| {
                this.min_heap_size = Some(n);
            }),
            "max_heap_size" => self.max_heap_size = Some(value),
            "min_bin_vheap_size" => self.set_u64_option(term, &value, |this, n| {
                this.min_bin_vheap_size = Some(n);
            }),
            "fullsweep_after" => self.set_u64_option(term, &value, |this, n| {
                this.fullsweep_after = Some(n);
            }),
            "scheduler" => self.set_u64_option(term, &value, |this, n| {
                this.scheduler = Some(n);
            }),
            "reply" => self.set_atom_option(term, &value, |this, atom| {
                this.reply = Some(atom);
            }),
            "reply_tag" => self.reply_tag = Some(value),
            "link" => {
                self.link = true;
                self.link_options = Some(value);
            }
            "monitor" => {
                self.monitor = true;
                self.monitor_options = Some(value);
            }
            _ => self.other.push(term),
        }
    }

    fn set_atom_option(&mut self, term: Term, value: &Term, set: impl FnOnce(&mut Self, Atom)) {
        match value {
            Term::Atom(atom) => set(self, atom.clone()),
            _ => self.other.push(term),
        }
    }

    fn set_u64_option(&mut self, term: Term, value: &Term, set: impl FnOnce(&mut Self, u64)) {
        match term_to_u64(value) {
            Some(n) => set(self, n),
            None => self.other.push(term),
        }
    }
}

fn bool_atom(term: &Term) -> Option<bool> {
    match term {
        Term::Atom(atom) if atom.as_str() == "true" => Some(true),
        Term::Atom(atom) if atom.as_str() == "false" => Some(false),
        _ => None,
    }
}

fn u64_to_term(n: u64) -> Term {
    if n <= i32::MAX as u64 {
        return Term::Integer(n as i32);
    }
    let mut digits = n.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

/// A fully-decoded inbound `SPAWN_REQUEST` or `SPAWN_REQUEST_TT` message.
#[derive(Debug, Clone)]
pub struct SpawnRequest {
    /// The requesting process.
    pub from: Pid,
    /// The request reference. Used as the SPAWN_REPLY correlation key,
    /// and as the key a host passes to
    /// [`reply_spawn_request`](crate::NodeSubstrate::reply_spawn_request).
    pub ref_: erly_symbols::Ref,
    /// The group leader pid from the dedicated `SPAWN_REQUEST`
    /// control-tuple field. OTP does not carry group leader in the opts
    /// list.
    pub group_leader: Pid,
    /// The requested MFA.
    pub mfa: SpawnMfa,
    /// The spawn argument list as a single payload term, matching OTP's
    /// wire shape (`dist.c:1842-1876`). The spawned process
    /// destructures this term itself; the substrate does not parse
    /// individual arguments. Typically a `Term::List` or `Term::Nil`
    /// for zero-argument calls.
    pub args: Term,
    /// The spawn options.
    pub opts: SpawnOpts,
    /// The trace token term, if this was a `SPAWN_REQUEST_TT` (op 30).
    pub trace_token: Option<Term>,
}

/// The reply to a `SPAWN_REQUEST`.
#[derive(Debug, Clone)]
pub enum SpawnResponse {
    /// Accepted: here is the local pid we spawned.
    Accepted {
        /// The freshly-spawned local pid.
        pid: Pid,
    },
    /// Refused: reply SPAWN_REPLY with this error reason atom.
    Refused {
        /// The refuse reason atom. OTP-canonical values: `system_limit`,
        /// `badopt`, `argument_list_decode_failure`.
        reason: Atom,
    },
}

impl SpawnResponse {
    /// `SpawnResponse::Accepted { pid }`.
    pub fn accepted(pid: Pid) -> SpawnResponse {
        SpawnResponse::Accepted { pid }
    }

    /// `SpawnResponse::Refused { reason }`.
    pub fn refused(reason: Atom) -> SpawnResponse {
        SpawnResponse::Refused { reason }
    }

    /// `SpawnResponse::Refused { reason: atom("system_limit") }`.
    pub fn refused_system_limit() -> SpawnResponse {
        SpawnResponse::refused(Atom::known("system_limit"))
    }
}

#[cfg(test)]
mod tests {
    use erly_erldist::SpawnOption;

    use super::*;

    fn atom(name: &str) -> Atom {
        Atom::known(name)
    }

    fn tuple(key: &str, value: Term) -> Term {
        Term::Tuple(vec![Term::Atom(atom(key)), value])
    }

    #[test]
    fn spawn_opts_structures_otp_known_options() {
        let reply_tag = Term::Reference(
            erly_symbols::Ref::new(atom("caller@host"), 1, &[9, 0, 0]).expect("valid ref"),
        );
        let max_heap = Term::Tuple(vec![
            Term::Atom(atom("size")),
            Term::Integer(1_000),
            Term::Atom(atom("kill")),
            Term::Atom(atom("true")),
        ]);

        let opts = SpawnOpts::from_erldist_options(
            vec![
                SpawnOption::Link,
                SpawnOption::Monitor,
                SpawnOption::Priority(atom("high")),
                SpawnOption::MaxHeapSize(u64::MAX),
                SpawnOption::Other(tuple("async_dist", Term::Atom(atom("true")))),
                SpawnOption::Other(tuple("message_queue_data", Term::Atom(atom("off_heap")))),
                SpawnOption::Other(tuple("min_heap_size", Term::Integer(233))),
                SpawnOption::Other(tuple("max_heap_size", max_heap.clone())),
                SpawnOption::Other(tuple("min_bin_vheap_size", Term::Integer(377))),
                SpawnOption::Other(tuple("fullsweep_after", Term::Integer(13))),
                SpawnOption::Other(tuple("scheduler", Term::Integer(2))),
                SpawnOption::Other(tuple("reply", Term::Atom(atom("success_only")))),
                SpawnOption::Other(tuple("reply_tag", reply_tag.clone())),
                SpawnOption::Other(tuple("link", Term::Nil)),
                SpawnOption::Other(tuple("monitor", Term::Nil)),
            ]
            .into(),
        );

        assert!(opts.link);
        assert!(opts.monitor);
        assert_eq!(opts.priority, Some(atom("high")));
        assert_eq!(opts.async_dist, Some(true));
        assert_eq!(opts.message_queue_data, Some(atom("off_heap")));
        assert_eq!(opts.min_heap_size, Some(233));
        assert_eq!(opts.max_heap_size, Some(max_heap));
        assert_eq!(opts.min_bin_vheap_size, Some(377));
        assert_eq!(opts.fullsweep_after, Some(13));
        assert_eq!(opts.scheduler, Some(2));
        assert_eq!(opts.reply, Some(atom("success_only")));
        assert_eq!(opts.reply_tag, Some(reply_tag));
        assert_eq!(opts.link_options, Some(Term::Nil));
        assert_eq!(opts.monitor_options, Some(Term::Nil));
        assert!(opts.other.is_empty());
    }

    #[test]
    fn spawn_opts_preserves_group_leader_option_as_other() {
        let pid = Pid::new(atom("caller@host"), 1, 0, 1);
        let opts = SpawnOpts::from_erldist_options(
            vec![SpawnOption::Other(tuple(
                "group_leader",
                Term::Pid(pid.clone()),
            ))]
            .into(),
        );

        assert_eq!(
            opts.other,
            vec![tuple("group_leader", Term::Pid(pid))],
            "group_leader is a dedicated SPAWN_REQUEST field, not an opts-list field"
        );
    }

    #[test]
    fn spawn_opts_improper_list_surfaces_tail_and_nothing_else() {
        let opts = SpawnOpts::from_erldist_options(erly_erldist::SpawnOptList::improper(
            vec![SpawnOption::Link, SpawnOption::Monitor],
            Term::SmallInteger(7),
        ));

        assert_eq!(
            opts.improper_tail,
            Some(Term::SmallInteger(7)),
            "the tail must reach the host so it can answer badopt"
        );
        // OTP discards its parse on hitting the tail; so do we. A host that
        // read `link` here would act on options the peer's request never
        // legitimately carried.
        assert!(!opts.link);
        assert!(!opts.monitor);
        assert!(opts.other.is_empty());
    }

    #[test]
    fn spawn_opts_proper_list_has_no_improper_tail() {
        let opts = SpawnOpts::from_erldist_options(vec![SpawnOption::Link].into());

        assert_eq!(opts.improper_tail, None);
        assert!(opts.link);
    }

    #[test]
    fn spawn_opts_max_heap_size_u64_max_does_not_truncate() {
        let opts = SpawnOpts::from_erldist_options(vec![SpawnOption::MaxHeapSize(u64::MAX)].into());

        match opts.max_heap_size.as_ref().expect("max_heap_size present") {
            Term::BigInt(b) => {
                assert_eq!(b.sign, Sign::Positive, "BigInt must be positive");
                let mut bytes = [0u8; 8];
                let len = b.digits.len().min(8);
                bytes[..len].copy_from_slice(&b.digits[..len]);
                assert_eq!(u64::from_le_bytes(bytes), u64::MAX);
            }
            Term::Integer(n) => {
                panic!("MaxHeapSize(u64::MAX) must not truncate to Term::Integer({n})")
            }
            other => panic!("expected BigInt term, got {other:?}"),
        }
    }

    #[test]
    fn malformed_known_options_stay_in_other() {
        let bad_priority = tuple("priority", Term::Integer(1));
        let bad_async = tuple("async_dist", Term::Atom(atom("maybe")));
        let bad_min_heap = tuple("min_heap_size", Term::Integer(-1));

        let opts = SpawnOpts::from_erldist_options(
            vec![
                SpawnOption::Other(bad_priority.clone()),
                SpawnOption::Other(bad_async.clone()),
                SpawnOption::Other(bad_min_heap.clone()),
            ]
            .into(),
        );

        assert_eq!(opts.other, vec![bad_priority, bad_async, bad_min_heap]);
        assert_eq!(opts.priority, None);
        assert_eq!(opts.async_dist, None);
        assert_eq!(opts.min_heap_size, None);
    }
}
