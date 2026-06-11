//! Encode-time resolution of a local pid/port/ref's node + creation from the
//! registered node identity -- the OTP `erts_this_node` model (v0.5 C4c).
//!
//! # The problem
//!
//! DREAM's `dreamvm-process::PidGenerator` mints locally-created pids at VM boot,
//! before the node has registered with EPMD, so every local pid carries the boot
//! sentinel node atom `nonode@nohost` and creation `0`. erly's ETF encoder writes
//! a pid's stored node + creation **verbatim** (`erly-etf::encode`'s
//! `NEW_PID_EXT` / `NEW_PORT_EXT` / `NEWER_REFERENCE_EXT` paths -- no
//! global-node substitution). So once the node has registered (handshake
//! advertises the EPMD-assigned creation N), a local pid sent on the wire still
//! says `nonode@nohost` / `0`. A real OTP peer keys replies, monitors, and links
//! on the sender pid's node, so a `From` pid that says `nonode@nohost`
//! mis-routes. This is wire-incorrect on the fresh-node path (the G1
//! PubSub/Presence cross-node send), not merely the restart-staleness case.
//!
//! # The OTP model this mirrors
//!
//! A modern OTP *internal* pid stores **neither** node nor creation in the term;
//! both are resolved through the global `erts_this_node` at encode time:
//! `erts/emulator/beam/erl_term.h` `_unchecked_internal_pid_node(x)` is literally
//! `erts_this_node` (and `_unchecked_internal_port_node` /
//! `_unchecked_internal_ref_node` likewise), and `enc_internal_pid`
//! (`external.c`) writes `internal_pid_node_name(pid)` = `erts_this_node->sysname`
//! with `erts_this_node->creation`. So the instant `erlang:setnode(Node,
//! Creation)` runs, *every* local pid -- including those minted while the node
//! was `nonode@nohost` -- encodes with the new node + creation.
//!
//! DREAM mirrors this at the dream->etf encode boundary: a pid/port/ref whose
//! node atom is the boot sentinel `nonode@nohost` is rewritten to carry the
//! registered (node atom, creation) before erly serialises it. A non-distributed
//! node (never registered) has no registered identity, so the substitution is a
//! no-op and the term stays `nonode@nohost` / `0` -- which is exactly what OTP
//! reports for a node with no distribution (`erts_this_node` initialised to
//! `am_Noname` / creation `0`, `erl_node_tables.c`).
//!
//! # Why the substitution lives here and not in `dreamvm-etf`
//!
//! `dreamvm-etf::dream_to_etf` is the shared term<->ETF codec, also used by the
//! `term_to_binary/1,2` BIF (`dreamvm-bif-erlang`). `term_to_binary` must NOT
//! substitute: it serialises a term faithfully, and a local pid passed to
//! `term_to_binary` on a non-distributed node legitimately encodes as
//! `nonode@nohost`. The node substitution is specific to the *distribution* send
//! path, where the registered node identity is known and the peer needs the
//! resolved sender node. So it lives in `dreamvm-distribution` (L8) as a
//! post-`dream_to_etf` rewrite, applied only on the wire-send primitives, with
//! the identity threaded down from the L9 `DreamNode` coordinator that owns it.

use erly_etf::{NativeRecord as EtfNativeRecord, NewFun as EtfNewFun, Term as EtfTerm};
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

/// The registered local-node identity used to resolve local pids/ports/refs at
/// wire-encode time (DREAM's stand-in for OTP's `erts_this_node`).
///
/// Constructed by the L9 `DreamNode` coordinator from its node name +
/// EPMD-assigned creation (`DreamNode::node_creation`) and passed down to the L8
/// send primitives. A node that has not registered (no `listen`) has no
/// identity, so the send primitives receive `None` and encode local terms
/// unchanged -- correct for a non-distributed node.
#[derive(Debug, Clone)]
pub struct LocalNodeIdentity {
    /// The registered node-name atom (e.g. `dream@host`), substituted onto a
    /// local term's `nonode@nohost` node slot.
    node: Atom,
    /// The EPMD-assigned creation, substituted onto a local term's `0` creation.
    creation: u32,
}

