//! Process registry: pid and reference allocation.
#![allow(missing_docs)]

use rizer_symbols::{Atom, Pid, Ref};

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

    /// Next unlink-id. Monotonically increasing; wraps at u64::MAX.
    pub fn next_unlink_id(&mut self) -> u64 {
        let id = self.unlink_id_counter;
        self.unlink_id_counter = self.unlink_id_counter.wrapping_add(1);
        id
    }

    /// The node atom this registry allocates pids for.
    pub fn node_atom(&self) -> &Atom {
        &self.node
    }
}
