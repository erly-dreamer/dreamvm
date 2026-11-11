//! `ResidentOps` process flags and VM-wide defaults.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Read static classification only from the currently borrowed resident.
    #[doc(hidden)]
    #[must_use]
    pub fn current_system_process(&self) -> Option<bool> {
        self.read_current_process(|process| process.map(|process| process.flags.system_process))
    }

    /// Read the admitted caller count, including holds awaiting a target reply.
    pub(crate) fn current_suspend_origin_count(&self, target: &Pid) -> Option<u32> {
        self.read_current_process(|process| {
            process.map(|process| process.selected_suspend_origin_count(target))
        })
    }

    /// Return a process's owned group-leader identity.
    #[must_use]
    pub fn group_leader(&self, pid: &Pid) -> Option<Pid> {
        self.read_process(pid, |process| {
            process.and_then(|process| process.group_leader.clone())
        })
    }

    /// Resolve the bound actor's group leader, defaulting to its own PID.
    pub(crate) fn current_group_leader(&self) -> Option<Pid> {
        let current = self.current_pid()?;
        self.read_current_process(|process| {
            process.map(|process| {
                process
                    .group_leader
                    .clone()
                    .unwrap_or_else(|| current.clone())
            })
        })
    }

    /// Replace a process's group-leader identity.
    pub fn set_group_leader(&mut self, pid: &Pid, leader: Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.group_leader = Some(leader);
            true
        })
    }

    /// Return one resident's effective error-handler module.
    #[must_use]
    pub fn error_handler(&self, pid: &Pid) -> Option<AtomIndex> {
        self.read_process(pid, |process| process?.flags.error_handler.clone())
    }

    /// Read the bound interpreter actor's error handler.
    #[doc(hidden)]
    #[must_use]
    pub fn actor_error_handler(&self, pid: &Pid) -> Option<AtomIndex> {
        self.read_actor_process(pid, |process| process?.flags.error_handler.clone())
    }

    /// Set the initial-call observation for a pending child.
    pub fn set_initial_call(
        &mut self,
        pid: &Pid,
        module: AtomIndex,
        function: AtomIndex,
        arity: u32,
    ) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.initial_call = Some((module, function, arity));
            true
        })
    }

    /// Mark a pending child as a system process.
    pub fn set_system_process(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.system_process = true;
            true
        })
    }

    /// Whether a resident is currently waiting.
    #[must_use]
    pub fn is_waiting(&self, pid: &Pid) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.status == ProcessStatus::Waiting)
        })
    }

    /// Replace scheduler priority and return its prior value.
    pub fn set_priority(&mut self, pid: &Pid, value: ProcessPriority) -> Option<ProcessPriority> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_priority(process?, value))
        })
    }

    /// Replace minimum heap size and return its prior value.
    pub fn set_min_heap_size(&mut self, pid: &Pid, value: usize) -> Option<usize> {
        self.write_process(pid, |process| {
            Some(SignalDispatch::process_flag_min_heap_size(process?, value))
        })
    }

    /// Replace `async_dist` and return its prior value.
    pub fn set_async_dist(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(std::mem::replace(&mut process?.flags.async_dist, value))
        })
    }

    /// Arm one exact native kernel classifier bit on a resident.
    pub fn arm_kernel_mask(&mut self, pid: &Pid, mask: dreamvm_bif_traits::KernelMask) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.arm_kernel(mask);
            true
        })
    }

    /// Replace the error-handler module and return its prior override.
    pub fn set_error_handler(&mut self, pid: &Pid, module: AtomIndex) -> Option<Option<AtomIndex>> {
        self.write_process(pid, |process| {
            Some(process?.flags.error_handler.replace(module))
        })
    }

    /// Replace the maximum-heap policy and return its prior policy.
    pub fn set_max_heap_size(
        &mut self,
        pid: &Pid,
        size: Option<usize>,
        kill: bool,
        error_logger: bool,
    ) -> Option<(Option<usize>, bool, bool)> {
        self.write_process(pid, |process| {
            let process = process?;
            let prior = (
                process.flags.max_heap_size,
                process.flags.max_heap_size_kill,
                process.flags.max_heap_size_error_logger,
            );
            process.flags.max_heap_size = size;
            process.flags.max_heap_size_kill = kill;
            process.flags.max_heap_size_error_logger = error_logger;
            Some(prior)
        })
    }

    /// Return the current maximum-heap policy for validation before update.
    #[must_use]
    pub fn max_heap_size(&self, pid: &Pid) -> Option<(Option<usize>, bool, bool)> {
        self.read_process(pid, |process| {
            let process = process?;
            Some((
                process.flags.max_heap_size,
                process.flags.max_heap_size_kill,
                process.flags.max_heap_size_error_logger,
            ))
        })
    }

    /// Replace the full-sweep threshold and return its prior effective value.
    ///
    /// # Panics
    ///
    /// Panics if the checked current-heap authority disappears before mutation.
    pub fn set_fullsweep_after(&mut self, pid: &Pid, value: u32) -> Option<u32> {
        if self.addresses_current(pid) && self.current_heap.is_some() {
            let prior = self.write_process(pid, |process| {
                let process = process?;
                Some(
                    process
                        .flags
                        .fullsweep_after
                        .replace(value)
                        .unwrap_or(u16::MAX as u32),
                )
            })?;
            self.current_heap
                .expect("the current heap was checked above")
                .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
            return Some(prior);
        }
        self.backend.set_process_fullsweep_after(
            self.current.as_mut().map(|current| &mut *current.process),
            pid,
            value,
        )
    }

    /// Replace the binary virtual-heap floor and return its prior value.
    pub fn set_min_bin_vheap_size(&mut self, pid: &Pid, value: usize) -> Option<usize> {
        let vm_floor = self.backend.spawn_defaults().min_bin_vheap_size;

        if self.addresses_current(pid)
            && let Some(heap) = self.current_heap
        {
            let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);
            let prior = heap.set_min_bin_vheap_size(rounded);
            return Some(prior);
        }
        self.backend.set_process_min_bin_vheap_size(
            self.current.as_mut().map(|current| &mut *current.process),
            pid,
            value,
            vm_floor,
        )
    }

    /// Replace the VM-wide full-sweep default and return its prior value.
    pub fn set_default_fullsweep_after(&self, value: u32) -> u32 {
        self.backend.set_default_fullsweep_after(value)
    }

    /// Replace the VM-wide minimum heap default and return its prior value.
    pub fn set_default_min_heap_size(&self, value: usize) -> usize {
        self.backend.set_default_min_heap_size(value)
    }

    /// Replace the VM-wide minimum binary virtual heap default.
    pub fn set_default_min_bin_vheap_size(&self, value: usize) -> usize {
        self.backend.set_default_min_bin_vheap_size(value)
    }

    /// Read the VM-wide minimum heap default.
    #[must_use]
    pub fn default_min_heap_size(&self) -> usize {
        self.backend.spawn_defaults().min_heap_size
    }

    /// Replace the VM-wide maximum heap policy and return its prior policy.
    pub fn set_default_max_heap(
        &self,
        size: usize,
        kill: bool,
        error_logger: bool,
        include_shared_binaries: bool,
    ) -> (usize, bool, bool, bool) {
        self.backend
            .set_default_max_heap(size, kill, error_logger, include_shared_binaries)
    }

    /// Whether garbage collection is desired (OTP `ERTS_IS_GC_DESIRED_INTERNAL`).
    #[doc(hidden)]
    #[must_use]
    pub fn is_gc_desired(
        &self,
        pid: &Pid,
        observation: &crate::ProcessHeapObservation,
        stack_words: usize,
    ) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|p| p.is_gc_desired_from_gc_info(&observation.gc_info, stack_words))
        })
    }

    /// Check GC policy for the interpreter actor bound to this scope.
    #[doc(hidden)]
    #[must_use]
    pub fn actor_gc_desired(
        &self,
        pid: &Pid,
        observation: &crate::ProcessHeapObservation,
        stack_words: usize,
    ) -> bool {
        self.read_actor_process(pid, |process| {
            process.is_some_and(|p| p.is_gc_desired_from_gc_info(&observation.gc_info, stack_words))
        })
    }

    /// Fast O(1) check for forced GC or non-zero received fragment words on the current actor.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn actor_force_gc_or_received_fragment_words(&self, pid: &Pid) -> (bool, usize) {
        self.read_actor_process(pid, |process| {
            process.map_or((false, 0), |p| {
                (
                    p.flags.gc_request.is_some(),
                    p.inbox.received_fragment_words(),
                )
            })
        })
    }
}
