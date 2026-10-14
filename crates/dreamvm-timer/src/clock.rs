//! VM-owned paired clock correction prerequisite. Observation never publishes
//! an offset change; its original prepared update must first be admitted by
//! the scheduler's time-offset monitor owner.
#[cfg(not(test))]
use std::sync::Mutex as StateLock;
#[cfg(test)]
use std::sync::RwLock as StateLock;
#[cfg(not(test))]
type StateReadGuard<'a> = std::sync::MutexGuard<'a, State>;
#[cfg(test)]
type StateReadGuard<'a> = std::sync::RwLockReadGuard<'a, State>;
#[cfg(not(test))]
type StateWriteGuard<'a> = std::sync::MutexGuard<'a, State>;
#[cfg(test)]
type StateWriteGuard<'a> = std::sync::RwLockWriteGuard<'a, State>;
#[cfg(all(test, unix))]
const SPLIT_HOST_SAMPLING: bool = true;

const SECOND: i64 = 1_000_000_000;
const SHORT: i64 = 15 * SECOND;
const LONG: i64 = 60 * SECOND;

/// The immutable boot-time clock policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeWarpMode {
    /// Keep the published offset fixed and correct monotonic time.
    No,
    /// Permit one finalization of the preliminary offset.
    Single,
    /// Publish qualified offset changes as the host wall clock changes.
    Multi,
}
/// The offset state reported by single-mode finalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeOffsetState {
    /// Single mode has not yet finalized its offset.
    Preliminary,
    /// The published offset is final.
    Final,
    /// Multi mode permits further published offset changes.
    Volatile,
}
/// A qualified host-clock or arithmetic rejection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockError {
    /// This platform has no qualified corrected host-clock adapter.
    UnsupportedPlatform,
    /// A qualified operating-system clock call failed.
    HostRead,
    /// The host reported a nonpositive clock resolution.
    InvalidResolution,
    /// A time value or arithmetic result is not representable.
    Range,
    /// The qualified host monotonic clock moved backwards.
    MonotonicBackwards,
    /// The original clock generation cannot advance without wrapping.
    GenerationExhausted,
    /// The proposal belongs to another clock or an earlier generation.
    StaleUpdate,
}
impl std::fmt::Display for ClockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnsupportedPlatform => "host clock correction is not qualified on this platform",
            Self::HostRead => "operating-system clock observation failed",
            Self::InvalidResolution => "host clock resolution is invalid",
            Self::Range => "clock value is outside the supported range",
            Self::MonotonicBackwards => "host monotonic clock moved backwards",
            Self::GenerationExhausted => "clock generation is exhausted",
            Self::StaleUpdate => "clock update identity or generation is stale",
        })
    }
}
impl std::error::Error for ClockError {}
/// One committed paired clock observation, in nanoseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockObservation {
    /// Corrected elapsed monotonic nanoseconds in this VM.
    pub monotonic_ns: i64,
    /// Monotonic time plus the currently published offset.
    pub system_ns: i64,
    /// The committed system-to-monotonic offset in nanoseconds.
    pub offset_ns: i64,
}
/// An original offset publication requiring monitor delivery admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OffsetChange {
    /// Offset published before this admitted change.
    pub previous_ns: i64,
    /// Offset proposed for publication by the same original update.
    pub current_ns: i64,
}
#[derive(Clone, Copy)]
struct HostSample {
    monotonic: i64,
    system: i64,
}
// OTP erl_time_sup.c keeps one bounded window in the correction owner.
#[derive(Clone, Copy, Debug, Default)]
struct DriftInterval {
    mono: i64,
    system: i64,
    mono_diff: i64,
    system_diff: i64,
}
#[derive(Clone, Copy, Debug)]
struct DriftWindow {
    intervals: [DriftInterval; 50],
    count: usize,
    index: usize,
    dirty: i32,
    mono_acc: i128,
    system_acc: i128,
    error: i64,
    use_average: bool,
    initialized: bool,
}
impl DriftWindow {
    fn new(host: HostSample, resolution: i64) -> Self {
        let length = 32_i128 * i128::from(resolution) / 1000;
        let count = usize::try_from((length / 15).clamp(5, 50)).unwrap_or(50);
        let mut intervals = [DriftInterval::default(); 50];
        intervals[0].mono = host.monotonic;
        intervals[0].system = host.system;
        Self {
            intervals,
            count,
            index: 0,
            dirty: count as i32,
            mono_acc: 0,
            system_acc: 0,
            error: resolution.saturating_mul(32) / 15,
            use_average: length > 15,
            initialized: false,
        }
    }
    fn update(&mut self, host: HostSample, drift: i64) -> Result<(i64, bool), ClockError> {
        let old = self.intervals[self.index];
        let mono = host
            .monotonic
            .checked_sub(old.mono)
            .ok_or(ClockError::Range)?;
        if mono <= 0 {
            return Err(ClockError::MonotonicBackwards);
        }
        let mut system = host
            .system
            .checked_sub(old.system)
            .ok_or(ClockError::Range)?;
        let limit = i128::from(self.error) + i128::from(mono / SECOND) * 1_000_000;
        let mut difference = i128::from(system) - i128::from(mono);
        let initializing = !self.initialized;
        if initializing {
            if difference.abs() > limit {
                system = mono;
                difference = 0;
            }
            for entry in &mut self.intervals[..self.count] {
                *entry = DriftInterval {
                    mono: old.mono,
                    system: old.system,
                    mono_diff: mono,
                    system_diff: system,
                };
            }
            self.mono_acc = i128::from(mono) * self.count as i128;
            self.system_acc = i128::from(system) * self.count as i128;
            self.initialized = true;
        } else if mono < SHORT - 2_000_000 {
            return Ok((drift, false));
        }
        let average = (self.system_acc - self.mono_acc) * i128::from(SECOND) / self.mono_acc;
        self.index = (self.index + 1) % self.count;
        let replaced = self.intervals[self.index];
        self.mono_acc += i128::from(mono) - i128::from(replaced.mono_diff);
        self.system_acc += i128::from(system) - i128::from(replaced.system_diff);
        self.intervals[self.index] = DriftInterval {
            mono: host.monotonic,
            system: host.system,
            mono_diff: mono,
            system_diff: system,
        };
        if difference.abs() > limit {
            self.dirty = self.count as i32;
            return Ok((drift, true));
        }
        if self.dirty > 0 {
            self.dirty -= 1;
            return if initializing {
                Ok((
                    i64::try_from(difference * i128::from(SECOND) / i128::from(mono))
                        .map_err(|_| ClockError::Range)?,
                    true,
                ))
            } else {
                Ok((drift, false))
            };
        }
        let forced = self.dirty == 0;
        if forced {
            self.dirty = -1;
        }
        let estimate = if self.use_average {
            (self.system_acc - self.mono_acc) * i128::from(SECOND) / self.mono_acc
        } else {
            difference * i128::from(SECOND) / i128::from(mono)
        };
        if (average - estimate).abs() > 50_000 {
            self.dirty = self.count as i32;
            return Ok((drift, true));
        }
        let adjustment = (estimate - i128::from(drift)).clamp(-50_000, 50_000);
        let changed = forced || adjustment.abs() > 5000;
        Ok((
            if changed {
                i64::try_from(i128::from(drift) + adjustment).map_err(|_| ClockError::Range)?
            } else {
                drift
            },
            changed,
        ))
    }
}
#[derive(Clone, Copy, Debug)]
struct State {
    generation: u64,
    host_anchor: i64,
    mono_anchor: i64,
    offset: i64,
    shadow: i64,
    error: i64,
    drift: i64,
    drift_window: Option<DriftWindow>,
    next_check: i64,
    short_checks: u8,
    preliminary: bool,
}
/// A source-preserving scalar proposal for this clock's next generation.
/// No offset is published until `VmClock::commit` accepts this exact update.
#[derive(Debug)]
pub struct ClockUpdate {
    clock_identity: std::sync::Arc<()>,
    generation: u64,
    state: State,
    change: Option<OffsetChange>,
    prior: Option<TimeOffsetState>,
}
impl ClockUpdate {
    /// The original publication to preadmit, including single finalization.
    pub fn offset_change(&self) -> Option<OffsetChange> {
        self.change
    }
    /// The prior offset state returned by finalization.
    pub fn prior_offset_state(&self) -> Option<TimeOffsetState> {
        self.prior
    }
}
/// Rejection returns the same proposal and leaves the clock unchanged.
#[derive(Debug)]
pub struct ClockUpdateRejection {
    /// The typed reason that left the clock unchanged.
    pub reason: ClockError,
    /// The unchanged original proposal for retirement or retry.
    pub update: ClockUpdate,
}
impl std::fmt::Display for ClockUpdateRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(formatter)
    }
}
impl std::error::Error for ClockUpdateRejection {}
/// Exact clock admission held while the original return and monitor cohort
/// finish their own admission. Dropping it leaves the clock unchanged.
pub struct ClockCommitGuard<'a> {
    original: StateWriteGuard<'a>,
    next: State,
}
impl ClockCommitGuard<'_> {
    /// Publish the already qualified scalar state without allocation or failure.
    pub fn commit(mut self) {
        *self.original = self.next;
    }
}
/// One VM's paired clock and correction anchor. Sibling schedulers share it;
/// independent VMs construct separate owners.
#[derive(Debug)]
pub struct VmClock {
    last_legacy_timestamp_us: std::sync::atomic::AtomicI64,
    identity: std::sync::Arc<()>,
    mode: TimeWarpMode,
    small: i64,
    large: i64,
    state: StateLock<State>,
}
/// Metadata and raw nanosecond observation from the clock's native provider.
#[derive(Clone, Copy, Debug)]
pub struct HostTimeSource {
    /// Native sampling function name.
    pub function: &'static str,
    /// Native clock identifier, when the provider has one.
    pub clock_id: Option<&'static str>,
    /// Provider ticks per second, as in OTP's source-info proplist.
    pub resolution: u64,
    /// Effective sampling ticks per second for monotonic observations.
    pub used_resolution: Option<u64>,
    /// Raw provider time converted to nanoseconds.
    pub time_ns: i64,
}
impl VmClock {
    /// Observe the actual native source, without correction or virtual time.
    ///
    /// # Errors
    /// Returns native sampling or resolution qualification failure.
    pub fn host_time_source(&self, monotonic: bool) -> Result<HostTimeSource, ClockError> {
        host_time_source(monotonic)
    }

