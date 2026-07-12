//! `pool_manager` -- the Tokenboard demo's native gen_server (v0.8 E5,
//! acceptance element 2).
//!
//! ## What this is
//!
//! A Rust service that runs as an ordinary process in the DREAM daemon,
//! supervised from the **Elixir** supervision tree, and called from LiveView
//! with a plain `GenServer.call`. The Elixir side never learns it is talking to
//! Rust -- that is the whole point, and it is the design law
//! (`docs/rust-interop/README.md`: "an Elixir `GenServer.call` cannot tell the
//! target is Rust").
//!
//! The child spec is an ordinary MFA (`docs/rust-interop/05-lifecycle.md`):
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
//! ## Why it admits documents rather than just reporting numbers
//!
//! A service the dashboard only *reads* is decorative: delete it and the demo
//! still works, minus a panel. This one is an **admission gate**. The LiveView
//! must get a [`PoolReply::Reserved`] before it starts a tokenization job, and
//! the manager answers [`PoolReply::AtCapacity`] once `capacity` slots are
//! taken. So the Elixir side's control flow is decided by Rust: with the
//! service absent or refusing, no job starts. That is what makes element 2
//! load-bearing rather than a readout.
//!
//! The capacity itself arrives as the **init argument from the Elixir child
//! spec** (the `2` above), which is the second load-bearing thread: a value
//! written in Elixir configuration reaches a Rust `init` through the same
//! `start_link` contract OTP uses.
//!
//! ## The restart witness
//!
//! [`INCARNATIONS`] is a process-global counter bumped inside [`PoolManager::init`].
//! Every start of the service -- the first one, and every supervisor restart --
//! increments it, and the value is reported in [`PoolReply::Stats`]. A restart
//! is therefore provable from the outside without trusting pid identity alone:
//! the incarnation going 1 -> 2 means `init` RAN AGAIN, i.e. the supervisor
//! stood a genuinely fresh Rust service back up. A test that only compared pids
//! could not tell a restart from a re-registration.
//!
//! ## Typed, not term-bashing (C2b)
//!
//! The callbacks speak [`PoolCall`] / [`PoolReply`] through the codec, so there
//! is no `erly_etf::Term` matching in the bodies. The derived wire shapes are
//! the ones a hand-written Erlang clause would read: a unit variant is a bare
//! atom (`:stats`), a tuple variant is a tagged tuple (`{:reserve, Bytes}`).

use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_host_runtime::{CastReply, ForeignReply, InfoReply, TypedCallReply, TypedGenServer};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, TermRef};
use erly_etf::Term as EtfTerm;

/// How many times a `pool_manager` has run [`PoolManager::init`] in this VM.
///
/// The restart witness (see the module docs). Process-global on purpose: it has
/// to OUTLIVE the service to say anything about the service being restarted.
static INCARNATIONS: AtomicI64 = AtomicI64::new(0);

/// Concurrent tokenization jobs admitted when the child spec names no capacity.
pub const DEFAULT_CAPACITY: i64 = 2;

/// Milliseconds of silence after which the service's receive-timeout fires --
/// the `{noreply, State, Timeout}` half of acceptance element 5.
///
/// Armed from `handle_info` (and from an admitted `Reserve`), so a reaped slot
/// is followed by an idle beat the acceptance test can observe. Short because
/// the demo is watching it: OTP semantics cancel the receive-timeout on ANY
/// other message, so a value long enough to be "production sensible" would be
/// cancelled by the dashboard's own polling before it ever fired.
pub const IDLE_TIMEOUT_MS: u64 = 100;

/// The request protocol, one definition for every caller (C2b).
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
    /// `:timers` -- read the TIMER counters (acceptance element 5): how many
    /// slots a Rust-armed reap timer reclaimed, and how many receive-timeouts
    /// the erly-core `{noreply, State, Timeout}` sugar fired.
    Timers,
}

