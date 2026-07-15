//! Tokenboard's Rust pool manager.
//!
//! The service runs as an ordinary DREAM process. An Elixir supervisor starts
//! it, and LiveView calls it through `GenServer.call`. The child spec is an
//! ordinary MFA:
//!
//! ```elixir
//! %{id: :pool_manager,
//!   start: {:dreamvm, :spawn_native, [:pool_manager, 2, :pool_manager]},
//!   restart: :permanent}
//! ```
//!
//! `dreamvm:spawn_native/3` is `start_link`-shaped, so the supervisor links to
//! the service, restarts it on crash, and counts it against its intensity limit
//! exactly as it would a `GenServer` written in Elixir.
//!
//! ## Admission and restart behavior
//!
//! LiveView must receive [`PoolReply::Reserved`] before it starts a tokenization job, and
//! the manager answers [`PoolReply::AtCapacity`] once `capacity` slots are
//! taken. The capacity arrives as the init argument from the Elixir child spec.
//!
//! A VM-owned incarnation counter is bumped during initialization. Every start
//! of the service -- the first one, and every supervisor restart -- increments
//! it, and [`PoolReply::Stats`] reports the value. This lets callers distinguish
//! a fresh service from simple name re-registration. A second `Dream` in the
//! same host gets its own sequence.
//!
//! ## Message types
//!
//! The callbacks speak [`PoolCall`] / [`PoolReply`] through the codec, so there
//! is no raw term matching in the bodies. The derived wire shapes are
//! the ones a hand-written Erlang clause would read: a unit variant is a bare
//! atom (`:stats`), a tuple variant is a tagged tuple (`{:reserve, Bytes}`).

use std::sync::Arc;

use dreamvm_host_runtime::{HandleCall, TypedAction, TypedCallReply, TypedGenServer};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, TermRef};
use erly_etf::Term as EtfTerm;

/// Concurrent tokenization jobs admitted when the child spec names no capacity.
pub const DEFAULT_CAPACITY: i64 = 2;

/// Milliseconds of silence after which the service's receive timeout fires.
///
/// It is intentionally short so the example can display it. OTP cancels a
/// receive timeout when any other message arrives, including dashboard polls.
pub const IDLE_TIMEOUT_MS: u64 = 100;

/// Requests accepted by the pool manager.
///
/// Wire shapes, which are what an Elixir caller actually writes:
///
/// - `{:reserve, bytes}` -- ask for an admission slot for a document.
/// - `:release` -- hand a slot back.
/// - `:stats` -- read the counters.
#[derive(Encode, Decode, Request, Clone)]
#[reply(PoolReply)]
pub enum PoolCall {
    /// Admit a document of `bytes` if a slot is free.
    Reserve(i64),
    /// Give a slot back.
    Release,
    /// Read the counters.
    Stats,
    /// `:timers` -- read how many
    /// slots a Rust-armed reap timer reclaimed, and how many receive-timeouts
    /// fired.
    Timers,
}

/// The reply protocol. Encoded back through the envelope by the typed layer.
#[derive(Encode, Decode, Clone)]
pub enum PoolReply {
    /// `{:reserved, slots_in_use}` -- admitted; the job may start.
    Reserved(i64),
    /// `:at_capacity` -- refused. The caller must not start the job.
    AtCapacity,
    /// `{:released, slots_in_use}` -- the slot is back.
    Released(i64),
    /// `{:stats, in_use, capacity, jobs_admitted, incarnation}`.
    Stats(i64, i64, i64, i64),
    /// `{:timers, reaped, idle_timeouts}` -- `reaped` counts slots reclaimed by
    /// a Rust `Env`-armed `send_after` (`ExTokenize.arm_reap/2`), and
    /// `idle_timeouts` counts receive timeouts. Both counters move when the
    /// corresponding timer fires.
    Timers(i64, i64),
}

/// Casts accepted by the pool manager.
#[derive(Encode, Decode, Clone)]
pub enum PoolCast {
    /// Zero `in_use` and `jobs_admitted`.
    Reset,
}

/// The info protocol: the plain messages the service expects in its mailbox.
///
/// A fired timer is an ordinary message, whichever side armed it.
#[derive(Encode, Decode, Clone)]
pub enum PoolInfo {
    /// A liveness poke; ignored.
    Ping,
    /// `:reap` -- a Rust-armed `send_after` fired (`ExTokenize.arm_reap/2`).
    /// Reclaim the leaked admission slot.
    Reap,
    /// `timeout` -- the erly-core receive-timeout fired: no message reached the
    /// service for [`IDLE_TIMEOUT_MS`] after it armed `{noreply, State, Timeout}`.
    /// The atom is synthesised by the gen_server home, exactly as OTP's
    /// `gen_server` does, so this variant is decoded from the same wire an
    /// Elixir `handle_info(:timeout, state)` clause matches.
    Timeout,
}