    /// Qualify Unix CLOCK_MONOTONIC and CLOCK_REALTIME and their resolution.
    /// Linux uses its adjusted host clock; other Unix hosts also estimate drift.
    ///
    /// # Errors
    /// Returns a typed host, range, or qualification rejection without publication.
    pub fn new(mode: TimeWarpMode) -> Result<Self, ClockError> {
        Self::from_sample(mode, host_sample()?, host_resolution()?)
    }
    fn from_sample(
        mode: TimeWarpMode,
        host: HostSample,
        resolution: i64,
    ) -> Result<Self, ClockError> {
        if resolution <= 0 {
            return Err(ClockError::InvalidResolution);
        }
        let large = resolution
            .checked_mul(50)
            .ok_or(ClockError::Range)?
            .max(500_000);
        let offset = truncate_microseconds(host.system);
        Ok(Self {
            last_legacy_timestamp_us: std::sync::atomic::AtomicI64::new(0),
            identity: std::sync::Arc::new(()),
            mode,
            small: large / 10,
            large,
            state: StateLock::new(State {
                generation: 0,
                host_anchor: host.monotonic,
                mono_anchor: 0,
                offset,
                shadow: 0,
                error: 0,
                drift: 0,
                drift_window: (!cfg!(target_os = "linux"))
                    .then(|| DriftWindow::new(host, resolution)),
                next_check: host
                    .monotonic
                    .checked_add(SHORT / 10)
                    .ok_or(ClockError::Range)?,
                short_checks: 10,
                preliminary: mode == TimeWarpMode::Single,
            }),
        })
    }
    /// Correction is enabled only for this successfully qualified owner.
    pub fn has_time_correction(&self) -> bool {
        true
    }
    /// Reserve this VM's strictly increasing legacy timestamp from a paired
    /// system-time sample in microseconds. Independent VMs have independent
    /// sequences; exhaustion rejects instead of wrapping.
    ///
    /// # Errors
    /// Returns `ClockError::Range` if the original sequence cannot advance.
    pub fn reserve_legacy_timestamp_us(&self, sample: i64) -> Result<i64, ClockError> {
        use std::sync::atomic::Ordering;
        let mut previous = self.last_legacy_timestamp_us.load(Ordering::SeqCst);
        loop {
            let next = if sample <= previous {
                previous.checked_add(1).ok_or(ClockError::Range)?
            } else {
                sample
            };
            match self.last_legacy_timestamp_us.compare_exchange(
                previous,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Ok(next),
                Err(observed) => previous = observed,
            }
        }
    }

