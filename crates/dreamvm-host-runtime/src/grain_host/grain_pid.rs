//! PIDs of Rust grain activations.

use std::sync::{Arc, Mutex, Weak};

use dreamvm_core_actor::grain::GrainError;
use dreamvm_core_actor::{
    AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, PendingSpawn, PidSlotDirectory,
    SignalEnvelope, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_word::RawWord;
use dreamvm_core_word::erly_bridge::intern_atom_checked;
use erly_symbols::Atom;

use super::lock;
use crate::core_host::homes::CoreNodeInner;

/// Who a grain's process tells that it exited.
#[derive(Default)]
enum SeatOwner {
    /// The activation is still being built.
    #[default]
    Starting,
    /// Stops the activation.
    Running(Box<dyn FnOnce() + Send>),
    /// The process exited, or its activation gave the PID back.
    Gone,
}

/// The process behind a Rust grain's PID. The grain runs elsewhere, so this one discards its
/// mail and waits. It exists to answer the signals every live PID must: without it
/// `process_info/2` and a code purge would wait on the PID forever.
///
/// It is dropped when the process exits, before any link or monitor hears of it. An exit that
/// its grain did not ask for, as from `exit(Pid, kill)`, stops the grain.
struct GrainSeat {
    owner: Arc<Mutex<SeatOwner>>,
}

impl Drop for GrainSeat {
    fn drop(&mut self) {
        let owner = core::mem::replace(&mut *lock(&self.owner), SeatOwner::Gone);
        if let SeatOwner::Running(stop) = owner {
            stop();
        }
    }
}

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
    owner: Arc<Mutex<SeatOwner>>,
}

impl OwnedGrainPid {
    /// Reserve a PID and start the process behind it, whose initial call is
    /// `dreamvm_grain:GrainType/1`. Returns `None` at the VM's process limit.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] when the atom table is full.
    pub(crate) fn reserve(
        core: &CoreNodeInner,
        grain_type: &Atom,
    ) -> Result<Option<Self>, GrainError> {
        let dir = &core.dir;
        let atom = |name| {
            intern_atom_checked(&core.atoms, name)
                .map_err(|e| GrainError::HandoffFailed(e.to_string()))
        };
        let module = atom("dreamvm_grain")?;
        let function = atom(grain_type.as_str())?;
        let shutdown = atom("shutdown")?;
        let Some((sched_id, pid, slot_idx)) = core.reserve_pid() else {
            return Ok(None);
        };
        if let Some(slot) = dir.slot_for_pid(pid)
            && let (Some(module), Some(function)) = (module.as_atom(), function.as_atom())
        {
            slot.set_initial_call(module, function, 1);
        }
        let owner = Arc::default();
        dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid,
            slot_idx,
            target: SpawnTarget::RustHome(Box::new(GrainSeat {
                owner: Arc::clone(&owner),
            })),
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
            spawn_reply: None,
        });
        Ok(Some(Self {
            dir: Arc::downgrade(dir),
            pid,
            shutdown,
            owner,
        }))
    }

    /// The PID numbered `seq`, on a host with no process table. Returns `None` once `seq`
    /// outgrows the 46 bits a PID has for it.
    pub(crate) fn numbered(seq: u64) -> Option<Self> {
        (seq >> 46 == 0).then(|| Self {
            dir: Weak::new(),
            pid: RawWord::local_pid(0, (seq >> 32) as u16, seq as u32),
            shutdown: RawWord::NIL,
            owner: Arc::default(),
        })
    }

    pub(crate) const fn pid(&self) -> RawWord {
        self.pid
    }

    /// Run `stop` if the PID's process exits before this is dropped. It runs on the exiting
    /// process's scheduler thread, so it must not block.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] when the process has already exited.
    pub(crate) fn on_exit(&self, stop: impl FnOnce() + Send + 'static) -> Result<(), GrainError> {
        let mut owner = lock(&self.owner);
        if matches!(*owner, SeatOwner::Gone) {
            return Err(process_exited());
        }
        *owner = SeatOwner::Running(Box::new(stop));
        Ok(())
    }
}

/// What the running turns of a grain whose process exited fail with.
pub(crate) fn process_exited() -> GrainError {
    GrainError::HandoffFailed("the grain's process exited".into())
}

impl Drop for OwnedGrainPid {
    fn drop(&mut self) {
        let owner = core::mem::replace(&mut *lock(&self.owner), SeatOwner::Gone);
        drop(owner);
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