/// The reply protocol. Encoded back through the envelope by the typed layer.
#[derive(Encode, Decode, Clone)]
pub enum PoolReply {
    /// `{:reserved, slots_in_use}` -- admitted; the job may start.
    Reserved(i64),
    /// `:at_capacity` -- refused. The LiveView must NOT start the job.
    AtCapacity,
    /// `{:released, slots_in_use}` -- the slot is back.
    Released(i64),
    /// `{:stats, in_use, capacity, jobs_admitted, incarnation}`.
    Stats(i64, i64, i64, i64),
    /// `{:timers, reaped, idle_timeouts}` -- element 5's proof that BOTH timers
    /// FIRED: `reaped` counts slots reclaimed by a Rust `Env`-armed `send_after`
    /// (`ExTokenize.arm_reap/2`), `idle_timeouts` counts erly-core
    /// receive-timeouts (`{noreply, State, Timeout}`). A number that only proved
    /// a timer was ARMED would prove nothing; these only move when a timer fires.
    Timers(i64, i64),
}

/// The cast protocol: `:reset` zeroes the counters (not the incarnation --
/// that one is a fact about the VM's history, not the service's state).
#[derive(Encode, Decode, Clone)]
pub enum PoolCast {
    /// Zero `in_use` and `jobs_admitted`.
    Reset,
}

/// The info protocol: the plain messages the service expects in its mailbox.
///
/// Both timer arms of acceptance element 5 land HERE, which is the point --
/// a fired timer is an ordinary message, whichever side armed it.
#[derive(Encode, Decode, Clone)]
pub enum PoolInfo {
    /// A liveness poke; ignored.
    Ping,
    /// `:reap` -- a RUST-armed `send_after` fired (`ExTokenize.arm_reap/2`).
    /// Reclaim the leaked admission slot.
    Reap,
    /// `timeout` -- the erly-core receive-timeout fired: no message reached the
    /// service for [`IDLE_TIMEOUT_MS`] after it armed `{noreply, State, Timeout}`.
    /// The atom is synthesised by the gen_server home, exactly as OTP's
    /// `gen_server` does, so this variant is decoded from the SAME wire an
    /// Elixir `handle_info(:timeout, state)` clause matches.
    Timeout,
}

/// The service state.
pub struct PoolState {
    /// Admission slots, from the Elixir child spec's init argument.
    capacity: i64,
    /// Slots currently taken.
    in_use: i64,
    /// Documents admitted since this incarnation started.
    jobs_admitted: i64,
    /// Which start of the service this is (see [`INCARNATIONS`]).
    incarnation: i64,
    /// Slots reclaimed by a Rust-armed reap timer (element 5, direction 1).
    reaped: i64,
    /// Receive-timeouts fired by the `{noreply, State, Timeout}` sugar
    /// (element 5, direction 2).
    idle_timeouts: i64,
}

/// The Tokenboard pool manager.
pub struct PoolManager;

impl TypedGenServer for PoolManager {
    type State = PoolState;
    type Call = PoolCall;
    type Cast = PoolCast;
    type Info = PoolInfo;

    /// `args` is whatever the Elixir child spec passed as `spawn_native`'s init
    /// argument. An integer names the capacity; anything else takes the default
    /// -- an `init` that crashed on a surprising arg would just make the demo's
    /// supervisor thrash, and the honest OTP behaviour for a missing option is a
    /// default, not a crash.
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let capacity = match args {
            EtfTerm::SmallInteger(n) => i64::from(n),
            EtfTerm::Integer(n) => i64::from(n),
            _ => DEFAULT_CAPACITY,
        };

        // The restart witness: bump BEFORE handing back the state, so the very
        // first start is incarnation 1.
        let incarnation = INCARNATIONS.fetch_add(1, Ordering::Relaxed) + 1;