    /// The immutable mode of this VM's original clock owner.
    pub fn mode(&self) -> TimeWarpMode {
        self.mode
    }
    /// The currently published offset state, without finalizing it.
    ///
    /// # Panics
    /// Panics if the original clock lock was poisoned by an invariant failure.
    pub fn offset_state(&self) -> TimeOffsetState {
        match self.mode {
            TimeWarpMode::No => TimeOffsetState::Final,
            TimeWarpMode::Multi => TimeOffsetState::Volatile,
            TimeWarpMode::Single => {
                if self
                    .read_state()
                    .expect("VM clock lock is not poisoned")
                    .preliminary
                {
                    TimeOffsetState::Preliminary
                } else {
                    TimeOffsetState::Final
                }
            }
        }
    }
    fn read_state(&self) -> std::sync::LockResult<StateReadGuard<'_>> {
        #[cfg(test)]
        {
            self.state.read()
        }
        #[cfg(not(test))]
        {
            self.state.lock()
        }
    }
    fn write_state(&self) -> std::sync::LockResult<StateWriteGuard<'_>> {
        #[cfg(test)]
        {
            self.state.write()
        }
        #[cfg(not(test))]
        {
            self.state.lock()
        }
    }
    /// Extrapolate the committed correction anchor without consuming updates.
    ///
    /// # Errors
    /// Returns a typed host, range, or qualification rejection without publication.
    ///
    /// # Panics
    /// Panics if the original clock lock was poisoned by an invariant failure.
    pub fn observe(&self) -> Result<ClockObservation, ClockError> {
        let state = self.read_state().expect("VM clock lock is not poisoned");
        observation(&state, observation_host_monotonic()?)
    }
    #[cfg(test)]
    fn observe_at(&self, host: i64) -> Result<ClockObservation, ClockError> {
        let state = self.read_state().expect("VM clock lock is not poisoned");
        observation(&state, host)
    }
    /// Host elapsed duration until the original committed correction check.
    /// This read does not prepare or publish an offset change. The deadline is
    /// in the same host coordinate used by correction scheduling, before the
    /// committed drift and error rate map it into VM monotonic time.
    ///
    /// # Errors
    /// Returns a host or arithmetic rejection without changing the clock.
    ///
    /// # Panics
    /// Panics if the original clock lock is poisoned.
    pub fn time_until_update(&self) -> Result<std::time::Duration, ClockError> {
        let state = self.read_state().expect("VM clock lock is not poisoned");
        let host = observation_host_monotonic()?;
        if host < state.host_anchor {
            return Err(ClockError::MonotonicBackwards);
        }
        let remaining = state
            .next_check
            .checked_sub(host)
            .ok_or(ClockError::Range)?
            .max(0);
        Ok(std::time::Duration::from_nanos(remaining as u64))
    }

    /// Prepare a due correction update; observation remains on the old anchor.
    ///
    /// # Errors
    /// Returns a typed host, range, or qualification rejection without publication.
    ///
    /// # Panics
    /// Panics if the original clock lock was poisoned by an invariant failure.
    pub fn prepare_update(&self) -> Result<Option<ClockUpdate>, ClockError> {
        let state = self.read_state().expect("VM clock lock is not poisoned");
        #[cfg(all(test, unix))]
        {
            if SPLIT_HOST_SAMPLING {
                self.prepare_from_sources(&state, host_monotonic, host_system)
            } else {
                self.prepare_from(&state, host_sample()?, false)
            }
        }
        #[cfg(not(all(test, unix)))]
        self.prepare_from(&state, host_sample()?, false)
    }
    #[cfg(all(test, unix))]
    fn prepare_from_sources(
        &self,
        state: &State,
        monotonic: impl FnOnce() -> Result<i64, ClockError>,
        system: impl FnOnce() -> Result<i64, ClockError>,
    ) -> Result<Option<ClockUpdate>, ClockError> {
        let monotonic = monotonic()?;
        if monotonic < state.next_check {
            return Ok(None);
        }
        self.prepare_from(
            state,
            HostSample {
                monotonic,
                system: system()?,
            },
            false,
        )
    }
    /// Prepare single-mode finalization and its exact prior state.
    ///
    /// # Errors
    /// Returns a typed host, range, or qualification rejection without publication.
    ///
    /// # Panics
    /// Panics if the original clock lock was poisoned by an invariant failure.
    pub fn prepare_finalize(&self) -> Result<ClockUpdate, ClockError> {
        let state = self.read_state().expect("VM clock lock is not poisoned");
        self.prepare_from(&state, host_sample()?, true)?
            .ok_or(ClockError::Range)
    }
    #[cfg(test)]
    fn prepare_at(
        &self,
        host: HostSample,
        finalize: bool,
    ) -> Result<Option<ClockUpdate>, ClockError> {
        let original = self.read_state().expect("VM clock lock is not poisoned");
        self.prepare_from(&original, host, finalize)
    }
    fn prepare_from(
        &self,
        original: &State,
        host: HostSample,
        finalize: bool,
    ) -> Result<Option<ClockUpdate>, ClockError> {
        if !finalize && host.monotonic < original.next_check {
            return Ok(None);
        }
        let observed = observation(original, host.monotonic)?;
        let mut next = *original;
        next.host_anchor = host.monotonic;
        next.mono_anchor = observed.monotonic_ns;
        let prior = finalize.then_some(match self.mode {
            TimeWarpMode::No => TimeOffsetState::Final,
            TimeWarpMode::Multi => TimeOffsetState::Volatile,
            TimeWarpMode::Single if original.preliminary => TimeOffsetState::Preliminary,
            TimeWarpMode::Single => TimeOffsetState::Final,
        });
        let mut change = None;
        if finalize {
            if self.mode == TimeWarpMode::Single && original.preliminary {
                next.offset = truncate_microseconds(
                    host.system
                        .checked_sub(observed.monotonic_ns)
                        .ok_or(ClockError::Range)?,
                );
                next.preliminary = false;
                change = Some(OffsetChange {
                    previous_ns: original.offset,
                    current_ns: next.offset,
                });
            }
        } else {
            let mut difference = observed
                .system_ns
                .checked_sub(host.system)
                .ok_or(ClockError::Range)?;
            if original.preliminary {
                difference = difference
                    .checked_add(original.shadow)
                    .ok_or(ClockError::Range)?;
            }
            if difference.unsigned_abs() > (self.small as u64) * 2
                && (self.mode == TimeWarpMode::Multi || original.preliminary)
            {
                if self.mode == TimeWarpMode::Multi {
                    next.offset = truncate_microseconds(
                        host.system
                            .checked_sub(observed.monotonic_ns)
                            .ok_or(ClockError::Range)?,
                    );
                    change = Some(OffsetChange {
                        previous_ns: original.offset,
                        current_ns: next.offset,
                    });
                } else {
                    next.shadow = original
                        .shadow
                        .checked_sub(difference)
                        .ok_or(ClockError::Range)?;
                }
                difference = 0;
            }
            next.error = if original.error == 0 {
                if difference < -self.small {
                    if difference < -self.large { 20 } else { 1 }
                } else if difference > self.small {
                    if difference > self.large { -20 } else { -1 }
                } else {
                    0
                }
            } else if original.error > 0 && difference < 0 {
                if difference < -self.large {
                    20
                } else {
                    original.error
                }
            } else if original.error < 0 && difference > 0 {
                if difference > self.large {
                    -20
                } else {
                    original.error
                }
            } else if difference > self.small {
                if difference > self.large { -20 } else { -1 }
            } else if difference < -self.small {
                if difference < -self.large { 20 } else { 1 }
            } else {
                0
            };
            let drift_changed = if let Some(window) = &mut next.drift_window {
                let (drift, changed) = window.update(host, original.drift)?;
                next.drift = drift;
                changed
            } else {
                false
            };
            if drift_changed
                || change.is_some()
                || next.shadow != original.shadow
                || next.error != original.error
            {
                next.short_checks = 10;
            } else if host.monotonic - original.host_anchor >= SHORT - SECOND {
                next.short_checks = next.short_checks.saturating_sub(1);
            }
            let mut interval = if next.error == 0 {
                LONG
            } else {
                i64::try_from(
                    (i128::from(difference).abs() * 2048 / i128::from(next.error).abs())
                        .min(i128::from(LONG)),
                )
                .map_err(|_| ClockError::Range)?
                .max(10_000_000)
            };
            // OTP schedules correction checks at integral milliseconds.
            interval = interval / 1_000_000 * 1_000_000;
            if next.short_checks != 0 || next.drift_window.is_some_and(|window| window.dirty >= 0) {
                interval = interval.min(SHORT);
            }
            next.next_check = host
                .monotonic
                .checked_add(interval)
                .ok_or(ClockError::Range)?;
        }
        Ok(Some(ClockUpdate {
            clock_identity: self.identity.clone(),
            generation: original.generation,
            state: next,
            change,
            prior,
        }))
    }
    /// Admit the exact original proposal before irreversible return publication.
    /// The clock lock remains held until commit or cancellation.
    ///
    /// # Errors
    /// Returns the unchanged proposal on identity, generation, host or range rejection.
    ///
    /// # Panics
    /// Panics if the original clock lock is poisoned.
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact original proposal without allocation"
    )]
    pub fn admit(&self, update: ClockUpdate) -> Result<ClockCommitGuard<'_>, ClockUpdateRejection> {
        self.admit_with_host(update, observation_host_monotonic)
    }
    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact original proposal without allocation"
    )]
    fn commit_with_host(
        &self,
        update: ClockUpdate,
        host: impl FnOnce() -> Result<i64, ClockError>,
    ) -> Result<(), ClockUpdateRejection> {
        self.admit_with_host(update, host)?.commit();
        Ok(())
    }
    /// Publish after the original monitor cohort has been admitted. A stale
    /// proposal cannot overwrite another scheduler's committed correction.
    ///
    /// # Errors
    /// Returns a typed host, range, or qualification rejection without publication.
    ///
    /// # Panics
    /// Panics if the original clock lock was poisoned by an invariant failure.
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the original scalar proposal without a new allocation"
    )]
    pub fn commit(&self, update: ClockUpdate) -> Result<(), ClockUpdateRejection> {
        self.admit(update)?.commit();
        Ok(())
    }
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the original scalar proposal without a new allocation"
    )]
    fn admit_with_host(
        &self,
        update: ClockUpdate,
        host: impl FnOnce() -> Result<i64, ClockError>,
    ) -> Result<ClockCommitGuard<'_>, ClockUpdateRejection> {
        let state = self.write_state().expect("VM clock lock is not poisoned");
        if !std::sync::Arc::ptr_eq(&self.identity, &update.clock_identity)
            || state.generation != update.generation
        {
            return Err(ClockUpdateRejection {
                reason: ClockError::StaleUpdate,
                update,
            });
        }
        let Some(generation) = state.generation.checked_add(1) else {
            return Err(ClockUpdateRejection {
                reason: ClockError::GenerationExhausted,
                update,
            });
        };
        let host = match host() {
            Ok(host) => host,
            Err(reason) => return Err(ClockUpdateRejection { reason, update }),
        };
        let observed = match observation(&state, host) {
            Ok(observed) => observed,
            Err(reason) => return Err(ClockUpdateRejection { reason, update }),
        };
        // Preparation can span other readers. Start the new correction rate
        // at publication, preserving every already observed monotonic value.
        let next = State {
            generation,
            host_anchor: host,
            mono_anchor: observed.monotonic_ns,
            ..update.state
        };
        Ok(ClockCommitGuard {
            original: state,
            next,
        })
    }
}
fn truncate_microseconds(ns: i64) -> i64 {
    ns / 1000 * 1000
}
fn observation(state: &State, host: i64) -> Result<ClockObservation, ClockError> {
    let delta = host
        .checked_sub(state.host_anchor)
        .ok_or(ClockError::Range)?;
    if delta < 0 {
        return Err(ClockError::MonotonicBackwards);
    }
    let mono = i128::from(state.mono_anchor)
        + i128::from(delta)
        + i128::from(state.drift) * i128::from(delta) / i128::from(SECOND)
        + i128::from(state.error) * i128::from(delta) / 2048;
    let monotonic_ns = i64::try_from(mono).map_err(|_| ClockError::Range)?;
    let system_ns = monotonic_ns
        .checked_add(state.offset)
        .ok_or(ClockError::Range)?;
    Ok(ClockObservation {
        monotonic_ns,
        system_ns,
        offset_ns: state.offset,
    })
}
// Private native sampling peer; normal library builds retain paired reads.
fn observation_host_monotonic() -> Result<i64, ClockError> {
    #[cfg(all(test, unix))]
    {
        if SPLIT_HOST_SAMPLING {
            host_monotonic()
        } else {
            Ok(host_sample()?.monotonic)
        }
    }
    #[cfg(not(all(test, unix)))]
    {
        Ok(host_sample()?.monotonic)
    }
}
#[cfg(all(test, unix))]
fn host_monotonic() -> Result<i64, ClockError> {
    host_clock(rustix::time::ClockId::Monotonic)
}
#[cfg(all(test, unix))]
fn host_system() -> Result<i64, ClockError> {
    host_clock(rustix::time::ClockId::Realtime)
}
#[cfg(all(test, unix))]
fn host_clock(id: rustix::time::ClockId) -> Result<i64, ClockError> {
    let value = rustix::time::clock_gettime(id);
    i64::try_from(i128::from(value.tv_sec) * i128::from(SECOND) + i128::from(value.tv_nsec))
        .map_err(|_| ClockError::Range)
}
#[cfg(all(test, unix))]
fn paired_sources(
    monotonic: impl FnOnce() -> Result<i64, ClockError>,
    system: impl FnOnce() -> Result<i64, ClockError>,
) -> Result<HostSample, ClockError> {
    Ok(HostSample {
        monotonic: monotonic()?,
        system: system()?,
    })
}
#[cfg(all(test, unix))]
fn host_sample() -> Result<HostSample, ClockError> {
    paired_sources(host_monotonic, host_system)
}
#[cfg(all(unix, not(test)))]
fn host_sample() -> Result<HostSample, ClockError> {
    use rustix::time::{ClockId, clock_gettime};
    let mono = clock_gettime(ClockId::Monotonic);
    let sys = clock_gettime(ClockId::Realtime);
    let ns = |value: rustix::time::Timespec| {
        i64::try_from(i128::from(value.tv_sec) * i128::from(SECOND) + i128::from(value.tv_nsec))
            .map_err(|_| ClockError::Range)
    };
    Ok(HostSample {
        monotonic: ns(mono)?,
        system: ns(sys)?,
    })
}
#[cfg(unix)]
fn host_time_source(monotonic: bool) -> Result<HostTimeSource, ClockError> {
    use rustix::time::{ClockId, clock_getres};
    let id = if monotonic {
        ClockId::Monotonic
    } else {
        ClockId::Realtime
    };
    let resolution = clock_getres(id);
    let ns = i128::from(resolution.tv_sec) * i128::from(SECOND) + i128::from(resolution.tv_nsec);
    if ns <= 0 {
        return Err(ClockError::InvalidResolution);
    }
    let frequency =
        u64::try_from((i128::from(SECOND) / ns).max(1)).map_err(|_| ClockError::Range)?;
    #[cfg(test)]
    let time_ns = if SPLIT_HOST_SAMPLING {
        if monotonic {
            host_monotonic()?
        } else {
            host_system()?
        }
    } else {
        let sample = host_sample()?;
        if monotonic {
            sample.monotonic
        } else {
            sample.system
        }
    };
    #[cfg(not(test))]
    let time_ns = {
        let sample = host_sample()?;
        if monotonic {
            sample.monotonic
        } else {
            sample.system
        }
    };
    Ok(HostTimeSource {
        function: "clock_gettime",
        clock_id: Some(if monotonic {
            "CLOCK_MONOTONIC"
        } else {
            "CLOCK_REALTIME"
        }),
        resolution: frequency,
        used_resolution: monotonic.then_some(frequency),
        time_ns,
    })
}
#[cfg(windows)]
fn host_time_source(monotonic: bool) -> Result<HostTimeSource, ClockError> {
    windows_host::source_info(monotonic)
}
#[cfg(not(any(unix, windows)))]
fn host_time_source(_monotonic: bool) -> Result<HostTimeSource, ClockError> {
    Err(ClockError::UnsupportedPlatform)
}

