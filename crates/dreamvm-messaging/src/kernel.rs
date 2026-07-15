//! Node-topology values produced by
//! [`classify_with_kernel`](crate::classify_with_kernel).
//!
//! The verb-argument + process-stored types ([`Sig`](crate::Sig) /
//! [`KernelMask`](crate::KernelMask)) live in `dreamvm-bif-traits` -- the
//! lowest layer shared by environment verbs and process flags. This crate
//! re-exports them alongside the decode-side [`NodeType`], [`NodeDownReason`],
//! and [`NodeInfo`] values.

use dreamvm_nif::OwnedTerm;
use dreamvm_term::{ReprView, Term};

/// The visibility class a monitored node reports in its topology `Info`
/// (`net_kernel:monitor_nodes/2`'s `node_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    /// A normally-connected node (`visible`).
    Visible,
    /// A hidden node -- `-hidden` / a C-node (`hidden`).
    Hidden,
}

/// Why a monitored node went down, from the `nodedown_reason` field of a
/// [`Delivery::NodeDown`](crate::Delivery::NodeDown) `Info` (present only on
/// nodedown; a nodeup carries none).
///
/// The named arms are the reasons DREAM's distribution emits
/// (`dreamvm-resources`'s `DistInboxNodeDownCause`); [`Foreign`](Self::Foreign)
/// keeps an unrecognised reason atom (or a non-atom reason) intact rather than
/// modelling the whole open world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeDownReason {
    /// `disconnect` -- an explicit `net_kernel:disconnect/1`.
    Disconnect,
    /// `net_tick_timeout` -- the peer missed its net-tick heartbeat.
    NetTickTimeout,
    /// `send_net_tick_failed` -- sending a net tick to the peer failed.
    SendNetTickFailed,
    /// `connection_closed` -- the distribution connection dropped or a frame
    /// was malformed.
    ConnectionClosed,
    /// An unrecognised reason, its original term intact.
    Foreign(OwnedTerm),
}

impl NodeDownReason {
    /// Classify a `nodedown_reason` value term.
    fn from_term(term: &Term) -> NodeDownReason {
        match term.as_atom().map(|a| a.atom().as_str()) {
            Some("disconnect") => NodeDownReason::Disconnect,
            Some("net_tick_timeout") => NodeDownReason::NetTickTimeout,
            Some("send_net_tick_failed") => NodeDownReason::SendNetTickFailed,
            Some("connection_closed") => NodeDownReason::ConnectionClosed,
            _ => NodeDownReason::Foreign(OwnedTerm::from_raw(term)),
        }
    }
}

/// The decoded topology `Info` carried by
/// [`NodeUp`](crate::Delivery::NodeUp) / [`NodeDown`](crate::Delivery::NodeDown).
///
/// Every field is optional: a bare `{nodeup, Node}` (no `Info`) decodes to an
/// all-`None` `NodeInfo`, and the native `monitor_nodes` verb subscribes with
/// the full-info form so [`connection_id`](Self::connection_id) /
/// [`node_type`](Self::node_type) are present on nodeup and
/// [`reason`](Self::reason) additionally on nodedown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeInfo {
    /// The distribution connection id, if reported (`undefined` -> `None`).
    pub connection_id: Option<u64>,
    /// The peer's visibility class, if reported.
    pub node_type: Option<NodeType>,
    /// Why the node went down (nodedown only).
    pub reason: Option<NodeDownReason>,
}

impl NodeInfo {
    /// Decode a topology `Info` term -- either the proplist form
    /// (`[{connection_id, Id}, {node_type, Type}, {nodedown_reason, Reason}]`)
    /// or the OTP-26+ flat-map form. An unknown key is ignored. A term that is
    /// not a map or a proper list of two-tuples is not a topology-info value.
    pub(crate) fn decode(info: &Term) -> Option<NodeInfo> {
        let mut out = NodeInfo::default();
        match info.view() {
            ReprView::Map(_) | ReprView::HamtMap(_) => {
                // Flat-map form: walk the key/value pairs.
                for (k, v) in map_pairs(info)? {
                    out.apply(k, v);
                }
            }
            ReprView::Nil | ReprView::Cons(..) => {
                // Proplist form: walk `[{Key, Value} | Rest]`.
                let mut cur = info;
                loop {
                    let ReprView::Cons(head, tail) = cur.view() else {
                        return matches!(cur.view(), ReprView::Nil).then_some(out);
                    };
                    let ReprView::Tuple(kv) = head.view() else {
                        return None;
                    };
                    if kv.len() == 2 {
                        out.apply(&kv[0], &kv[1]);
                    } else {
                        return None;
                    }
                    cur = tail;
                }
            }
            _ => return None,
        }
        Some(out)
    }

    /// Fold one `{Key, Value}` info pair into the accumulator.
    fn apply(&mut self, key: &Term, value: &Term) {
        match key.as_atom().map(|a| a.atom().as_str()) {
            Some("connection_id") => {
                self.connection_id = value.as_int().and_then(|i| u64::try_from(i).ok())
            }
            Some("node_type") => {
                self.node_type = match value.as_atom().map(|a| a.atom().as_str()) {
                    Some("visible") => Some(NodeType::Visible),
                    Some("hidden") => Some(NodeType::Hidden),
                    _ => None,
                }
            }
            Some("nodedown_reason") => self.reason = Some(NodeDownReason::from_term(value)),
            _ => {}
        }
    }
}

/// Collect a map term's key/value pairs (small sorted map or HAMT), or `None`
/// if the term is not a map.
fn map_pairs(term: &Term) -> Option<Vec<(&Term, &Term)>> {
    match term.view() {
        ReprView::Map(sm) => Some(sm.iter().map(|(k, v)| (k, v)).collect()),
        ReprView::HamtMap(hm) => Some(hm.iter().collect()),
        _ => None,
    }
}