impl LocalNodeIdentity {
    /// Build the identity from the registered node-name string + creation.
    ///
    /// Returns `None` only if `node_name` exceeds the atom length cap -- it never
    /// should, since it came from an already-validated `NodeName`. A `None` here
    /// means the caller encodes without substitution rather than failing the
    /// send. (`Atom::parse` is permissive about content -- atoms may contain
    /// spaces and arbitrary UTF-8 -- so a syntactically odd name still builds an
    /// identity; the `NodeName` parse upstream is the real name validator.)
    pub fn new(node_name: &str, creation: u32) -> Option<Self> {
        node_name
            .parse::<Atom>()
            .ok()
            .map(|node| Self { node, creation })
    }

    /// Resolve every locally-minted pid/port/ref in `term` to the registered
    /// node + creation, returning the rewritten term.
    ///
    /// A term whose node atom matches the local node (either the boot
    /// sentinel `nonode@nohost` -- non-distributed VM, or
    /// `Scheduler::with_node`-not-used -- OR the configured live name)
    /// is local and gets its creation stamped from `self.creation`. Any
    /// term already carrying a foreign node atom -- a peer's pid being
    /// relayed -- is left untouched. Walks tuples, lists, and maps so a
    /// local pid nested in the message payload (not just the top-level
    /// `From`) is resolved too, matching OTP, where `erts_this_node`
    /// resolution happens per-term during the recursive `enc_term` walk.
    ///
    /// Live-identity note (this session): `Scheduler::with_node` mints
    /// every pid with the live node atom (not the sentinel). The
    /// resolve check uses `is_local` which compares against the
    /// LocalNodeIdentity's own `self.node`; so a live-identity pid AND
    /// a sentinel-identity pid both rewrite correctly. Without the
    /// `self.node` arm of the check, locally-minted pids on a
    /// distributed daemon would go out the wire with `creation = 0`
    /// instead of the EPMD-assigned live creation -- a real
    /// BEAM-compat regression latent since the live-identity work
    /// landed.
    pub fn resolve(&self, term: EtfTerm) -> EtfTerm {
        match term {
            EtfTerm::Pid(p) if self.needs_creation_stamp(p.node(), p.creation()) => EtfTerm::Pid(
                ErlPid::new(self.node.clone(), p.id(), p.serial(), self.creation),
            ),
            EtfTerm::Port(p) if self.needs_creation_stamp(p.node(), p.creation()) => {
                EtfTerm::Port(ErlPort::new(self.node.clone(), p.id(), self.creation))
            }
            EtfTerm::Reference(r) if self.needs_creation_stamp(r.node(), r.creation()) => {
                // `Ref::new` only errors on an out-of-range id-word count; the
                // input `r` already satisfies it, so reusing its `ids()`
                // preserves the exact word count (load-bearing for OTP
                // alias-pid-refs) and cannot fail. Fall back to the original on
                // the impossible error rather than panicking on the send path.
                match ErlRef::new(self.node.clone(), self.creation, r.ids()) {
                    Ok(new_ref) => EtfTerm::Reference(new_ref),
                    Err(_) => EtfTerm::Reference(r),
                }
            }
            EtfTerm::Tuple(elems) => {
                EtfTerm::Tuple(elems.into_iter().map(|e| self.resolve(e)).collect())
            }
            EtfTerm::List { elements, tail } => EtfTerm::List {
                elements: elements.into_iter().map(|e| self.resolve(e)).collect(),
                tail: Box::new(self.resolve(*tail)),
            },
            EtfTerm::Map(pairs) => EtfTerm::Map(
                pairs
                    .into_iter()
                    .map(|(k, v)| (self.resolve(k), self.resolve(v)))
                    .collect(),
            ),
            // A local closure (NEW_FUN_EXT) carries node-bearing sub-terms: its
            // creator `pid` and its captured environment `free_vars`. A closure
            // capturing `self()` sent cross-node would otherwise leak a
            // `nonode@nohost` pid -- a silent BEAM divergence, since a peer keys
            // monitors/links/replies on the sender node. `dream_to_etf` now
            // emits these (`Repr::Fun` -> NEW_FUN_EXT), so the walk descends
            // both. OTP resolves `erts_this_node` per-term during `enc_term`,
            // including a fun's environment, so this mirrors that.
            EtfTerm::NewFun(f) => EtfTerm::NewFun(EtfNewFun {
                pid: self.resolve_pid(f.pid),
                free_vars: f.free_vars.into_iter().map(|v| self.resolve(v)).collect(),
                ..f
            }),
            // A native record's field values can likewise carry local pids; the
            // field-name atoms cannot, so only the values are walked.
            EtfTerm::NativeRecord(r) => EtfTerm::NativeRecord(EtfNativeRecord {
                fields: r
                    .fields
                    .into_iter()
                    .map(|(name, value)| (name, self.resolve(value)))
                    .collect(),
                ..r
            }),
            // Scalars and remaining non-container shapes carry no nested node
            // container.
            //
            // `EtfTerm::Export` falls through here but is benign: its fields are
            // `module: Atom`, `function: Atom`, `arity: u8` -- no node-bearing
            // sub-terms, so there is nothing to walk.
            other => other,
        }
    }