#[cfg(unix)]
fn host_resolution() -> Result<i64, ClockError> {
    use rustix::time::{ClockId, clock_getres};
    let ns = |value: rustix::time::Timespec| {
        i64::try_from(i128::from(value.tv_sec) * i128::from(SECOND) + i128::from(value.tv_nsec))
            .map_err(|_| ClockError::Range)
    };
    Ok(ns(clock_getres(ClockId::Monotonic))?.max(ns(clock_getres(ClockId::Realtime))?))
}
#[cfg(windows)]
#[path = "windows_clock.rs"]
mod windows_host;

#[cfg(windows)]
fn host_sample() -> Result<HostSample, ClockError> {
    windows_host::sample()
}
#[cfg(windows)]
fn host_resolution() -> Result<i64, ClockError> {
    windows_host::resolution()
}

#[cfg(not(any(unix, windows)))]
fn host_sample() -> Result<HostSample, ClockError> {
    Err(ClockError::UnsupportedPlatform)
}
#[cfg(not(any(unix, windows)))]
fn host_resolution() -> Result<i64, ClockError> {
    Err(ClockError::UnsupportedPlatform)
}

#[cfg(test)]
#[path = "clock_perf.rs"]
mod perf;

#[cfg(test)]
#[path = "clock_writer_perf.rs"]
mod writer_perf;

