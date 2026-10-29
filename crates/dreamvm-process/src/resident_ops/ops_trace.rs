//! `ResidentOps` trace flags, seq-trace state and call saving.

use super::*;

impl<'a, 'heap> ResidentOps<'a, 'heap> {
    /// Return the post-publication trace code barrier, if installed.
    ///
    /// A successful `trace_pattern` publication invokes this so native code
    /// regions compiled before the mutation deopt at their next guarded
    /// external-call site instead of running blind to the new pattern; see
    /// [`dreamvm_bif_traits::TraceCodeBarrier`].
    #[must_use]
    pub fn trace_code_barrier(&self) -> Option<TraceCodeBarrier> {
        self.backend.trace_code_barrier()
    }

    /// Publish one trace-change request to its canonical target owner.
    ///
    /// Preparation refusal leaves the exact request in `source`. Accepted
    /// publication consumes it once; the acknowledgement remains its unique
    /// completion producer. The nested result preserves a contained publication
    /// incident for the caller to retire outside its current owner visit.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` or `TargetGone` before consuming the request when
    /// route or carrier preparation refuses admission. The inner result retains
    /// a publication cleanup panic rather than dropping its payload here.
    #[doc(hidden)]
    pub fn publish_selected_trace_change(
        &mut self,
        target: &Pid,
        source: &mut Option<crate::SelectedTraceChangeRequest>,
    ) -> Result<std::thread::Result<bool>, dreamvm_error::SelectedTraceChangeOutcome> {
        self.backend.publish_selected_trace_change(
            self.current.as_mut().map(|current| &mut *current.process),
            target,
            source,
        )
    }

