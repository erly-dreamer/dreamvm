//! OTP `pg` scope peer-broadcast protocol: wire shapes and pure codec.
//!
//! This module is the sans-io heart of the cross-node sync protocol. It
//! encodes and decodes the `discover` / `local_data` / `update` exchange
//! between `pg` scope processes on different nodes, plus the OTP 23-28
//! legacy `sync` / `join` / `leave` forms, so that [`crate::PgHost`] can
//! drive the protocol state machine over any runtime without the wire details
//! leaking into the state logic.
//!
//! # OTP source
//!
//! The protocol lives in two OTP-29 modules:
//!
//! - `data_publisher.erl` -- the generic eventually-consistent broadcast
//!   gen_server. It owns the peer map, sync-on-connect, disconnect-driven
//!   removal, and the version-translated broadcast
//!   (`~/github/erlang/otp/lib/kernel/src/data_publisher.erl`).
//! - `pg.erl` -- the `data_publisher` callback module. It defines the
//!   concrete `version/0` (= 1), `data_diff/2`, `update_local_data/2`, and
//!   the `translate_*` legacy bridges
//!   (`~/github/erlang/otp/lib/kernel/src/pg.erl`).
//!
//! # Versions
//!
//! - **Version 1** -- OTP 29+, the `data_publisher` wire form: `discover`,
//!   `local_data`, `update` (`pg.erl::version/0` line 434).
//! - **Version 0** -- OTP 23-28, the legacy gen_server form: `sync`, `join`,
//!   `leave`. A v1 node negotiates down to a v0 peer via `pg`'s
//!   `translate_local_data/3` (line 589) and `translate_update/3` (line 563).
//!   `discover` itself is version-agnostic; the version field rides inside
//!   it so each side learns the other's version on first contact
//!   (`data_publisher.erl::init/1` line 173, `handle_info({discover,...})`
//!   line 208).
//!
//! # Wire shapes (version 1, OTP 29+)
//!
//! - `{discover, Peer :: pid(), Version :: 0 | 1}` -- discovery probe
//!   broadcast on start / nodeup (`data_publisher.erl` lines 173, 257).
//! - `{local_data, Peer :: pid(), Version, LocalData :: #{group() => [pid()]}}`
//!   -- full local snapshot, the reply to `discover`
//!   (`data_publisher.erl` line 218; built by `translate_local_data/3`
//!   line 318). `LocalData` is a map on the wire for a v1 peer.
//! - `{update, Peer :: pid(), Update :: [{group(), Add :: [pid()],
//!   Remove :: [pid()]}]}` -- a membership delta broadcast to peers on a
//!   local join/leave (`data_publisher.erl` line 308 builds `{update,
//!   self(), TranslatedUpdate}`; consumed at line 236).
//!
//! # Wire shapes (version 0, OTP 23-28 legacy)
//!
//! - `{sync, Peer :: pid(), [{group(), [pid()]}]}` -- the v0 equivalent of
//!   `local_data`; a proplist rather than a map (`pg.erl::translate_message`
//!   line 622, `translate_local_data` line 590).
//! - `{join, Peer :: pid(), Group :: group(), PidOrPids}` -- a v0 join
//!   delta (`pg.erl::translate_message` line 603, `translate_update`
//!   line 575).
//! - `{leave, Peer :: pid(), PidOrPids, Groups :: [group()]}` -- a v0 leave
//!   delta (`pg.erl::translate_message` line 606, `translate_update`
//!   line 569).
//!
//! `discover` carries the version field in both directions, so even a v0
//! peer's `discover` is `{discover, Peer, 0}` once translated
//! (`pg.erl::translate_message` line 625).

use std::collections::BTreeMap;

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// The protocol version a peer speaks.
///
/// `Self::v1` is the OTP-29 `data_publisher` form; `Self::v0` is the
/// OTP 23-28 legacy gen_server form. Our own version is always
/// [`PeerVersion::V1`] (`pg.erl::version/0` line 434 returns `1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerVersion {
    /// OTP 23-28 legacy form: `sync` / `join` / `leave`.
    V0,
    /// OTP 29+ `data_publisher` form: `discover` / `local_data` / `update`.
    V1,
}

impl PeerVersion {
    /// Our own protocol version. OTP `pg:version/0` returns `1`
    /// (`pg.erl` line 434).
    pub const OURS: PeerVersion = PeerVersion::V1;