/// The Tokenboard pool manager.
pub struct PoolManager {
    /// Admission slots, from the Elixir child spec's init argument.
    capacity: i64,
    /// Slots currently taken.
    in_use: i64,
    /// Documents admitted since this incarnation started.
    jobs_admitted: i64,
    /// Which start of the service this is within the owning VM.
    incarnation: i64,
    /// Slots reclaimed by a Rust-armed reap timer.
    reaped: i64,
    /// Receive timeouts fired after the service returns
    /// `{noreply, State, Timeout}`.
    idle_timeouts: i64,
}

impl PoolManager {
    /// `args` is whatever the Elixir child spec passed as `spawn_native`'s init
    /// argument. An integer names the capacity; anything else takes the default
    /// so an omitted option keeps the example's default behavior.
    fn from_beam_args(args: EtfTerm, incarnation: i64) -> Result<Self, EtfTerm> {
        let capacity = match args {
            EtfTerm::SmallInteger(n) => i64::from(n),
            EtfTerm::Integer(n) => i64::from(n),
            _ => DEFAULT_CAPACITY,
        };

        Ok(Self {
            capacity: capacity.max(1),
            in_use: 0,
            jobs_admitted: 0,
            incarnation,
            reaped: 0,
            idle_timeouts: 0,
        })
    }
}

impl TypedGenServer for PoolManager {
    type Calls = PoolCall;
    type Cast = PoolCast;
    type Info = PoolInfo;

    fn handle_cast(&mut self, msg: PoolCast) -> TypedAction {
        let PoolCast::Reset = msg;
        self.in_use = 0;
        self.jobs_admitted = 0;
        TypedAction::Continue
    }

    fn handle_info(&mut self, msg: PoolInfo) -> TypedAction {
        match msg {
            PoolInfo::Ping => TypedAction::Continue,

            // A Rust-armed `Env::send_after` fired. Take the leaked slot back
            // and arm OTP's `{noreply, State, Timeout}` receive timeout.
            PoolInfo::Reap => {
                self.in_use = (self.in_use - 1).max(0);
                self.reaped += 1;
                TypedAction::ContinueTimeout {
                    after_ms: IDLE_TIMEOUT_MS,
                }
            }

            // Count the receive timeout without re-arming it. Re-arming here
            // would leave a 10 Hz heartbeat running while the service is idle.
            PoolInfo::Timeout => {
                self.idle_timeouts += 1;
                TypedAction::Continue
            }
        }
    }

