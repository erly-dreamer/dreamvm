//! Exact VM scheduler binding policy and realized CPU assignments.

use std::sync::{Arc, Mutex};

const SCHED_BIND_UNBOUND: u8 = 0;
const SCHED_BIND_SPREAD: u8 = 1;
const SCHED_BIND_PROCESSOR_SPREAD: u8 = 2;
const SCHED_BIND_THREAD_SPREAD: u8 = 3;
const SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD: u8 = 4;
const SCHED_BIND_NO_NODE_PROCESSOR_SPREAD: u8 = 5;
const SCHED_BIND_NO_NODE_THREAD_SPREAD: u8 = 6;
const SCHED_BIND_NO_SPREAD: u8 = 7;

/// The OTP atom name for a stored bind order. `default_bind` never appears here
/// It is normalised to `thread_no_node_processor_spread` on store, matching
/// OTP's `bound_schedulers_term`, which has no `default_bind` case.
fn scheduler_bind_order_name(order: u8) -> &'static str {
    match order {
        SCHED_BIND_SPREAD => "spread",
        SCHED_BIND_PROCESSOR_SPREAD => "processor_spread",
        SCHED_BIND_THREAD_SPREAD => "thread_spread",
        SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD => "thread_no_node_processor_spread",
        SCHED_BIND_NO_NODE_PROCESSOR_SPREAD => "no_node_processor_spread",
        SCHED_BIND_NO_NODE_THREAD_SPREAD => "no_node_thread_spread",
        SCHED_BIND_NO_SPREAD => "no_spread",
        // SCHED_BIND_UNBOUND and, defensively, any unexpected value.
        _ => "unbound",
    }
}

/// Parse an OTP bind-type atom name to its stored order, normalising
/// `default_bind` to `thread_no_node_processor_spread` (OTP's compile-time
/// alias). Returns `None` for unrecognised names, matching OTP's final `else`
/// in `erts_bind_schedulers` (a `badarg`).
fn scheduler_bind_order_from_name(name: &str) -> Option<u8> {
    Some(match name {
        "unbound" => SCHED_BIND_UNBOUND,
        "spread" => SCHED_BIND_SPREAD,
        "processor_spread" => SCHED_BIND_PROCESSOR_SPREAD,
        "thread_spread" => SCHED_BIND_THREAD_SPREAD,
        "thread_no_node_processor_spread" | "default_bind" => {
            SCHED_BIND_THREAD_NO_NODE_PROCESSOR_SPREAD
        }
        "no_node_processor_spread" => SCHED_BIND_NO_NODE_PROCESSOR_SPREAD,
        "no_node_thread_spread" => SCHED_BIND_NO_NODE_THREAD_SPREAD,
        "no_spread" => SCHED_BIND_NO_SPREAD,
        _ => return None,
    })
}

/// Shared binding authority owned by one VM. CPU masks contain scalar IDs only.
#[derive(Clone, Default)]
pub struct SchedulerBindings {
    state: Arc<Mutex<BindingState>>,
}

#[derive(Default)]
struct BindingState {
    order: u8,
    generation: u64,
    realized: Vec<Option<u32>>,
    requested: Vec<Option<u32>>,
    initial_masks: Vec<Option<Vec<u32>>>,
}

/// Checked immutable policy publication, admitted before any control is sent.
pub struct PreparedSchedulerBinding {
    order: u8,
    generation: u64,
    prior: &'static str,
    expected: u64,
    owner: Arc<Mutex<BindingState>>,
    requested: Vec<Option<u32>>,
}

impl PreparedSchedulerBinding {
    /// Checked generation selected by this exact owner.
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Previous policy returned only after terminal admission.
    pub fn prior(&self) -> &'static str {
        self.prior
    }
    /// Retain the exact admitted assignments for scheduler-thread startup.
    pub fn with_requests(mut self, requested: Vec<Option<u32>>) -> Self {
        self.requested = requested;
        self
    }
}

/// Resource exhaustion or malformed owner coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerBindingFailure {
    /// Checked capacity or generation exhaustion.
    Storage,
    /// A policy name or home coordinate is invalid.
    Invalid,
    /// The exact owner or policy generation has changed.
    Stale,
}

