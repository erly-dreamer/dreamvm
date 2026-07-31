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

    /// Next unlink-id (OTP-23 unlink protocol).
    ///
    /// Increasing but not strictly monotonic: the counter wraps, and zero is
    /// skipped. OTP's `erts_proc_sig_new_unlink_id`
    /// (`erl_proc_sig_queue.h:1908-1932`) is a plain post-increment on a
    /// wrapping `Uint64` with exactly this skip
    /// (`id = c_p->uniq++; if (id == 0) id = c_p->uniq++;`), because zero is
    /// reserved on the wire: `dist.c:2293-2294` rejects a `DOP_UNLINK_ID`
    /// carrying id 0 as an invalid message and tears the connection down.
    /// Wrapping is therefore the OTP-faithful behaviour -- neither a panic
    /// nor a silent zero.
    pub fn next_unlink_id(&mut self) -> u64 {
        if self.unlink_id_counter == 0 {
            self.unlink_id_counter = 1;
        }
        let id = self.unlink_id_counter;
        self.unlink_id_counter = id.wrapping_add(1);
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
    /// so it is stable across calls, unlike `allocate_pid()` which
    /// advances the counter on every invocation.
    ///
    /// Mirrors `ProcessRegistry::peek_or_synthetic_pid` in `erly-node-blocking`.
    pub fn peek_or_synthetic_pid(&self) -> Pid {
        Pid::new(self.node.clone(), 0, 0, self.creation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unlink-id counter wraps rather than panicking, and never hands out
    /// the reserved zero. OTP `erts_proc_sig_new_unlink_id`
    /// (`erl_proc_sig_queue.h:1908-1932`) does the same skip; a `DOP_UNLINK_ID`
    /// carrying id 0 is an invalid message that costs the connection
    /// (`dist.c:2293-2294`).
    #[test]
    fn next_unlink_id_wraps_past_zero() {
        let mut registry = ProcessRegistry::new(Atom::known("node@host"), 1);
        registry.unlink_id_counter = u64::MAX;

        assert_eq!(registry.next_unlink_id(), u64::MAX);
        assert_eq!(registry.next_unlink_id(), 1, "zero must be skipped");
        assert_eq!(registry.next_unlink_id(), 2);
    }
}