    /// The open world. A supervised service must not die because something
    /// unexpected reached its mailbox, so absorb and continue, as an Elixir
    /// `handle_info(_, state) -> {noreply, state}` catch-all would.
    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<PoolCall> for PoolManager {
    fn handle_call(&mut self, request: PoolCall) -> TypedCallReply<PoolReply> {
        match request {
            // A refusal is a reply, not an exception: the
            // caller is not wrong to ask, and OTP services answer "no" rather
            // than killing their caller for asking at a busy moment.
            PoolCall::Reserve(_bytes) if self.in_use >= self.capacity => {
                TypedCallReply::Reply(PoolReply::AtCapacity)
            }
            // An admitted document arms the service's receive-timeout: OTP's
            // `{reply, R, S, Timeout}`. A slot is out in the world now, so the
            // service wants to notice if the world goes quiet.
            PoolCall::Reserve(_bytes) => {
                self.in_use += 1;
                self.jobs_admitted += 1;
                TypedCallReply::ReplyTimeout {
                    reply: PoolReply::Reserved(self.in_use),
                    after_ms: IDLE_TIMEOUT_MS,
                }
            }
            PoolCall::Release => {
                self.in_use = (self.in_use - 1).max(0);
                TypedCallReply::Reply(PoolReply::Released(self.in_use))
            }
            PoolCall::Stats => TypedCallReply::Reply(PoolReply::Stats(
                self.in_use,
                self.capacity,
                self.jobs_admitted,
                self.incarnation,
            )),
            PoolCall::Timers => {
                TypedCallReply::Reply(PoolReply::Timers(self.reaped, self.idle_timeouts))
            }
        }
    }
}

// Register a VM-aware constructor instead of a process-global one. The
// persistent-term table belongs to the scheduler's Environment and therefore
// survives this child while remaining independent across Dream instances.
inventory::submit! {
    dreamvm_host_runtime::NativeChildType {
        name: "pool_manager",
        factory: |sched, name, init_args, runtime| {
            let table = Arc::clone(&sched.arc_environment().persistent_term_table);
            dreamvm_host_runtime::spawn_registered_typed_gen_server::<PoolManager, _>(
                sched,
                name,
                init_args,
                runtime,
                move |args| {
                    let incarnation =
                        crate::incarnation::next(&table, crate::incarnation::Service::PoolManager);
                    PoolManager::from_beam_args(args, incarnation)
                },
            )
            .map(dreamvm_host_runtime::NativeChildStart::ready)
            .map_err(|error| -> dreamvm_host_runtime::ChildSpawnError {
                format!("pool_manager: typed gen_server start failed: {error}").into()
            })
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(args: EtfTerm) -> PoolManager {
        PoolManager::from_beam_args(args, 1).expect("init")
    }

    #[test]
    fn the_third_document_is_refused_at_a_capacity_of_two() {
        let mut manager = manager(EtfTerm::SmallInteger(2));
        assert_eq!(manager.capacity, 2, "capacity comes from the init argument");

        match manager.handle_call(PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(n),
                ..
            } => {
                assert_eq!(n, 1);
            }
            _ => panic!("the first document must be admitted"),
        }

        match manager.handle_call(PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(n),
                ..
            } => {
                assert_eq!(n, 2);
            }
            _ => panic!("the second document must be admitted"),
        }

        match manager.handle_call(PoolCall::Reserve(1)) {
            TypedCallReply::Reply(PoolReply::AtCapacity) => {}
            _ => panic!("the third document must be refused at capacity"),
        }
    }

    /// Releasing a slot re-opens the gate.
    #[test]
    fn releasing_a_slot_admits_the_next_document() {
        let mut manager = manager(EtfTerm::SmallInteger(1));
        match manager.handle_call(PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout { .. } => {}
            _ => unreachable!(),
        }
        match manager.handle_call(PoolCall::Release) {
            TypedCallReply::Reply(PoolReply::Released(n)) => {
                assert_eq!(n, 0, "the slot came back");
            }
            _ => panic!("release must answer"),
        }
        match manager.handle_call(PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(_),
                ..
            } => {}
            _ => panic!("a freed slot must admit the next document"),
        }
    }

    #[test]
    fn init_reports_the_vm_owned_incarnation() {
        let first = PoolManager::from_beam_args(EtfTerm::Nil, 1).expect("init");
        let second = PoolManager::from_beam_args(EtfTerm::Nil, 2).expect("init");
        assert_eq!((first.incarnation, second.incarnation), (1, 2));
        assert_eq!(
            first.capacity, DEFAULT_CAPACITY,
            "a child spec with no capacity argument takes the default"
        );
    }

    /// A capacity of zero would wedge the demo (nothing could ever be admitted),
    /// so `init` floors it at one rather than trusting the child spec blindly.
    #[test]
    fn a_zero_capacity_child_spec_is_floored_at_one() {
        let state = manager(EtfTerm::SmallInteger(0));
        assert_eq!(state.capacity, 1);
    }

    #[test]
    fn a_reap_reclaims_the_leaked_slot_and_arms_the_receive_timeout() {
        let mut manager = manager(EtfTerm::SmallInteger(1));
        match manager.handle_call(PoolCall::Reserve(1)) {
            // An admitted document arms the timeout: `{reply, R, S, Timeout}`.
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(_),
                after_ms,
            } => {
                assert_eq!(after_ms, IDLE_TIMEOUT_MS);
            }
            _ => panic!("an admitted reserve must arm the receive-timeout"),
        }
        assert_eq!(manager.in_use, 1, "the slot is out in the world");

        match manager.handle_info(PoolInfo::Reap) {
            TypedAction::ContinueTimeout { after_ms } => {
                assert_eq!(manager.in_use, 0, "the reap timer took the slot back");
                assert_eq!(manager.reaped, 1);
                assert_eq!(after_ms, IDLE_TIMEOUT_MS);
            }
            _ => panic!("a reap must reclaim the slot and re-arm the timeout"),
        }
    }

    #[test]
    fn a_fired_receive_timeout_is_counted_and_does_not_re_arm() {
        let mut manager = manager(EtfTerm::Nil);
        match manager.handle_info(PoolInfo::Timeout) {
            TypedAction::Continue => {
                assert_eq!(manager.idle_timeouts, 1);
                match manager.handle_call(PoolCall::Timers) {
                    TypedCallReply::Reply(PoolReply::Timers(reaped, idle)) => {
                        assert_eq!((reaped, idle), (0, 1), "counters report fired timers");
                    }
                    _ => panic!("`:timers` must answer"),
                }
            }
            _ => panic!("a fired receive-timeout must not re-arm"),
        }
    }
}