        Ok(PoolState {
            capacity: capacity.max(1),
            in_use: 0,
            jobs_admitted: 0,
            incarnation,
            reaped: 0,
            idle_timeouts: 0,
        })
    }

    fn handle_call(
        state: Self::State,
        request: PoolCall,
    ) -> TypedCallReply<PoolReply, Self::State> {
        match request {
            // The admission gate. A refusal is a REPLY, not an exception: the
            // caller is not wrong to ask, and OTP services answer "no" rather
            // than killing their caller for asking at a busy moment.
            PoolCall::Reserve(_bytes) if state.in_use >= state.capacity => TypedCallReply::Reply {
                reply: PoolReply::AtCapacity,
                state,
            },
            // An admitted document arms the service's receive-timeout: OTP's
            // `{reply, R, S, Timeout}`. A slot is out in the world now, so the
            // service wants to notice if the world goes quiet.
            PoolCall::Reserve(_bytes) => {
                let state = PoolState {
                    in_use: state.in_use + 1,
                    jobs_admitted: state.jobs_admitted + 1,
                    ..state
                };
                TypedCallReply::ReplyTimeout {
                    reply: PoolReply::Reserved(state.in_use),
                    state,
                    after_ms: IDLE_TIMEOUT_MS,
                }
            }
            PoolCall::Release => {
                let state = PoolState {
                    in_use: (state.in_use - 1).max(0),
                    ..state
                };
                TypedCallReply::Reply {
                    reply: PoolReply::Released(state.in_use),
                    state,
                }
            }
            PoolCall::Stats => TypedCallReply::Reply {
                reply: PoolReply::Stats(
                    state.in_use,
                    state.capacity,
                    state.jobs_admitted,
                    state.incarnation,
                ),
                state,
            },
            PoolCall::Timers => TypedCallReply::Reply {
                reply: PoolReply::Timers(state.reaped, state.idle_timeouts),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, msg: PoolCast) -> CastReply<Self::State> {
        let PoolCast::Reset = msg;
        CastReply::Continue {
            state: PoolState {
                in_use: 0,
                jobs_admitted: 0,
                ..state
            },
        }
    }

    /// Both arms of acceptance element 5 arrive here as ordinary messages.
    fn handle_info(state: Self::State, msg: PoolInfo) -> InfoReply<Self::State> {
        match msg {
            PoolInfo::Ping => InfoReply::Continue { state },

            // Direction 1: a RUST-armed `Env::send_after` fired. Take the leaked
            // slot back, and arm the receive-timeout on the way out --
            // `InfoReply::ContinueTimeout` IS OTP's `{noreply, State, Timeout}`.
            PoolInfo::Reap => InfoReply::ContinueTimeout {
                state: PoolState {
                    in_use: (state.in_use - 1).max(0),
                    reaped: state.reaped + 1,
                    ..state
                },
                after_ms: IDLE_TIMEOUT_MS,
            },

            // Direction 2: the receive-timeout fired. Count it and do NOT re-arm
            // -- a self-rearming timeout would leave a 10 Hz heartbeat running in
            // the daemon forever, which is not what the demo is showing.
            PoolInfo::Timeout => InfoReply::Continue {
                state: PoolState {
                    idle_timeouts: state.idle_timeouts + 1,
                    ..state
                },
            },
        }
    }

    /// The open world. A supervised service must not die because something
    /// unexpected reached its mailbox, so absorb and continue -- BEAM-faithful,
    /// and the same choice a `handle_info(_, state) -> {noreply, state}` catch-all
    /// makes in Elixir.
    fn handle_foreign(state: Self::State, _term: TermRef<'_>) -> ForeignReply<Self::State> {
        ForeignReply::Continue { state }
    }
}

// The one line that makes the service spawnable from BEAM. Collected at link
// time -- no first-party VM source names `PoolManager`.
dreamvm_host_runtime::register_native_typed_gen_server!(pool_manager, PoolManager);

#[cfg(test)]
mod tests {
    use super::*;

    /// The admission gate is what makes element 2 load-bearing: the LiveView's
    /// control flow depends on this answer, so a capacity of 2 must actually
    /// refuse the third document.
    #[test]
    fn the_third_document_is_refused_at_a_capacity_of_two() {
        let state = PoolManager::init(EtfTerm::SmallInteger(2)).expect("init");
        assert_eq!(state.capacity, 2, "capacity comes from the init argument");

        let state = match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(n),
                state,
                ..
            } => {
                assert_eq!(n, 1);
                state
            }
            _ => panic!("the first document must be admitted"),
        };

        let state = match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(n),
                state,
                ..
            } => {
                assert_eq!(n, 2);
                state
            }
            _ => panic!("the second document must be admitted"),
        };

        match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            TypedCallReply::Reply {
                reply: PoolReply::AtCapacity,
                ..
            } => {}
            _ => panic!("the third document must be REFUSED -- the gate is the seam"),
        }
    }

    /// Releasing a slot re-opens the gate.
    #[test]
    fn releasing_a_slot_admits_the_next_document() {
        let state = PoolManager::init(EtfTerm::SmallInteger(1)).expect("init");
        let state = match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout { state, .. } => state,
            _ => unreachable!(),
        };
        let state = match PoolManager::handle_call(state, PoolCall::Release) {
            TypedCallReply::Reply {
                reply: PoolReply::Released(n),
                state,
            } => {
                assert_eq!(n, 0, "the slot came back");
                state
            }
            _ => panic!("release must answer"),
        };
        match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(_),
                ..
            } => {}
            _ => panic!("a freed slot must admit the next document"),
        }
    }

    /// Every `init` is a new incarnation -- which is what a supervisor restart
    /// produces, and what the acceptance test reads to prove the restart was
    /// real rather than a re-registration of the same process.
    #[test]
    fn each_init_reports_a_fresh_incarnation() {
        let first = PoolManager::init(EtfTerm::Nil).expect("init");
        let second = PoolManager::init(EtfTerm::Nil).expect("init");
        assert!(
            second.incarnation > first.incarnation,
            "a restart must be observable: {} then {}",
            first.incarnation,
            second.incarnation
        );
        assert_eq!(
            first.capacity, DEFAULT_CAPACITY,
            "a child spec with no capacity argument takes the default"
        );
    }

    /// A capacity of zero would wedge the demo (nothing could ever be admitted),
    /// so `init` floors it at one rather than trusting the child spec blindly.
    #[test]
    fn a_zero_capacity_child_spec_is_floored_at_one() {
        let state = PoolManager::init(EtfTerm::SmallInteger(0)).expect("init");
        assert_eq!(state.capacity, 1);
    }

    /// Element 5, direction 1: the RUST-armed reap timer's message reclaims the
    /// leaked slot -- and arms the receive-timeout on its way out, which is the
    /// `{noreply, State, Timeout}` sugar the element's other half is.
    #[test]
    fn a_reap_reclaims_the_leaked_slot_and_arms_the_receive_timeout() {
        let state = PoolManager::init(EtfTerm::SmallInteger(1)).expect("init");
        let state = match PoolManager::handle_call(state, PoolCall::Reserve(1)) {
            // An admitted document arms the timeout: `{reply, R, S, Timeout}`.
            TypedCallReply::ReplyTimeout {
                reply: PoolReply::Reserved(_),
                state,
                after_ms,
            } => {
                assert_eq!(after_ms, IDLE_TIMEOUT_MS);
                state
            }
            _ => panic!("an admitted reserve must arm the receive-timeout"),
        };
        assert_eq!(state.in_use, 1, "the slot is out in the world");

        match PoolManager::handle_info(state, PoolInfo::Reap) {
            InfoReply::ContinueTimeout { state, after_ms } => {
                assert_eq!(state.in_use, 0, "the reap timer took the slot back");
                assert_eq!(state.reaped, 1);
                assert_eq!(after_ms, IDLE_TIMEOUT_MS);
            }
            _ => panic!("a reap must reclaim the slot and re-arm the timeout"),
        }
    }

    /// Element 5, direction 2: the synthesised `timeout` message is counted, and
    /// the loop STOPS -- a re-arming timeout would leave a heartbeat running in
    /// the daemon forever.
    #[test]
    fn a_fired_receive_timeout_is_counted_and_does_not_re_arm() {
        let state = PoolManager::init(EtfTerm::Nil).expect("init");
        match PoolManager::handle_info(state, PoolInfo::Timeout) {
            InfoReply::Continue { state } => {
                assert_eq!(state.idle_timeouts, 1);
                match PoolManager::handle_call(state, PoolCall::Timers) {
                    TypedCallReply::Reply {
                        reply: PoolReply::Timers(reaped, idle),
                        ..
                    } => {
                        assert_eq!((reaped, idle), (0, 1), "counters report what FIRED");
                    }
                    _ => panic!("`:timers` must answer"),
                }
            }
            _ => panic!("a fired receive-timeout must not re-arm"),
        }
    }
}