#[cfg(test)]
mod tests {
    #[test]
    fn legacy_timestamp_sequences_are_vm_owned_and_do_not_wrap() {
        let host = HostSample {
            monotonic: 0,
            system: SECOND,
        };
        let first = VmClock::from_sample(TimeWarpMode::Multi, host, 1).expect("first clock");
        let second = VmClock::from_sample(TimeWarpMode::Multi, host, 1).expect("second clock");
        assert_eq!(first.reserve_legacy_timestamp_us(100), Ok(100));
        assert_eq!(first.reserve_legacy_timestamp_us(100), Ok(101));
        assert_eq!(second.reserve_legacy_timestamp_us(100), Ok(100));
        assert_eq!(first.reserve_legacy_timestamp_us(50), Ok(102));
        assert_eq!(first.reserve_legacy_timestamp_us(i64::MAX), Ok(i64::MAX));
        assert_eq!(
            first.reserve_legacy_timestamp_us(i64::MAX),
            Err(ClockError::Range)
        );
    }

    use super::*;
    fn clock(mode: TimeWarpMode) -> VmClock {
        VmClock::from_sample(
            mode,
            HostSample {
                monotonic: 0,
                system: 100 * SECOND,
            },
            1,
        )
        .unwrap()
    }
    fn commit(clock: &VmClock, update: ClockUpdate) {
        let host = update.state.host_anchor;
        assert!(clock.commit_with_host(update, || Ok(host)).is_ok());
    }
    #[test]
    fn admitted_update_cancellation_preserves_original_clock() {
        let clock = clock(TimeWarpMode::Multi);
        let host = HostSample {
            monotonic: 2 * SECOND,
            system: 103 * SECOND,
        };
        let before = clock.observe_at(host.monotonic).unwrap();
        let update = clock.prepare_at(host, false).unwrap().unwrap();
        let guard = clock
            .admit_with_host(update, || Ok(host.monotonic))
            .unwrap();
        drop(guard);
        assert_eq!(clock.observe_at(host.monotonic).unwrap(), before);
    }
    #[test]
    fn drift_initialization_qualifies_frequency_and_excludes_wall_steps() {
        let mut window = DriftWindow::new(
            HostSample {
                monotonic: 0,
                system: 100 * SECOND,
            },
            1,
        );
        let (drift, changed) = window
            .update(
                HostSample {
                    monotonic: 2 * SECOND,
                    system: 102 * SECOND + 200_000,
                },
                0,
            )
            .unwrap();
        assert_eq!(drift, 100_000);
        assert!(changed);
        let (after_step, changed) = window
            .update(
                HostSample {
                    monotonic: 17 * SECOND,
                    system: 118 * SECOND,
                },
                drift,
            )
            .unwrap();
        assert_eq!(after_step, drift);
        assert!(changed);
        assert_eq!(window.dirty, window.count as i32);
    }
    #[test]
    fn multi_change_is_unpublished_until_original_candidate_commits() {
        let clock = clock(TimeWarpMode::Multi);
        let host = HostSample {
            monotonic: 2 * SECOND,
            system: 107 * SECOND,
        };
        let update = clock.prepare_at(host, false).unwrap().unwrap();
        let change = update.offset_change().unwrap();
        assert_eq!(change.previous_ns, 100 * SECOND);
        assert_eq!(change.current_ns, 105 * SECOND);
        assert_eq!(
            clock.observe_at(2 * SECOND).unwrap().system_ns,
            102 * SECOND
        );
        let stale = clock.prepare_at(host, false).unwrap().unwrap();
        commit(&clock, update);
        assert_eq!(
            clock.observe_at(2 * SECOND).unwrap().system_ns,
            107 * SECOND
        );
        let rejected = clock.commit(stale).err().unwrap();
        assert_eq!(rejected.reason, ClockError::StaleUpdate);
        assert_eq!(rejected.update.offset_change(), Some(change));
    }
    #[test]
    fn no_warp_slews_without_changing_offset_or_reversing_monotonic_time() {
        let clock = clock(TimeWarpMode::No);
        let update = clock
            .prepare_at(
                HostSample {
                    monotonic: 2 * SECOND,
                    system: 97 * SECOND,
                },
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(update.offset_change(), None);
        commit(&clock, update);
        let later = clock.observe_at(3 * SECOND).unwrap();
        assert_eq!(later.monotonic_ns, 3 * SECOND - 20 * SECOND / 2048);
        assert_eq!(later.system_ns, later.monotonic_ns + later.offset_ns);
        assert_eq!(later.offset_ns, 100 * SECOND);
    }
    #[test]
    fn single_shadow_is_private_and_finalization_reports_previous_state() {
        let clock = clock(TimeWarpMode::Single);
        let host = HostSample {
            monotonic: 2 * SECOND,
            system: 107 * SECOND,
        };
        let update = clock.prepare_at(host, false).unwrap().unwrap();
        assert_eq!(update.offset_change(), None);
        commit(&clock, update);
        assert_eq!(
            clock.observe_at(2 * SECOND).unwrap().system_ns,
            102 * SECOND
        );
        let finalize = clock.prepare_at(host, true).unwrap().unwrap();
        assert_eq!(
            finalize.prior_offset_state(),
            Some(TimeOffsetState::Preliminary)
        );
        assert_eq!(finalize.offset_change().unwrap().current_ns, 105 * SECOND);
        commit(&clock, finalize);
        assert_eq!(
            clock
                .prepare_at(host, true)
                .unwrap()
                .unwrap()
                .prior_offset_state(),
            Some(TimeOffsetState::Final)
        );
    }
    #[test]
    fn foreign_candidate_and_exhausted_generation_preserve_original_state() {
        let first = clock(TimeWarpMode::Multi);
        let second = clock(TimeWarpMode::Multi);
        let host = HostSample {
            monotonic: 2 * SECOND,
            system: 107 * SECOND,
        };
        let update = first.prepare_at(host, false).unwrap().unwrap();
        assert_eq!(
            second.commit(update).err().unwrap().reason,
            ClockError::StaleUpdate
        );
        first.write_state().unwrap().generation = u64::MAX;
        let update = first.prepare_at(host, false).unwrap().unwrap();
        let rejected = first.commit(update).err().unwrap();
        assert_eq!(rejected.reason, ClockError::GenerationExhausted);
        assert_eq!(
            first.observe_at(2 * SECOND).unwrap().offset_ns,
            100 * SECOND
        );
        assert!(rejected.update.offset_change().is_some());
    }
}
