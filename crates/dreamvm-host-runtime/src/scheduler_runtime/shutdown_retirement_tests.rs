//! Native-only service retirement uses the real driver and resident owner.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use dreamvm_nif::{Decode, Encode};
use erly_etf::Term;

use super::{SchedulerRuntime, ShutdownOutcome};
use crate::raw_gen_server::{self as raw, GenServer};
use crate::{HandleCall, NoMessage, ServiceContext, ServiceSpec, TypedCallReply, TypedGenServer};

#[derive(Encode, Decode, dreamvm_messaging::Request)]
#[term(tuple)]
#[reply(i64)]
struct Ping;

#[derive(Default)]
struct Retirement {
    released: Mutex<bool>,
    changed: Condvar,
    drops: AtomicUsize,
    terminated: AtomicUsize,
}

struct Release(Arc<Retirement>);

impl Drop for Release {
    fn drop(&mut self) {
        *self.0.released.lock().unwrap() = true;
        self.0.changed.notify_all();
    }
}

struct State(Arc<Retirement>);

impl Drop for State {
    fn drop(&mut self) {
        let mut released = self.0.released.lock().unwrap();
        while !*released {
            released = self.0.changed.wait(released).unwrap();
        }
        self.0.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl TypedGenServer for State {
    type Calls = Ping;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn terminate(self, _: dreamvm_term::OwnedTerm, _: &mut ServiceContext<'_>) {
        self.0.terminated.fetch_add(1, Ordering::SeqCst);
    }
}

impl HandleCall<Ping> for State {
    fn handle_call(&mut self, _: Ping, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        TypedCallReply::Reply(42)
    }
}

// The raw init API receives ETF, so this single test transfers its Rust probe
// through one test-local constructor seat. No live service state is looked up.
static RAW_INIT: Mutex<Option<State>> = Mutex::new(None);

struct Raw;

impl GenServer for Raw {
    type State = State;

    fn init(_: Term) -> Result<State, Term> {
        Ok(RAW_INIT.lock().unwrap().take().unwrap())
    }

    fn handle_call(
        state: State,
        call: raw::Call,
        _: &mut raw::Context<'_>,
    ) -> raw::CallReply<State> {
        call.reply(Term::Integer(42), state)
    }

    fn handle_cast(state: State, _: Term, _: &mut raw::Context<'_>) -> raw::Action<State> {
        raw::Action::Continue { state }
    }

    fn handle_info(state: State, _: Term, _: &mut raw::Context<'_>) -> raw::Action<State> {
        raw::Action::Continue { state }
    }

    fn terminate(_: Term, state: State, _: &mut raw::Context<'_>) {
        state.0.terminated.fetch_add(1, Ordering::SeqCst);
    }
}

fn shutdown_idle_service(raw: bool, blocked: bool) {
    let lent = raw.then(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    });
    let scheduler = dreamvm_sched::Scheduler::new();
    let mut runtime = match &lent {
        Some(lent) => SchedulerRuntime::spawn_with_handle(scheduler, lent.handle().clone()),
        None => SchedulerRuntime::spawn(scheduler),
    }
    .unwrap();
    let retirement = Arc::new(Retirement::default());
    let release = Release(retirement.clone());
    if !blocked {
        *retirement.released.lock().unwrap() = true;
    }
    let spec = if raw {
        *RAW_INIT.lock().unwrap() = Some(State(retirement.clone()));
        ServiceSpec::gen_server::<Raw>(Term::Nil)
    } else {
        ServiceSpec::typed({
            let retirement = retirement.clone();
            move || State(retirement.clone())
        })
    };
    let service = runtime.node().spawn_service_blocking(spec).unwrap();
    assert_eq!(
        service.call_blocking(Ping, Duration::from_secs(5)).unwrap(),
        42
    );
    let outcome = runtime.shutdown_with_timeout(Some(Duration::from_millis(100)));
    let dropped_at_stop = retirement.drops.load(Ordering::SeqCst);
    let terminated_at_stop = retirement.terminated.load(Ordering::SeqCst);
    drop(release);
    assert_eq!(terminated_at_stop, 0, "forced cancellation skips terminate");
    if blocked {
        assert_eq!(outcome, ShutdownOutcome::TimedOut);
        assert_eq!(dropped_at_stop, 0);
    } else {
        assert_eq!(outcome, ShutdownOutcome::Drained);
        assert_eq!(dropped_at_stop, 1);
    }
}

#[test]
fn native_only_typed_owned_and_raw_lent_shutdown_fence_original_driver_retirement() {
    shutdown_idle_service(false, true);
    shutdown_idle_service(false, false);
    shutdown_idle_service(true, true);
    shutdown_idle_service(true, false);
}