    /// Encode the version as the integer term carried in `discover`.
    fn to_term(self) -> Term {
        match self {
            PeerVersion::V0 => Term::SmallInteger(0),
            PeerVersion::V1 => Term::SmallInteger(1),
        }
    }

    /// Decode the integer version field. Any value other than `0` is treated
    /// as `1`, matching OTP's `translate_update(1, _, Update)` /
    /// `translate_local_data(1, _, LocalState)` catch-all clauses
    /// (`pg.erl` lines 582, 591) which treat every non-zero peer version the
    /// same as a current peer.
    fn from_term(term: &Term) -> PeerVersion {
        match term_to_i64(term) {
            Some(0) => PeerVersion::V0,
            _ => PeerVersion::V1,
        }
    }
}

/// A single per-group membership delta: pids added and removed.
///
/// Mirrors OTP's `{group(), Add :: [pid()], Remove :: [pid()]}` update tuple
/// (`pg.erl::update_local_data/2` line 457, `data_diff/2` line 530).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupDelta {
    /// The group key. OTP `group() :: term()` (`pg.erl:168`).
    pub group: Term,
    /// Pids joining the group.
    pub add: Vec<Pid>,
    /// Pids leaving the group.
    pub remove: Vec<Pid>,
}

/// An inbound protocol message decoded from a peer.
///
/// The legacy v0 shapes (`sync` / `join` / `leave`) are normalised into the
/// same three logical variants as the v1 shapes, exactly as OTP's
/// `pg:translate_message/2` rewrites them before `data_publisher` handles
/// them (`pg.erl` lines 603-626). The state machine therefore handles three
/// cases, not six.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerMessage {
    /// `{discover, Peer, Version}` -- a peer announced itself.
    Discover {
        /// The peer's scope pid.
        peer: Pid,
        /// The peer's protocol version.
        version: PeerVersion,
    },
    /// `{local_data, Peer, Version, LocalData}` (v1) or `{sync, Peer, ...}`
    /// (v0) -- a peer's full local snapshot.
    LocalData {
        /// The peer's scope pid.
        peer: Pid,
        /// The peer's protocol version.
        version: PeerVersion,
        /// The peer's per-group local membership.
        local: Vec<(Term, Vec<Pid>)>,
    },
    /// `{update, Peer, Update}` (v1) or `{join,...}` / `{leave,...}` (v0) --
    /// a membership delta from a peer.
    Update {
        /// The peer's scope pid.
        peer: Pid,
        /// The per-group deltas.
        deltas: Vec<GroupDelta>,
    },
}

