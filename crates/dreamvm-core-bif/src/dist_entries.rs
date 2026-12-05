//! Pending distribution entries behind `erts_internal:new_connection/1` and
//! `erts_internal:abort_pending_connection/2`.
//!
//! OTP's `net_kernel` asks the emulator for a *dist handle* before it sets a
//! connection up (`erts/emulator/beam/dist.c`, `erts_internal_new_connection_1`).
//! A handle is `{ConnId, Ref}`: `Ref` is a magic reference to the node's dist
//! entry, and `ConnId` names one connection attempt on it. A node's entry
//! starts idle; `new_connection/1` moves it to *pending* under a fresh
//! connection id, and `abort_pending_connection/2` returns it to idle.
//!
//! DREAM terminates distribution in Rust, so an attempt never advances beyond
//! pending: no Erlang process can become the dist controller
//! (`erts_internal:create_dist_channel/3` needs OTP's own `net_kernel`, which
//! DREAM does not run). The state here is exactly the pending half of the
//! entry, kept in the VM's node table, so it ends with the VM.
//!
//! A handle's reference is a local reference whose id carries
//! [`DIST_ENTRY_REF_FLAG`] and the node's atom id, so the same node always
//! yields the same reference, as it does in OTP.

use std::sync::Arc;

use dreamvm_core_word::{AtomTable, NodeIdentityTable};

/// Marks a local-reference id as naming a distribution entry. The low 32 bits
/// hold the node's atom id. Ordinary reference ids stay far below this bit.
pub const DIST_ENTRY_REF_FLAG: u64 = 1 << 61;

/// Largest connection id; OTP keeps them in 28 bits (`ERTS_DIST_CON_ID_MASK`).
const CONN_ID_MASK: u32 = 0x0FFF_FFFF;

/// The distribution entry named by a handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DhandleEntry {
    /// The peer node's atom id.
    pub node_atom: u32,
    /// The handle's connection id is the entry's current one.
    pub current: bool,
}

/// OTP's `is_node_name`: `name@host`, each side non-empty, the name made of
/// `[A-Za-z0-9_-]` and the host free of `@` (`dist.c`).
#[must_use]
pub fn is_node_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let name_len = bytes
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'-' || **c == b'_')
        .count();
    bytes.get(name_len) == Some(&b'@')
        && name_len >= 1
        && name_len + 1 < bytes.len()
        && !bytes[name_len + 1..].contains(&b'@')
}

/// The reference id of `node_atom`'s dist entry.
#[must_use]
pub const fn entry_ref_id(node_atom: u32) -> u64 {
    DIST_ENTRY_REF_FLAG | node_atom as u64
}

/// The node atom a dist-entry reference id names.
fn node_of_ref(ref_id: u64) -> Option<u32> {
    (ref_id & !0xFFFF_FFFF == DIST_ENTRY_REF_FLAG).then_some((ref_id & 0xFFFF_FFFF) as u32)
}

/// Starts (or joins) a connection attempt to `node_atom`, returning the handle's
/// connection id and reference id. An entry that is already pending keeps its
/// connection id.
///
/// If `atoms` does not yet have a [`NodeIdentityTable`] attached, a fresh table
/// is lazily attached so the pending entry is retained for subsequent
/// [`resolve_dhandle`] and [`abort_pending`] calls.
pub fn new_connection(atoms: &AtomTable, node_atom: u32) -> (u32, u64) {
    let nodes = match atoms.node_table() {
        Some(nodes) => nodes,
        None => {
            atoms.attach_node_table(Arc::new(NodeIdentityTable::new()));
            atoms
                .node_table()
                .expect("node table attached immediately above")
        }
    };
    nodes.with_dist_entries(|vm| {
        let entry = vm.entry(node_atom).or_default();
        if !entry.pending {
            entry.conn_id = (entry.conn_id + 1) & CONN_ID_MASK;
            entry.pending = true;
        }
        (entry.conn_id, entry_ref_id(node_atom))
    })
}

/// Resolves a handle, or `None` when `ref_id` names no entry this VM created.
#[must_use]
pub fn resolve_dhandle(atoms: &AtomTable, conn_id: u32, ref_id: u64) -> Option<DhandleEntry> {
    let node_atom = node_of_ref(ref_id)?;
    let nodes = atoms.node_table()?;
    nodes.with_dist_entries(|vm| {
        vm.get(&node_atom).map(|entry| DhandleEntry {
            node_atom,
            current: entry.conn_id == conn_id,
        })
    })
}