    /// Resolve a bare local sender pid (the `From` of a SEND_SENDER / REG_SEND).
    ///
    /// The control-tuple `From` pid is built directly from the local pid rather
    /// than going through [`resolve`](Self::resolve), so this is the focused
    /// substitution for it: a local sender is rewritten to the registered node +
    /// creation, a non-local one (should not occur for a `From`) is returned
    /// unchanged.
    pub fn resolve_pid(&self, pid: ErlPid) -> ErlPid {
        if self.needs_creation_stamp(pid.node(), pid.creation()) {
            ErlPid::new(self.node.clone(), pid.id(), pid.serial(), self.creation)
        } else {
            pid
        }
    }

    /// True iff `node` / `creation` shape says "this term was minted locally
    /// by `PidGenerator` and has not yet had its creation stamped." Two
    /// flavours qualify:
    ///
    /// - **Legacy sentinel** -- node atom is `nonode@nohost` (pre-
    ///   `Scheduler::with_node` daemon, non-distributed VM, or any caller
    ///   of `Scheduler::new` without a node name). Creation is `0` by
    ///   construction.
    /// - **Live identity** -- node atom matches `self.node` AND creation is
    ///   `0`. After `Scheduler::with_node` plumbing landed, `PidGenerator`
    ///   stamps the live node atom but still emits `creation = 0`; the
    ///   encoder substitutes the EPMD-assigned creation here.
    ///
    /// A pid whose node matches `self.node` AND whose creation is already
    /// non-zero is NOT rewritten -- it was already stamped (e.g. constructed
    /// by hand in a test, or rewritten by an earlier encode pass). Without
    /// the creation guard, hand-constructed test pids would silently lose
    /// their author's intended creation to the live one.
    fn needs_creation_stamp(&self, node: &Atom, creation: u32) -> bool {
        if is_local_node(node) {
            return true;
        }
        creation == 0 && node == &self.node
    }
}

/// The boot sentinel node atom that DREAM's `PidGenerator` stamps on a
/// non-distributed VM (or any caller of `Scheduler::new` without a node name).
///
/// Combined with the `node == self.node` arm in
/// [`LocalNodeIdentity::is_local`], both shapes of local pid round-trip
/// correctly through the encode-time rewrite: legacy sentinel pids (single-
/// node / dist-less) AND `Scheduler::with_node`-stamped live-identity pids.
/// OTP's `erl_node_tables.c` initialises `erts_this_node` to `am_Noname`
/// (`nonode@nohost`) / creation `0` for a node with no distribution -- the
/// same sentinel.
///
/// LATENT FOOTGUN (per-node pid generation): this matches *only* the
/// `nonode@nohost` sentinel. `dreamvm-process::ProcessTable::with_pid_gen` ("for
/// a named node") could mint pids stamped with the registered node NAME but
/// creation `0` -- those would slip past this check and go out with creation `0`
/// (wrong). `DreamNode` does not use that path today (its `PidGenerator` always
/// mints `nonode@nohost`, and C4c resolves at encode time), so the discriminator
/// is sound as built. Whoever wires per-node pid generation later must either
/// also stamp the live creation at mint time or widen this check to "node ==
/// local name AND creation == 0".
const LOCAL_NODE_SENTINEL: &str = "nonode@nohost";