/// Decode an inbound mailbox term into a [`PeerMessage`], if it is one.
///
/// Returns `None` for any term that is not a recognised pg protocol message
/// -- the state machine ignores those, matching `data_publisher.erl`'s
/// catch-all `handle_info(Message, State)` which drops unrecognised input
/// (line 275, falling through to `{noreply, State}` when `translate_message`
/// is absent or returns nothing).
pub fn decode_peer_message(term: &Term) -> Option<PeerMessage> {
    // OTP sends the `local_data` / `sync` reply to a discover via
    // `gen_server:cast` (`data_publisher.erl::handle_info({discover,...})`
    // line 209), so on the wire it arrives wrapped in a `{'$gen_cast', Msg}`
    // envelope. A real `data_publisher` peer unwraps it in `handle_cast/2`
    // (line 193). We peel the same envelope here so the inner message decodes
    // uniformly. `discover` and `update` are sent via `erlang:send`
    // (`data_publisher.erl::do_send` line 327) and arrive bare.
    let term = unwrap_gen_cast(term);
    let elems = match term {
        Term::Tuple(elems) => elems.as_slice(),
        _ => return None,
    };
    let tag = match elems.first() {
        Some(Term::Atom(a)) => a.as_str(),
        _ => return None,
    };
    match (tag, elems.len()) {
        // {discover, Peer, Version}
        ("discover", 3) => {
            let peer = as_pid(&elems[1])?;
            let version = PeerVersion::from_term(&elems[2]);
            Some(PeerMessage::Discover { peer, version })
        }
        // {local_data, Peer, Version, LocalData} (v1)
        ("local_data", 4) => {
            let peer = as_pid(&elems[1])?;
            let version = PeerVersion::from_term(&elems[2]);
            let local = decode_local_data_map(&elems[3])?;
            Some(PeerMessage::LocalData {
                peer,
                version,
                local,
            })
        }
        // {sync, Peer, [{Group, [Pid]}]} (v0 legacy; pg.erl:622)
        ("sync", 3) => {
            let peer = as_pid(&elems[1])?;
            let local = decode_local_data_proplist(&elems[2])?;
            Some(PeerMessage::LocalData {
                peer,
                version: PeerVersion::V0,
                local,
            })
        }
        // {update, Peer, [{Group, Add, Remove}]} (v1)
        ("update", 3) => {
            let peer = as_pid(&elems[1])?;
            let deltas = decode_update_list(&elems[2])?;
            Some(PeerMessage::Update { peer, deltas })
        }
        // {join, Peer, Group, PidOrPids} (v0 legacy; pg.erl:603)
        ("join", 4) => {
            let peer = as_pid(&elems[1])?;
            let group = elems[2].clone();
            let add = as_pid_or_pids(&elems[3])?;
            Some(PeerMessage::Update {
                peer,
                deltas: vec![GroupDelta {
                    group,
                    add,
                    remove: vec![],
                }],
            })
        }
        // {leave, Peer, PidOrPids, Groups} (v0 legacy; pg.erl:606)
        ("leave", 4) => {
            let peer = as_pid(&elems[1])?;
            let remove = as_pid_or_pids(&elems[2])?;
            let groups = as_term_list(&elems[3])?;
            let deltas = groups
                .into_iter()
                .map(|group| GroupDelta {
                    group,
                    add: vec![],
                    remove: remove.clone(),
                })
                .collect();
            Some(PeerMessage::Update { peer, deltas })
        }
        _ => None,
    }
}

/// Build a `{discover, Peer, Version}` term.
///
/// `Version` is always our own version on the wire -- the version field
/// announces *our* version to the peer (`data_publisher.erl::init/1` line 173
/// sends `State#state.version`).
pub fn encode_discover(self_pid: &Pid) -> Term {
    Term::Tuple(vec![
        atom_term("discover"),
        Term::Pid(self_pid.clone()),
        PeerVersion::OURS.to_term(),
    ])
}

/// Build the `local_data` (v1) or `sync` (v0) discover-reply for a peer of the
/// given version, carrying our full local membership snapshot, wrapped in the
/// `{'$gen_cast', Msg}` envelope OTP puts on the wire for this reply.
///
/// Version-negotiated per OTP `pg:translate_local_data/3`: a v1 peer gets the
/// map-shaped `{local_data, Self, PeerVersion, #{Group => Pids}}`
/// (`data_publisher.erl::translate_local_data/3` line 318); a v0 peer gets the
/// proplist-shaped `{sync, Self, [{Group, Pids}]}` (`pg.erl` line 590).
///
/// # The `$gen_cast` envelope
///
/// Unlike `discover` and `update` -- which OTP sends bare via `erlang:send`
/// (`data_publisher.erl::do_send` line 327) -- the discover *reply* is sent
/// via `gen_server:cast(Peer, translate_local_data(...))`
/// (`data_publisher.erl::handle_info({discover,...})` line 209). `gen_server:cast`
/// wraps its payload in a `{'$gen_cast', Msg}` two-tuple on the wire, which the
/// receiving `data_publisher` peels in `handle_cast/2` (line 193) before
/// dispatching to `handle_info/2`. This holds for *both* versions: the v0
/// `{sync, ...}` reply is the `{'$plain_message', Message}` that
/// `translate_local_data/3` (line 315) returns bare and then casts, so it too
/// rides inside `$gen_cast` on the wire.
///
/// We therefore wrap here so an OTP `data_publisher` peer's `handle_cast/2`
/// actually sees our reply (a bare `{local_data, ...}` would fall through to
/// the unrecognised-`handle_info` catch-all at line 275 and be dropped).
/// [`decode_peer_message`] peels the same envelope on receive, so the
/// DREAM<->DREAM round-trip is unaffected: we send wrapped, we peel wrapped.
pub fn encode_local_data(
    self_pid: &Pid,
    peer_version: PeerVersion,
    local: &[(Term, Vec<Pid>)],
) -> Term {
    let reply = match peer_version {
        PeerVersion::V1 => Term::Tuple(vec![
            atom_term("local_data"),
            Term::Pid(self_pid.clone()),
            // OTP echoes the *peer's* version in the local_data envelope
            // (data_publisher.erl::translate_local_data/3 line 318 passes the
            // peer Version straight through).
            peer_version.to_term(),
            encode_local_data_map(local),
        ]),
        PeerVersion::V0 => Term::Tuple(vec![
            atom_term("sync"),
            Term::Pid(self_pid.clone()),
            encode_local_data_proplist(local),
        ]),
    };
    wrap_gen_cast(reply)
}

