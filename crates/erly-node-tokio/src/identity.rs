//! Process registry: pid and reference allocation.
#![allow(missing_docs)]

use erly_symbols::{Atom, Pid, Ref};

pub struct ProcessRegistry {
    node: Atom,
    creation: u32,
    next_id: u32,
    next_serial: u32,
    ref_counter: [u32; 3],
    unlink_id_counter: u64,
}

impl ProcessRegistry {
    pub fn new(node: Atom, creation: u32) -> Self {
        Self {
            node,
            creation,
            next_id: 0,
            next_serial: 0,
            ref_counter: [0, 0, 0],
            unlink_id_counter: 1,
        }
    }

    pub fn allocate_pid(&mut self) -> Pid {
        let id = self.next_id;
        let serial = self.next_serial;

        if self.next_id == u32::MAX {
            self.next_id = 0;
            self.next_serial = self.next_serial.wrapping_add(1);
        } else {
            self.next_id += 1;
        }

        Pid::new(self.node.clone(), id, serial, self.creation)
    }

    pub fn has_allocated_pid(&self, pid: &Pid) -> bool {
        if pid.node() != &self.node || pid.creation() != self.creation {
            return false;
        }

        pid.serial() < self.next_serial
            || (pid.serial() == self.next_serial && pid.id() < self.next_id)
    }

    pub fn allocate_ref(&mut self) -> Ref {
        let (w0, carry) = self.ref_counter[0].overflowing_add(1);
        self.ref_counter[0] = w0;
        if carry {
            let (w1, carry) = self.ref_counter[1].overflowing_add(1);
            self.ref_counter[1] = w1;
            if carry {
                self.ref_counter[2] = self.ref_counter[2].wrapping_add(1);
            }
        }
        Ref::new(self.node.clone(), self.creation, &self.ref_counter)
            .expect("ref construction from valid counter array never fails")
    }

    /// Next unlink-id. Monotonically increasing; fails fast on exhaustion.
    pub fn next_unlink_id(&mut self) -> u64 {
        let id = self.unlink_id_counter;
        self.unlink_id_counter = id.checked_add(1).expect("unlink id counter exhausted");
        id
    }

    /// The node atom this registry allocates pids for.
    pub fn node_atom(&self) -> &Atom {
        &self.node
    }

    /// A stable pid representing this node itself, using id=0 serial=0.
    ///
    /// Used as the `from` field for node-originated dist messages (RegSend,
    /// AliasSend, Exit2) where a sender pid is required by the wire format.
    /// The pid is consistently id=0, serial=0 for the node atom + creation,
    /// so it is stable across calls -- unlike `allocate_pid()` which
    /// advances the counter on every invocation.
    ///
    /// Mirrors `ProcessRegistry::peek_or_synthetic_pid` in `erly-node-blocking`.
    pub fn peek_or_synthetic_pid(&self, name: &erly_symbols::NodeName) -> Pid {
        let node =
            Atom::from_utf8(name.as_str().as_bytes()).expect("NodeName already validated UTF-8");
        Pid::new(node, 0, 0, self.creation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "unlink id counter exhausted")]
    fn next_unlink_id_fails_before_wrap() {
        let mut registry = ProcessRegistry::new(Atom::known("node@host"), 1);
        registry.unlink_id_counter = u64::MAX;

        let _ = registry.next_unlink_id();
    }
}