/// Whether `node` is the boot sentinel (and thus the term is locally minted).
fn is_local_node(node: &Atom) -> bool {
    node.as_str() == LOCAL_NODE_SENTINEL
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_pid(id: u32) -> ErlPid {
        ErlPid::new(
            "nonode@nohost".parse().unwrap(),
            id,
            0,
            0, // PidGenerator mints creation 0
        )
    }

    fn identity() -> LocalNodeIdentity {
        LocalNodeIdentity::new("dream@host", 42).unwrap()
    }

    #[test]
    fn resolves_local_pid_node_and_creation() {
        let resolved = identity().resolve_pid(local_pid(7));
        assert_eq!(resolved.node().as_str(), "dream@host");
        assert_eq!(resolved.creation(), 42);
        // id/serial are preserved.
        assert_eq!(resolved.id(), 7);
        assert_eq!(resolved.serial(), 0);
    }

    #[test]
    fn leaves_remote_pid_untouched() {
        // A peer pid (real node, non-zero creation) must NOT be rewritten -- it
        // is being relayed, not minted here.
        let peer = ErlPid::new("peer@host".parse().unwrap(), 3, 1, 9);
        let resolved = identity().resolve_pid(peer.clone());
        assert_eq!(resolved, peer);
    }

    #[test]
    fn resolves_live_identity_pid_with_zero_creation() {
        // `Scheduler::with_node` mints pids with the live node atom AND
        // creation 0; the resolve must rewrite creation to the EPMD-assigned
        // value. Without the `self.node` arm in `needs_creation_stamp`, this
        // slips through to the wire with creation 0 -- a peer keys replies
        // on (node, creation), so a wrong creation makes the pid effectively
        // unaddressable.
        let live_pid = ErlPid::new("dream@host".parse().unwrap(), 11, 2, 0);
        let resolved = identity().resolve_pid(live_pid);
        assert_eq!(resolved.node().as_str(), "dream@host");
        assert_eq!(resolved.creation(), 42);
        assert_eq!(resolved.id(), 11);
        assert_eq!(resolved.serial(), 2);
    }

    #[test]
    fn leaves_live_identity_pid_with_nonzero_creation_alone() {
        // A pid with the live node atom but a non-zero creation was either
        // hand-constructed (a test fixture) or already rewritten by an
        // earlier encode pass. The creation guard prevents the rewrite from
        // clobbering the author's value -- pg cross-node convergence tests
        // (and any future BEAM-compat test that builds pids by hand) depend
        // on this.
        let already_stamped = ErlPid::new("dream@host".parse().unwrap(), 11, 2, 7);
        let resolved = identity().resolve_pid(already_stamped.clone());
        assert_eq!(resolved, already_stamped);
    }

    #[test]
    fn resolves_local_pid_nested_in_tuple_and_list() {
        let id = identity();
        let term = EtfTerm::Tuple(vec![
            EtfTerm::Atom("msg".parse().unwrap()),
            EtfTerm::List {
                elements: vec![EtfTerm::Pid(local_pid(11))],
                tail: Box::new(EtfTerm::Nil),
            },
        ]);
        let EtfTerm::Tuple(elems) = id.resolve(term) else {
            panic!("expected tuple");
        };
        let EtfTerm::List { elements, .. } = &elems[1] else {
            panic!("expected list");
        };
        let EtfTerm::Pid(p) = &elements[0] else {
            panic!("expected pid");
        };
        assert_eq!(p.node().as_str(), "dream@host");
        assert_eq!(p.creation(), 42);
    }

    #[test]
    fn resolves_local_port_and_ref() {
        let id = identity();
        let port = EtfTerm::Port(ErlPort::new("nonode@nohost".parse().unwrap(), 5, 0));
        let EtfTerm::Port(p) = id.resolve(port) else {
            panic!("expected port");
        };
        assert_eq!(p.node().as_str(), "dream@host");
        assert_eq!(p.creation(), 42);

        let r = ErlRef::new("nonode@nohost".parse().unwrap(), 0, &[1, 2, 3]).unwrap();
        let EtfTerm::Reference(rr) = id.resolve(EtfTerm::Reference(r)) else {
            panic!("expected ref");
        };
        assert_eq!(rr.node().as_str(), "dream@host");
        assert_eq!(rr.creation(), 42);
        // id words preserved exactly (count is load-bearing for alias-pid-refs).
        assert_eq!(rr.ids(), &[1, 2, 3]);
    }

    #[test]
    fn resolves_local_pid_captured_in_a_closure() {
        use erly_etf::NewFun;

        // A local closure capturing `self()`: the captured pid lands in
        // `free_vars`, and the creator pid (`NewFun.pid`) is also local. Both
        // are `nonode@nohost` at mint time. Sent cross-node, OTP encodes them
        // with `erts_this_node`, so the peer keys monitors/links/replies on the
        // live node. A `nonode@nohost` pid leaking through the fall-through is a
        // silent BEAM divergence -- the peer cannot address the sender.
        let id = identity();
        let new_fun = EtfTerm::NewFun(NewFun {
            size: 0,
            arity: 1,
            uniq: [0u8; 16],
            index: 0,
            module: "mod".parse().unwrap(),
            old_index: 0,
            old_uniq: 0,
            pid: local_pid(3), // creator pid, locally minted
            free_vars: vec![EtfTerm::Pid(local_pid(7))], // captured self()
        });

        let EtfTerm::NewFun(f) = id.resolve(new_fun) else {
            panic!("expected new_fun");
        };

        // Creator pid rewritten to the live node + creation.
        assert_eq!(f.pid.node().as_str(), "dream@host");
        assert_eq!(f.pid.creation(), 42);
        assert_eq!(f.pid.id(), 3);

        // Captured free var rewritten too.
        let EtfTerm::Pid(captured) = &f.free_vars[0] else {
            panic!("expected captured pid");
        };
        assert_eq!(captured.node().as_str(), "dream@host");
        assert_eq!(captured.creation(), 42);
        assert_eq!(captured.id(), 7);
    }

    #[test]
    fn resolves_local_pid_in_a_native_record_field() {
        use erly_etf::NativeRecord;

        // A native record field carrying a locally-minted pid must be rewritten
        // for the same reason: the field value crosses the wire and the peer
        // keys on the sender node.
        let id = identity();
        let record = EtfTerm::NativeRecord(NativeRecord {
            module: "mod".parse().unwrap(),
            name: "rec".parse().unwrap(),
            is_exported: false,
            fields: vec![
                ("owner".parse().unwrap(), EtfTerm::Pid(local_pid(9))),
                ("tag".parse().unwrap(), EtfTerm::Atom("ok".parse().unwrap())),
            ],
        });

        let EtfTerm::NativeRecord(r) = id.resolve(record) else {
            panic!("expected native_record");
        };
        let EtfTerm::Pid(owner) = &r.fields[0].1 else {
            panic!("expected owner pid");
        };
        assert_eq!(owner.node().as_str(), "dream@host");
        assert_eq!(owner.creation(), 42);
        assert_eq!(owner.id(), 9);
        // The non-pid field is untouched.
        assert_eq!(r.fields[1].0.as_str(), "tag");
    }

    #[test]
    fn new_builds_for_a_valid_node_name() {
        // `Atom::parse` is content-permissive (the upstream NodeName parse is the
        // real validator), so a well-formed node name always builds an identity.
        assert!(LocalNodeIdentity::new("dream@host", 1).is_some());
    }

    #[test]
    fn new_returns_none_when_name_exceeds_atom_cap() {
        // The only failure mode: a name longer than the atom length cap. It
        // cannot arise from a validated NodeName, but the None path must be
        // exercised so the no-substitution fallback is covered.
        let too_long = "a".repeat(1024);
        assert!(LocalNodeIdentity::new(&too_long, 1).is_none());
    }
}
