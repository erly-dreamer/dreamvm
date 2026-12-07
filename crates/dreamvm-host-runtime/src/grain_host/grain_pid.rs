//! PIDs of Rust grain activations.

use std::sync::{Arc, Weak};

use dreamvm_core_actor::grain::GrainError;
use dreamvm_core_actor::{
    AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, PendingSpawn, PidSlotDirectory,
    SignalEnvelope, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_word::erly_bridge::intern_atom_checked;
use dreamvm_core_word::{AtomTable, RawWord};
use erly_symbols::Atom;

/// The process behind a Rust grain's PID. The grain runs elsewhere, so this one discards its
/// mail and waits. It exists to answer the signals every live PID must: without it
/// `process_info/2` and a code purge would wait on the PID forever.
struct GrainSeat;

impl AsyncActorBody for GrainSeat {
    fn poll_turn(&mut self, ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        while ctx.recv_pop().is_some() {}
        AsyncPoll::WaitRecv
    }
}

/// A Rust grain activation's PID in its VM's process table, released when dropped.
pub(crate) struct OwnedGrainPid {
    dir: Weak<PidSlotDirectory>,
    pid: RawWord,
    /// The `shutdown` atom, the reason the PID's process exits with.
    shutdown: RawWord,
}

impl OwnedGrainPid {
    /// Reserve a PID and start the process behind it, whose initial call is
    /// `dreamvm_grain:GrainType/1`. Returns `None` at the VM's process limit.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] when the atom table is full.
    pub(crate) fn reserve(
        dir: &Arc<PidSlotDirectory>,
        atoms: &AtomTable,
        grain_type: &Atom,
    ) -> Result<Option<Self>, GrainError> {
        let atom = |name| {
            intern_atom_checked(atoms, name).map_err(|e| GrainError::HandoffFailed(e.to_string()))
        };
        let module = atom("dreamvm_grain")?;
        let function = atom(grain_type.as_str())?;
        let shutdown = atom("shutdown")?;
        let Some((sched_id, pid, slot_idx)) = dir.try_reserve_pid_round_robin() else {
            return Ok(None);
        };
        if let Some(slot) = dir.slot_for_pid(pid)
            && let (Some(module), Some(function)) = (module.as_atom(), function.as_atom())
        {
            slot.set_initial_call(module, function, 1);
        }
        dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustHome(Box::new(GrainSeat)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 16,
            old_cap: 0,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
        });
        Ok(Some(Self {
            dir: Arc::downgrade(dir),
            pid,
            shutdown,
        }))
    }

    /// The PID numbered `seq`, on a host with no process table. Returns `None` once `seq`
    /// outgrows the 46 bits a PID has for it.
    pub(crate) fn numbered(seq: u64) -> Option<Self> {
        (seq >> 46 == 0).then(|| Self {
            dir: Weak::new(),
            pid: RawWord::local_pid(0, (seq >> 32) as u16, seq as u32),
            shutdown: RawWord::NIL,
        })
    }

    pub(crate) const fn pid(&self) -> RawWord {
        self.pid
    }
}

impl Drop for OwnedGrainPid {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.upgrade() {
            // Its scheduler releases the PID when the process exits.
            let _ = dir.send_signal(
                self.pid,
                SignalEnvelope::Exit {
                    from: self.pid,
                    reason: DetachedTerm::immediate(self.shutdown),
                    linked: false,
                    direct_kill: false,
                    seq_token: None,
                },
            );
        }
    }
}