    /// Read an owned copy of a process's sequential-trace token.
    #[must_use]
    /// Retire only stale token state and queued carriers under the target owner.
    #[doc(hidden)]
    pub fn reset_owner_seq_trace_state(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.retire_stale_seq_trace_state();
            true
        })
    }

    /// Reset a process's sequential-trace token.
    pub fn reset_seq_trace_token(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.reset_seq_trace_token();
            true
        })
    }

    /// Clear all process trace state for one resident.
    pub fn clear_process_trace(&mut self, pid: &Pid) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.flags.trace_flags = 0;
            process.flags.tracer = None;
            true
        })
    }

    /// Read the effective trace flags and owned tracer identity.
    #[must_use]
    pub fn process_trace_pair(&self, pid: &Pid) -> (u32, Option<Pid>) {
        self.read_process(pid, |process| {
            process.map_or((0, None), |process| {
                (
                    process.flags.effective_trace_flags(),
                    process.flags.tracer.clone(),
                )
            })
        })
    }

    /// Read raw trace flags and the owned tracer identity.
    #[must_use]
    pub fn raw_process_trace_pair(&self, pid: &Pid) -> Option<(u32, Option<Pid>)> {
        self.read_process(pid, |process| {
            process.map(|process| (process.flags.trace_flags, process.flags.tracer.clone()))
        })
    }

    /// Read the canonical suppression flag without copying diagnostic state.
    #[must_use]
    pub fn process_is_sensitive(&self, pid: &Pid) -> Option<bool> {
        self.read_process(pid, |process| {
            process.map(|process| process.flags.sensitive)
        })
    }

    /// Read the interpreter actor's live suppression flag.
    #[doc(hidden)]
    #[must_use]
    pub fn actor_is_sensitive(&self, pid: &Pid) -> Option<bool> {
        self.read_actor_process(pid, |process| {
            process.map(|process| process.flags.sensitive)
        })
    }

    /// Read one process's raw trace flag word.
    #[must_use]
    pub fn process_trace_flags(&self, pid: &Pid) -> Option<u32> {
        self.read_process(pid, |process| {
            process.map(|process| process.flags.trace_flags)
        })
    }

    /// Publish the OR of every selected trace-session membership for one
    /// resident process. The session registry owns each tracer association;
    /// this PCB field is only the aggregate event/JIT gate. The previous word
    /// is returned so a refused enclosing settlement can restore it through
    /// the same process-owner method before releasing its publication guard.
    pub fn set_selected_trace_aggregate(&mut self, pid: &Pid, flags: u32) -> Option<u32> {
        self.write_process(pid, |process| {
            let process = process?;
            let previous = process.flags.trace_flags;
            process.flags.trace_flags = flags;
            Some(previous)
        })
    }

    /// Publish a prepared trace result and its derived PCB gate under one
    /// exact live target visit. A missing or exiting target never invokes the
    /// publication callback. The callback must be infallible and perform no
    /// allocation; its result has already been built and admitted by the
    /// scheduler before this visit starts.
    pub fn with_selected_tracee_aggregate<R>(
        &mut self,
        pid: &Pid,
        flags: u32,
        publish_prepared_result: impl FnOnce() -> R,
    ) -> Option<(u32, R)> {
        self.write_process(pid, |process| {
            process?.with_selected_tracee_aggregate(flags, publish_prepared_result)
        })
    }

    /// Whether tracing or saved-call recording requires interpreted execution.
    #[must_use]
    pub fn jit_observability(&self, pid: &Pid) -> Option<(u32, Option<usize>)> {
        self.read_process(pid, |process| {
            process.map(|process| (process.flags.trace_flags, process.flags.save_calls_depth))
        })
    }

    /// Whether one raw process-trace flag is set.
    #[must_use]
    pub fn trace_flag_is_set(&self, pid: &Pid, flag: u32) -> bool {
        self.read_process(pid, |process| {
            process.is_some_and(|process| process.flags.trace_flags & flag != 0)
        })
    }

    /// Set or clear the trace-silent bit on one resident.
    pub fn set_trace_silent(&mut self, pid: &Pid, silent: bool, bit: u32) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if silent {
                process.flags.trace_flags |= bit;
            } else {
                process.flags.trace_flags &= !bit;
            }
            true
        })
    }

    /// Apply raw trace flag bits without changing tracer identity.
    pub fn apply_trace_flag_bits(&mut self, pid: &Pid, bits: u32, enable: bool) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            if enable {
                process.flags.trace_flags |= bits;
            } else {
                process.flags.trace_flags &= !bits;
            }
            true
        })
    }

    /// Apply or clear trace flags on one resident.
    pub fn update_process_trace(
        &mut self,
        pid: &Pid,
        flags: u32,
        tracer: Pid,
        enable: bool,
    ) -> Option<(u32, Pid)> {
        self.write_process(pid, |process| {
            let process = process?;
            if enable {
                process.flags.trace_flags |= flags;
                if flags != 0 {
                    process.flags.tracer = Some(tracer.clone());
                }
            } else {
                process.flags.trace_flags &= !flags;
                if process.flags.trace_flags == 0 {
                    process.flags.tracer = None;
                }
            }
            Some((process.flags.trace_flags, tracer))
        })
    }

    /// Apply inherited trace state and its source one-shot clearing atomically.
    pub fn inherit_process_trace(
        &mut self,
        target: &Pid,
        inherited_flags: u32,
        tracer: Option<Pid>,
        source: &Pid,
        source_clear: u32,
    ) {
        self.write_process(target, |process| {
            if let Some(process) = process {
                process.flags.trace_flags |= inherited_flags;
                if process.flags.tracer.is_none() {
                    process.flags.tracer = tracer;
                }
            }
        });
        if source_clear != 0 {
            self.write_process(source, |process| {
                if let Some(process) = process {
                    process.flags.trace_flags &= !source_clear;
                    if process.flags.trace_flags == 0 {
                        process.flags.tracer = None;
                    }
                }
            });
        }
    }

    /// Record one external call in a resident's saved-call ring.
    pub fn record_last_call(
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
            process.push_last_call(module, function, arity);
            true
        })
    }

    /// Record one committed event in the original resident's saved-call ring.
    pub fn record_saved_call(&mut self, pid: &Pid, event: crate::SavedCallEvent) -> bool {
        self.write_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_saved_call(event);
            true
        })
    }

    /// Record a call on the interpreter actor bound to this scope.
    #[doc(hidden)]
    pub fn record_actor_saved_call(&mut self, pid: &Pid, event: crate::SavedCallEvent) -> bool {
        self.write_actor_process(pid, |process| {
            let Some(process) = process else {
                return false;
            };
            process.push_saved_call(event);
            true
        })
    }

    /// Replace `sensitive` and return its prior value.
    pub fn set_sensitive(&mut self, pid: &Pid, value: bool) -> Option<bool> {
        self.write_process(pid, |process| {
            Some(std::mem::replace(&mut process?.flags.sensitive, value))
        })
    }

    /// Replace saved-call depth and return its prior depth.
    pub fn set_save_calls(&mut self, pid: &Pid, depth: usize) -> Option<usize> {
        self.write_process(pid, |process| {
            let process = process?;
            let prior = process.flags.save_calls_depth.unwrap_or(0);
            if depth == 0 {
                process.flags.save_calls_depth = None;
                if let Some(rare) = process.rare_opt_mut() {
                    rare.last_calls.clear();
                }
            } else {
                process.flags.save_calls_depth = Some(depth);
                if let Some(rare) = process.rare_opt_mut() {
                    while rare.last_calls.len() > depth {
                        rare.last_calls.pop_front();
                    }
                }
            }
            Some(prior)
        })
    }

    /// Replace the VM-wide stacktrace depth default.
    pub fn set_default_backtrace_depth(&self, value: usize) -> usize {
        self.backend.set_default_backtrace_depth(value)
    }
}
