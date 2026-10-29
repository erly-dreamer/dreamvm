//! `ResidentOps` process listing, snapshots, memory and native-resident queries.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Return an owned snapshot of every resident pid.
    #[must_use]
    pub fn resident_pids(&self) -> Vec<Pid> {
        self.backend
            .resident_pids(self.current.as_ref().map(|current| &*current.process))
    }

    /// Return an owned snapshot of every VM-wide live process identity.
    ///
    /// This is the enumeration answer for anything that asks about the node
    /// rather than about one scheduler: `erlang:processes/0`, the
    /// `processes_iterator/0` batch, and VM-wide fan-out such as code purge.
    /// [`Self::resident_pids`] answers a strictly narrower question and gives
    /// a caller that meant "the node" a plausible, silently short list.
    #[must_use]
    pub fn vm_live_pids(&self) -> Vec<Pid> {
        self.backend.live_set_handle().snapshot()
    }

    /// Fallibly snapshot every live process identity in this exact VM.
    ///
    /// # Errors
    ///
    /// Returns scratch admission failure without publishing a partial list.
    #[doc(hidden)]
    pub fn try_vm_live_pids(&self) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        self.backend.live_set_handle().try_snapshot()
    }

    /// Scan a validated opaque process cursor over the canonical publication shards.
    ///
    /// # Errors
    /// Returns scratch admission refusal without publishing a partial page.
    #[doc(hidden)]
    pub fn try_vm_process_iterator_pids(
        &self,
        cursor: u32,
    ) -> Result<Vec<Pid>, std::collections::TryReserveError> {
        self.backend
            .live_set_handle()
            .try_iterator_snapshot(cursor, self.process_limit())
    }

    /// Return the number of VM-wide live processes.
    ///
    /// The count peer of [`Self::vm_live_pids`], and what
    /// `erlang:system_info(process_count)` reports. Counted from the same
    /// publication shards, so it agrees with the snapshot's length up to
    /// concurrent lifecycle changes between the two calls.
    ///
    /// This walks every shard rather than reading a counter, so it is linear
    /// in the live process count where a per-scheduler `len()` was constant.
    /// The VM does maintain an exact node-wide count in the `+P` admission
    /// word, but that word is deliberately not a discovery surface; routing
    /// this through it is a decision for whoever owns that boundary. Callers
    /// that poll should sample, not spin.
    #[must_use]
    pub fn vm_live_count(&self) -> usize {
        self.backend.live_set_handle().len()
    }

    /// Retain a read-only semantic exit probe for an async barrier.
    #[must_use]
    pub fn resident_exit_watch(&self) -> ResidentExitWatch {
        ResidentExitWatch {
            live_set: self.backend.live_set_handle(),
        }
    }

    /// Return the number of current residents.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.backend
            .resident_count(self.current.as_ref().map(|current| &*current.process))
    }

    /// Return one resident's native-only metadata, if it is a native process.
    #[must_use]
    pub fn native_resident(&self, pid: &Pid) -> Option<NativeResidentSnapshot> {
        self.read_process(pid, |process| {
            process.and_then(NativeResidentSnapshot::capture)
        })
    }

    /// Publish a preadmitted scalar snapshot through the caller's ordered ingress.
    ///
    /// # Errors
    ///
    /// Returns a contained publication panic if the destination ingress fails to publish.
    pub fn publish_native_info_reply(
        &mut self,
        reply: crate::PreparedResidentSignalDelivery,
        snapshot: Option<NativeResidentSnapshot>,
    ) -> std::thread::Result<bool> {
        self.backend.publish_native_info_reply(
            self.current.as_mut().map(|current| &mut *current.process),
            reply,
            snapshot,
        )
    }

    /// Return native-only metadata for every native resident.
    #[must_use]
    pub fn native_residents(&self) -> Vec<NativeResidentSnapshot> {
        self.backend
            .resident_pids(self.current.as_ref().map(|current| &*current.process))
            .into_iter()
            .filter_map(|pid| self.native_resident(&pid))
            .collect()
    }

    /// Return this VM's configured process admission limit.
    #[must_use]
    pub fn process_limit(&self) -> u32 {
        self.backend.process_limit()
    }

    /// Return an owned crashdump snapshot of all residents.
    #[must_use]
    pub fn process_snapshots(&self) -> Vec<crate::ProcessSnapshot> {
        let snapshots = self
            .backend
            .process_snapshots(self.current.as_ref().map(|current| &*current.process));

        let mut snapshots = snapshots;

        if let (Some(current), Some(heap)) = (self.current.as_ref(), self.current_heap) {
            let current = current.pid.to_erly().to_string();
            if let Some(snapshot) = snapshots
                .iter_mut()
                .find(|snapshot| snapshot.pid == current)
            {
                snapshot.stack_heap_words = heap.observation().live_words as u64;
            }
        }
        snapshots
    }

    /// Return an owned typed summary of one resident.
    #[must_use]
    pub fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let summary = self
            .backend
            .process_summary(self.current.as_ref().map(|current| &*current.process), pid)?;

        let mut summary = summary;

        if self.addresses_current(pid)
            && let Some(heap) = self.current_heap
        {
            summary.heap_words = heap.observation().live_words;
        }
        Some(summary)
    }

    /// Return aggregate process memory statistics.
    ///
    /// # Panics
    ///
    /// Panics if adding the current resident heap words overflows the aggregate.
    #[must_use]
    pub fn memory_stats(&self) -> dreamvm_bif_traits::MemoryStats {
        let stats = self
            .backend
            .memory_stats(self.current.as_ref().map(|current| &*current.process));

        let mut stats = stats;

        if let Some(heap) = self.current_heap {
            stats.total_heap_words = stats
                .total_heap_words
                .checked_add(heap.observation().live_words)
                .expect("resident heap-word aggregate overflow");
        }
        stats
    }

    /// Return an owned snapshot of VM spawn defaults.
    #[must_use]
    pub fn spawn_defaults(&self) -> crate::SpawnDefaults {
        self.backend.spawn_defaults()
    }

    /// Capture the layer-6 fields combined with live interpreter state.
    #[must_use]
    pub fn execution_snapshot(&self, pid: &Pid) -> Option<ResidentExecutionSnapshot> {
        let mut gc_info = self.process_heap_observation(pid)?.gc_info;
        self.read_process(pid, |process| {
            let process = process?;
            let inbox_mbuf_words = process.inbox.effective_mbuf_words();
            gc_info.mbuf_size = gc_info.mbuf_size.max(inbox_mbuf_words);
            Some(ResidentExecutionSnapshot {
                reductions: process.reductions,
                gc_info,
                sensitive: process.flags.sensitive,
            })
        })
    }
}