impl SchedulerBindings {
    /// Read the configured binding policy.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn policy(&self) -> &'static str {
        scheduler_bind_order_name(
            self.state
                .lock()
                .expect("scheduler binding lock poisoned")
                .order,
        )
    }

    /// Validate a policy without changing this VM.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` for an unknown policy, or `Storage` when generation or capacity is exhausted.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn prepare(
        &self,
        name: &str,
        count: usize,
    ) -> Result<PreparedSchedulerBinding, SchedulerBindingFailure> {
        let order = scheduler_bind_order_from_name(name).ok_or(SchedulerBindingFailure::Invalid)?;
        let mut state = self.state.lock().expect("scheduler binding lock poisoned");
        let generation = state
            .generation
            .checked_add(1)
            .ok_or(SchedulerBindingFailure::Storage)?;
        let extra = count.saturating_sub(state.realized.len());
        state
            .realized
            .try_reserve(extra)
            .map_err(|_| SchedulerBindingFailure::Storage)?;
        let extra_masks = count.saturating_sub(state.initial_masks.len());
        state
            .initial_masks
            .try_reserve(extra_masks)
            .map_err(|_| SchedulerBindingFailure::Storage)?;
        state.realized.resize(count, None);
        state.initial_masks.resize_with(count, || None);
        Ok(PreparedSchedulerBinding {
            order,
            generation,
            prior: scheduler_bind_order_name(state.order),
            expected: state.generation,
            owner: Arc::clone(&self.state),
            requested: Vec::new(),
        })
    }

    /// Check that an admitted policy still belongs to the current generation.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn is_current(&self, prepared: &PreparedSchedulerBinding) -> bool {
        let state = self.state.lock().expect("scheduler binding lock poisoned");
        Arc::ptr_eq(&self.state, &prepared.owner) && state.generation == prepared.expected
    }

    /// Publish the admitted policy after the prior return terminal is ready.
    ///
    /// # Errors
    ///
    /// Returns `Stale` when the prepared owner or generation no longer matches.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn activate(
        &self,
        prepared: PreparedSchedulerBinding,
    ) -> Result<(), SchedulerBindingFailure> {
        let mut state = self.state.lock().expect("scheduler binding lock poisoned");
        if !Arc::ptr_eq(&self.state, &prepared.owner) || state.generation != prepared.expected {
            return Err(SchedulerBindingFailure::Stale);
        }
        state.order = prepared.order;
        state.generation = prepared.generation;
        state.requested = prepared.requested;
        Ok(())
    }

    /// Capture a home's original affinity mask once, before any pin.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` when the home coordinate overflows, or `Storage` when capacity is exhausted.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn retain_initial_mask(
        &self,
        home: usize,
        mask: Vec<u32>,
    ) -> Result<(), SchedulerBindingFailure> {
        let mut state = self.state.lock().expect("scheduler binding lock poisoned");
        let count = home
            .checked_add(1)
            .ok_or(SchedulerBindingFailure::Invalid)?;
        let extra = count.saturating_sub(state.realized.len());
        state
            .realized
            .try_reserve(extra)
            .map_err(|_| SchedulerBindingFailure::Storage)?;
        let extra_masks = count.saturating_sub(state.initial_masks.len());
        state
            .initial_masks
            .try_reserve(extra_masks)
            .map_err(|_| SchedulerBindingFailure::Storage)?;
        if state.realized.len() < count {
            state.realized.resize(count, None);
        }
        if state.initial_masks.len() < count {
            state.initial_masks.resize_with(count, || None);
        }
        if state.initial_masks[home].is_none() {
            state.initial_masks[home] = Some(mask);
        }
        Ok(())
    }

    /// Borrow the original mask, including during an already bound thread's retry.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn with_initial_mask<R>(&self, home: usize, f: impl FnOnce(Option<&[u32]>) -> R) -> R {
        let state = self.state.lock().expect("scheduler binding lock poisoned");
        f(state.initial_masks.get(home).and_then(Option::as_deref))
    }

    /// Serialize a current-generation syscall and its realized observation.
    ///
    /// # Errors
    ///
    /// Returns `Stale` for a changed generation or `Invalid` for an absent home.
    /// The inner result preserves the syscall error without changing the observation.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn apply<E>(
        &self,
        generation: u64,
        home: usize,
        action: impl FnOnce() -> Result<Option<u32>, E>,
    ) -> Result<Result<Option<u32>, E>, SchedulerBindingFailure> {
        let mut state = self.state.lock().expect("scheduler binding lock poisoned");
        if state.generation != generation {
            return Err(SchedulerBindingFailure::Stale);
        }
        let slot = state
            .realized
            .get_mut(home)
            .ok_or(SchedulerBindingFailure::Invalid)?;
        let result = action();
        if let Ok(realized) = result {
            *slot = realized;
        }
        Ok(result)
    }

    /// Restore an exiting home's original mask and retire its realized binding.
    ///
    /// The caller must run on that home's thread. The action is a safe OS
    /// affinity syscall only; it must not reenter the owner or run callbacks.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` when the home has no original mask or realized slot.
    /// The inner result preserves the restore error without retiring the binding.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn release_home<E>(
        &self,
        home: usize,
        restore: impl FnOnce(&[u32]) -> Result<(), E>,
    ) -> Result<Result<(), E>, SchedulerBindingFailure> {
        let mut state = self.state.lock().expect("scheduler binding lock poisoned");
        let mask = state
            .initial_masks
            .get(home)
            .and_then(Option::as_deref)
            .ok_or(SchedulerBindingFailure::Invalid)?;
        let result = restore(mask);
        if result.is_ok() {
            *state
                .realized
                .get_mut(home)
                .ok_or(SchedulerBindingFailure::Invalid)? = None;
        }
        Ok(result)
    }

    /// Coherent policy and generation for scheduler-thread entry.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn configuration(&self) -> (&'static str, u64) {
        let state = self.state.lock().expect("scheduler binding lock poisoned");
        (scheduler_bind_order_name(state.order), state.generation)
    }

    /// Current generation for initial scheduler-thread application.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn generation(&self) -> u64 {
        self.state
            .lock()
            .expect("scheduler binding lock poisoned")
            .generation
    }

    /// Read one coherent requested assignment and generation for thread entry.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn current_request(&self, home: usize) -> (u64, Option<Option<u32>>) {
        let state = self.state.lock().expect("scheduler binding lock poisoned");
        (state.generation, state.requested.get(home).copied())
    }

    /// Observe actual OS results while holding this VM's sole binding owner.
    ///
    /// # Panics
    ///
    /// Panics if a prior owner operation poisoned the binding lock.
    pub fn with_realized<R>(&self, f: impl FnOnce(&[Option<u32>]) -> R) -> R {
        let state = self.state.lock().expect("scheduler binding lock poisoned");
        f(&state.realized)
    }
}