/// Build the `update` (v1) or legacy `join`/`leave` (v0) broadcast for a peer
/// of the given version, carrying a set of per-group deltas.
///
/// Returns one or more terms: a v1 peer receives a single
/// `{update, Self, [{Group, Add, Remove}]}`; a v0 peer receives a list of
/// `{leave, Self, Remove, Groups}` then `{join, Self, Group, Add}` plain
/// messages, exactly as OTP's `pg:translate_update/3` splits a v1 update for
/// a v0 peer (`pg.erl` lines 563-581; `data_publisher.erl::translate_update/3`
/// line 305 sends the `$plain_messages` list verbatim).
pub fn encode_update(
    self_pid: &Pid,
    peer_version: PeerVersion,
    deltas: &[GroupDelta],
) -> Vec<Term> {
    match peer_version {
        PeerVersion::V1 => vec![Term::Tuple(vec![
            atom_term("update"),
            Term::Pid(self_pid.clone()),
            encode_update_list(deltas),
        ])],
        PeerVersion::V0 => encode_update_legacy(self_pid, deltas),
    }
}

/// Split a v1 update into v0 `{leave,...}` + `{join,...}` plain messages.
///
/// Mirrors `pg:translate_update(1, 0, Update)` (`pg.erl` lines 563-581):
/// the leave messages are grouped by the removed pid set, the join messages
/// are emitted per group, and leaves precede joins.
fn encode_update_legacy(self_pid: &Pid, deltas: &[GroupDelta]) -> Vec<Term> {
    // Group leaves by their removed-pid set, so a single {leave, Self,
    // Remove, Groups} covers every group sharing that removal -- the
    // maps:groups_from_list keyed on Remove in pg.erl line 564.
    let mut leaves: BTreeMap<Vec<Pid>, Vec<Term>> = BTreeMap::new();
    for d in deltas {
        if !d.remove.is_empty() {
            leaves
                .entry(d.remove.clone())
                .or_default()
                .push(d.group.clone());
        }
    }
    let mut out: Vec<Term> = Vec::new();
    for (remove, groups) in leaves {
        out.push(Term::Tuple(vec![
            atom_term("leave"),
            Term::Pid(self_pid.clone()),
            pid_list(&remove),
            term_list(&groups),
        ]));
    }
    for d in deltas {
        if !d.add.is_empty() {
            out.push(Term::Tuple(vec![
                atom_term("join"),
                Term::Pid(self_pid.clone()),
                d.group.clone(),
                pid_list(&d.add),
            ]));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Term encode/decode helpers (pure)
// ---------------------------------------------------------------------------

pub(crate) fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("static protocol atom"))
}

/// Encode a per-group local snapshot as a v1 `#{Group => [Pid]}` map term.
fn encode_local_data_map(local: &[(Term, Vec<Pid>)]) -> Term {
    Term::Map(
        local
            .iter()
            .map(|(g, pids)| (g.clone(), pid_list(pids)))
            .collect(),
    )
}

/// Encode a per-group local snapshot as a v0 `[{Group, [Pid]}]` proplist term.
fn encode_local_data_proplist(local: &[(Term, Vec<Pid>)]) -> Term {
    let elements = local
        .iter()
        .map(|(g, pids)| Term::Tuple(vec![g.clone(), pid_list(pids)]))
        .collect::<Vec<_>>();
    list_from(elements)
}

/// Encode a list of deltas as a v1 `[{Group, Add, Remove}]` list term.
fn encode_update_list(deltas: &[GroupDelta]) -> Term {
    let elements = deltas
        .iter()
        .map(|d| Term::Tuple(vec![d.group.clone(), pid_list(&d.add), pid_list(&d.remove)]))
        .collect::<Vec<_>>();
    list_from(elements)
}

fn decode_local_data_map(term: &Term) -> Option<Vec<(Term, Vec<Pid>)>> {
    match term {
        Term::Map(pairs) => pairs
            .iter()
            .map(|(g, pids)| Some((g.clone(), as_pid_list(pids)?)))
            .collect(),
        _ => None,
    }
}

fn decode_local_data_proplist(term: &Term) -> Option<Vec<(Term, Vec<Pid>)>> {
    let elements = as_term_list(term)?;
    elements
        .iter()
        .map(|e| match e {
            Term::Tuple(t) if t.len() == 2 => Some((t[0].clone(), as_pid_list(&t[1])?)),
            _ => None,
        })
        .collect()
}

fn decode_update_list(term: &Term) -> Option<Vec<GroupDelta>> {
    let elements = as_term_list(term)?;
    elements
        .iter()
        .map(|e| match e {
            Term::Tuple(t) if t.len() == 3 => Some(GroupDelta {
                group: t[0].clone(),
                add: as_pid_list(&t[1])?,
                remove: as_pid_list(&t[2])?,
            }),
            _ => None,
        })
        .collect()
}

/// Build a proper Erlang list term from a slice of pids; `[]` for empty.
pub(crate) fn pid_list(pids: &[Pid]) -> Term {
    list_from(pids.iter().cloned().map(Term::Pid).collect())
}

/// Build a proper Erlang list term from a slice of group terms; `[]` for empty.
fn term_list(terms: &[Term]) -> Term {
    list_from(terms.to_vec())
}

fn list_from(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn as_pid(term: &Term) -> Option<Pid> {
    match term {
        Term::Pid(p) => Some(p.clone()),
        _ => None,
    }
}

/// Decode a proper list of pids. `Term::Nil` decodes to an empty vector.
fn as_pid_list(term: &Term) -> Option<Vec<Pid>> {
    match term {
        Term::Nil => Some(vec![]),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
            elements.iter().map(as_pid).collect()
        }
        _ => None,
    }
}

/// Decode a `pid() | [pid()]` term (OTP `to_list/1`, pg.erl:648): a single
/// pid widens to a one-element vector; a proper list decodes element-wise.
fn as_pid_or_pids(term: &Term) -> Option<Vec<Pid>> {
    match term {
        Term::Pid(p) => Some(vec![p.clone()]),
        _ => as_pid_list(term),
    }
}

/// Decode a proper list of arbitrary terms. `Term::Nil` decodes to empty.
fn as_term_list(term: &Term) -> Option<Vec<Term>> {
    match term {
        Term::Nil => Some(vec![]),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => Some(elements.clone()),
        _ => None,
    }
}

/// Wrap a term in the `{'$gen_cast', Msg}` envelope `gen_server:cast` puts on
/// the wire.
///
/// The inverse of [`unwrap_gen_cast`]. Used for the discover reply, which OTP
/// sends via `gen_server:cast` (`data_publisher.erl` line 209) rather than
/// the bare `erlang:send` it uses for `discover` and `update`.
fn wrap_gen_cast(msg: Term) -> Term {
    Term::Tuple(vec![atom_term("$gen_cast"), msg])
}

/// Peel a `{'$gen_cast', Msg}` envelope, returning the inner `Msg`.
///
/// OTP delivers the `local_data` / `sync` reply via `gen_server:cast`
/// (`data_publisher.erl` line 209), which wraps it in this two-tuple. Any
/// other term is returned unchanged.
fn unwrap_gen_cast(term: &Term) -> &Term {
    if let Term::Tuple(elems) = term
        && elems.len() == 2
        && let Term::Atom(a) = &elems[0]
        && a.as_str() == "$gen_cast"
    {
        return &elems[1];
    }
    term
}

fn term_to_i64(term: &Term) -> Option<i64> {
    match term {
        Term::SmallInteger(n) => Some(*n as i64),
        Term::Integer(n) => Some(*n as i64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(node: &str, id: u32) -> Pid {
        Pid::new(Atom::known(node), id, 0, 1)
    }

    fn group(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    /// Assert a term is the `{'$gen_cast', Inner}` envelope and return `Inner`.
    ///
    /// This is the wire-form check the bug was about: a real OTP
    /// `data_publisher` reaches the `local_data` reply only via its
    /// `handle_cast/2`, so the reply must carry the `$gen_cast` envelope on
    /// the wire (`data_publisher.erl` line 209). A bare reply is dropped by
    /// the receiver's unrecognised-`handle_info` catch-all (line 275).
    fn expect_gen_cast(term: &Term) -> &Term {
        match term {
            Term::Tuple(elems)
                if elems.len() == 2
                    && matches!(&elems[0], Term::Atom(a) if a.as_str() == "$gen_cast") =>
            {
                &elems[1]
            }
            other => panic!("expected {{'$gen_cast', _}} envelope, got {other:?}"),
        }
    }

    // -- The bug: encode_local_data must wrap in $gen_cast. ----------------

    #[test]
    fn encode_local_data_v1_wraps_in_gen_cast() {
        let self_pid = pid("dream@h", 1);
        let member = pid("dream@h", 2);
        let local = vec![(group("g"), vec![member.clone()])];

        let wire = encode_local_data(&self_pid, PeerVersion::V1, &local);

        // Outer envelope is {'$gen_cast', _}: the bug was emitting the inner
        // tuple bare, which a real OTP data_publisher would drop.
        let inner = expect_gen_cast(&wire);

        // Inner is the bare {local_data, Self, 1, #{g => [Member]}} tuple.
        match inner {
            Term::Tuple(elems) => {
                assert_eq!(elems.len(), 4, "local_data is a 4-tuple");
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "local_data"));
            }
            other => panic!("expected local_data tuple inside envelope, got {other:?}"),
        }
    }

    #[test]
    fn encode_local_data_v0_sync_wraps_in_gen_cast() {
        // The legacy v0 reply is also cast on the wire: OTP's
        // translate_local_data/3 (data_publisher.erl line 315) returns the
        // {sync,...} as a bare $plain_message which handle_info then casts
        // (line 209). So even sync rides inside $gen_cast.
        let self_pid = pid("dream@h", 1);
        let member = pid("dream@h", 2);
        let local = vec![(group("g"), vec![member])];

        let wire = encode_local_data(&self_pid, PeerVersion::V0, &local);
        let inner = expect_gen_cast(&wire);

        match inner {
            Term::Tuple(elems) => {
                assert_eq!(elems.len(), 3, "sync is a 3-tuple");
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "sync"));
            }
            other => panic!("expected sync tuple inside envelope, got {other:?}"),
        }
    }

    #[test]
    fn discover_and_update_stay_bare() {
        // discover and update are sent via erlang:send (do_send, line 327),
        // not cast -- they must NOT be wrapped. Guards against a future
        // over-eager "wrap everything" regression.
        let self_pid = pid("dream@h", 1);
        let discover = encode_discover(&self_pid);
        assert!(
            matches!(&discover, Term::Tuple(e) if matches!(&e[0], Term::Atom(a) if a.as_str() == "discover")),
            "discover is bare, got {discover:?}"
        );

        let deltas = vec![GroupDelta {
            group: group("g"),
            add: vec![pid("dream@h", 2)],
            remove: vec![],
        }];
        for term in encode_update(&self_pid, PeerVersion::V1, &deltas) {
            assert!(
                matches!(&term, Term::Tuple(e) if matches!(&e[0], Term::Atom(a) if a.as_str() == "update")),
                "update is bare, got {term:?}"
            );
        }
    }

    // -- DREAM<->DREAM round-trip: encode wrapped, decode peels back. -------

    #[test]
    fn local_data_round_trips_through_decode_v1() {
        // DREAM sends the wrapped reply; DREAM's own decoder peels $gen_cast
        // and recovers the identical logical message. This is the
        // DREAM<->DREAM convergence guarantee the wrap must not break.
        let self_pid = pid("dream@h", 1);
        let m1 = pid("dream@h", 2);
        let m2 = pid("dream@h", 3);
        let local = vec![(group("g"), vec![m1.clone(), m2.clone()])];

        let wire = encode_local_data(&self_pid, PeerVersion::V1, &local);
        match decode_peer_message(&wire) {
            Some(PeerMessage::LocalData {
                peer,
                version,
                local: decoded,
            }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(version, PeerVersion::V1);
                assert_eq!(decoded, vec![(group("g"), vec![m1, m2])]);
            }
            other => panic!("expected LocalData after round-trip, got {other:?}"),
        }
    }

    #[test]
    fn local_data_round_trips_through_decode_v0() {
        let self_pid = pid("dream@h", 1);
        let m = pid("dream@h", 2);
        let local = vec![(group("g"), vec![m.clone()])];

        let wire = encode_local_data(&self_pid, PeerVersion::V0, &local);
        match decode_peer_message(&wire) {
            Some(PeerMessage::LocalData {
                peer,
                version,
                local: decoded,
            }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(version, PeerVersion::V0);
                assert_eq!(decoded, vec![(group("g"), vec![m])]);
            }
            other => panic!("expected LocalData after round-trip, got {other:?}"),
        }
    }

    #[test]
    fn discover_round_trips_through_decode() {
        let self_pid = pid("dream@h", 1);

        let wire = encode_discover(&self_pid);
        match decode_peer_message(&wire) {
            Some(PeerMessage::Discover { peer, version }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(version, PeerVersion::V1);
            }
            other => panic!("expected Discover after round-trip, got {other:?}"),
        }
    }

    #[test]
    fn update_round_trips_through_decode_v1() {
        let self_pid = pid("dream@h", 1);
        let add = pid("dream@h", 2);
        let remove = pid("dream@h", 3);
        let deltas = vec![GroupDelta {
            group: group("g"),
            add: vec![add.clone()],
            remove: vec![remove.clone()],
        }];

        let wires = encode_update(&self_pid, PeerVersion::V1, &deltas);
        assert_eq!(wires.len(), 1);
        match decode_peer_message(&wires[0]) {
            Some(PeerMessage::Update { peer, deltas }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(
                    deltas,
                    vec![GroupDelta {
                        group: group("g"),
                        add: vec![add],
                        remove: vec![remove],
                    }]
                );
            }
            other => panic!("expected Update after round-trip, got {other:?}"),
        }
    }

    #[test]
    fn update_round_trips_through_decode_v0() {
        let self_pid = pid("dream@h", 1);
        let add = pid("dream@h", 2);
        let remove = pid("dream@h", 3);
        let deltas = vec![GroupDelta {
            group: group("g"),
            add: vec![add.clone()],
            remove: vec![remove.clone()],
        }];

        let wires = encode_update(&self_pid, PeerVersion::V0, &deltas);
        assert_eq!(wires.len(), 2);
        match decode_peer_message(&wires[0]) {
            Some(PeerMessage::Update { peer, deltas }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(
                    deltas,
                    vec![GroupDelta {
                        group: group("g"),
                        add: vec![],
                        remove: vec![remove],
                    }]
                );
            }
            other => panic!("expected legacy leave update after round-trip, got {other:?}"),
        }
        match decode_peer_message(&wires[1]) {
            Some(PeerMessage::Update { peer, deltas }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(
                    deltas,
                    vec![GroupDelta {
                        group: group("g"),
                        add: vec![add],
                        remove: vec![],
                    }]
                );
            }
            other => panic!("expected legacy join update after round-trip, got {other:?}"),
        }
    }

    #[test]
    fn bare_local_data_still_decodes() {
        // OTP's recorder peels $gen_cast before recording, and a DREAM peer's
        // decode is a no-op peel on an already-bare term. The decoder must
        // therefore accept the bare form too (passthrough), so the committed
        // oracle fixture -- which stores the post-peel bare term -- still
        // decodes.
        let self_pid = pid("otp@h", 1);
        let m = pid("otp@h", 2);
        let bare = Term::Tuple(vec![
            atom_term("local_data"),
            Term::Pid(self_pid.clone()),
            Term::SmallInteger(1),
            Term::Map(vec![(
                group("g"),
                Term::List {
                    elements: vec![Term::Pid(m.clone())],
                    tail: Box::new(Term::Nil),
                },
            )]),
        ]);
        match decode_peer_message(&bare) {
            Some(PeerMessage::LocalData { peer, local, .. }) => {
                assert_eq!(peer, self_pid);
                assert_eq!(local, vec![(group("g"), vec![m])]);
            }
            other => panic!("expected LocalData from bare term, got {other:?}"),
        }
    }
}