/// `abort_pending_connection(Node, Handle)`: `false` when the handle does not
/// belong to `node_atom`'s entry (`badarg`), otherwise ends the attempt the
/// handle names if it is still the pending one and returns `true`.
///
/// The entry is resolved and, when current, aborted under one acquisition of
/// the node table's distribution lock; a stale handle is accepted but clears
/// nothing.
pub fn abort_pending(atoms: &AtomTable, node_atom: u32, conn_id: u32, ref_id: u64) -> bool {
    if node_of_ref(ref_id) != Some(node_atom) {
        return false;
    }
    let Some(nodes) = atoms.node_table() else {
        return false;
    };
    nodes.with_dist_entries(|vm| {
        vm.get_mut(&node_atom).is_some_and(|entry| {
            if entry.conn_id == conn_id {
                entry.pending = false;
            }
            true
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use dreamvm_core_word::NodeIdentityTable;

    /// A VM's atom table with its node table attached.
    fn vm_atoms() -> AtomTable {
        let atoms = AtomTable::with_bootstrap();
        atoms.attach_node_table(Arc::new(NodeIdentityTable::new()));
        atoms
    }

    #[test]
    fn node_names_follow_otp() {
        for ok in ["a@b", "node-1_x@host.example", "a@b c", "A@1"] {
            assert!(is_node_name(ok), "{ok}");
        }
        for bad in ["", "a", "a@", "@b", "@", "a@b@c", "a b@c", "ä@b", "a.b@c"] {
            assert!(!is_node_name(bad), "{bad}");
        }
    }

    #[test]
    fn an_attempt_stays_pending_until_aborted_then_gets_a_new_id() {
        let atoms = vm_atoms();
        let node = atoms.intern("a@nowhere");
        let (first, reference) = new_connection(&atoms, node);
        assert_eq!(new_connection(&atoms, node), (first, reference));
        assert_eq!(reference, entry_ref_id(node));

        assert!(abort_pending(&atoms, node, first, reference));
        // Aborting again is accepted and changes nothing.
        assert!(abort_pending(&atoms, node, first, reference));
        let (second, again) = new_connection(&atoms, node);
        assert_eq!(again, reference, "one reference per entry");
        assert_eq!(second, first + 1);

        // The first attempt's handle is stale but still resolves to the entry,
        // and aborting through it leaves the new attempt pending.
        let stale = resolve_dhandle(&atoms, first, reference).unwrap();
        assert_eq!(stale.node_atom, node);
        assert!(!stale.current);
        assert!(abort_pending(&atoms, node, first, reference));
        assert_eq!(new_connection(&atoms, node), (second, reference));
    }

    #[test]
    fn handles_for_other_nodes_or_unknown_references_do_not_resolve() {
        let atoms = vm_atoms();
        let a = atoms.intern("a@nowhere");
        let b = atoms.intern("b@nowhere");
        let (conn, reference) = new_connection(&atoms, a);
        assert!(!abort_pending(&atoms, b, conn, reference));
        assert!(resolve_dhandle(&atoms, conn, entry_ref_id(b)).is_none());
        assert!(resolve_dhandle(&atoms, conn, 7).is_none());
    }

    #[test]
    fn each_vm_has_its_own_entries() {
        let (one, two) = (vm_atoms(), vm_atoms());
        let node = one.intern("a@nowhere");
        let node_in_two = two.intern("a@nowhere");
        let (conn, reference) = new_connection(&one, node);
        assert!(resolve_dhandle(&two, conn, reference).is_none());
        let (conn_two, reference_two) = new_connection(&two, node_in_two);
        assert_eq!(conn_two, 1);
        assert_eq!(
            resolve_dhandle(&one, conn, reference),
            Some(DhandleEntry {
                node_atom: node,
                current: true,
            })
        );
        assert_eq!(
            resolve_dhandle(&two, conn_two, reference_two),
            Some(DhandleEntry {
                node_atom: node_in_two,
                current: true,
            })
        );
        assert!(abort_pending(&one, node, conn, reference));
        // `current` only compares connection ids, so resolution cannot see a
        // cleared attempt; a fresh `new_connection` keeps the handle exactly
        // while the entry it lands on is still pending.
        assert_eq!(
            new_connection(&two, node_in_two),
            (conn_two, reference_two),
            "abort in one VM must leave the other VM's attempt pending"
        );
    }

    #[test]
    fn a_vm_s_entries_end_with_it() {
        let first = vm_atoms();
        let node = first.intern("a@nowhere");
        let _ = new_connection(&first, node);
        drop(first);
        // A later VM starts from idle entries, wherever its tables are placed.
        let later = vm_atoms();
        let node = later.intern("a@nowhere");
        assert_eq!(new_connection(&later, node).0, 1);
    }

    #[test]
    fn unattached_atom_table_resolves_nothing_and_cannot_abort() {
        let atoms = AtomTable::with_bootstrap();
        let node = atoms.intern("a@nowhere");
        assert!(resolve_dhandle(&atoms, 1, entry_ref_id(node)).is_none());
        assert!(!abort_pending(&atoms, node, 1, entry_ref_id(node)));
    }

    #[test]
    fn new_connection_lazily_attaches_node_table_and_retains_entry() {
        let atoms = AtomTable::with_bootstrap();
        let node = atoms.intern("a@nowhere");
        let (conn_id, ref_id) = new_connection(&atoms, node);
        assert_eq!(new_connection(&atoms, node), (conn_id, ref_id));
        let resolved = resolve_dhandle(&atoms, conn_id, ref_id).expect("entry retained");
        assert_eq!(
            resolved,
            DhandleEntry {
                node_atom: node,
                current: true,
            }
        );
        assert!(abort_pending(&atoms, node, conn_id, ref_id));
        let (next_conn, next_ref) = new_connection(&atoms, node);
        assert_eq!(next_ref, ref_id);
        assert_eq!(next_conn, conn_id + 1);
    }
}
