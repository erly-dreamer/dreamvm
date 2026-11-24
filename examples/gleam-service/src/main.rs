//! A Gleam caller starts and stops an OTP-supervised Rust service.
use dreamvm_native::embed::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};
use dreamvm_native::prelude::*;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

static DROPS: AtomicUsize = AtomicUsize::new(0);
static TERMINATIONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Decode)]
#[term(tuple)]
struct Init {
    initial: i64,
}

#[derive(Decode, Encode, Request)]
#[reply(Snapshot)]
enum CounterCall {
    Add(i64),
}

#[derive(Decode, Encode)]
enum Snapshot {
    Snapshot(Pid, i64),
}

struct Counter {
    owner: Pid,
    count: i64,
}
impl Drop for Counter {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = NoMessage;
    type Info = NoMessage;
    // Trap exits, as a gen_server that wants `terminate` on its supervisor's
    // `shutdown` sets `process_flag(trap_exit, true)` in `init`.
    fn trap_exit() -> bool {
        true
    }
    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        assert_eq!(self.owner, context.self_pid());
        TERMINATIONS.fetch_add(1, Ordering::SeqCst);
    }
}
impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        request: CounterCall,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Snapshot, Self> {
        assert_eq!(self.owner, context.self_pid());
        assert_eq!(context.resource_owner().pid().raw(), context.raw_pid());
        let CounterCall::Add(amount) = request;
        self.count += amount;
        TypedCallReply::Reply(Snapshot::Snapshot(self.owner.clone(), self.count))
    }
}
fn counter(init: &Init) -> ServiceSpec {
    let count = init.initial;
    ServiceSpec::typed_async(move |context| {
        Box::pin(async move {
            Counter {
                owner: context.self_pid().clone(),
                count,
            }
        })
    })
}
dreamvm_native::register_service!("gleam_counter_factory", counter);

#[cfg(test)]
fn panicking_constructor(_: &Atom) -> ServiceSpec {
    panic!("constructor_refused")
}
#[cfg(test)]
dreamvm_native::register_service!("gleam_counter_panics", panicking_constructor);

#[cfg(test)]
fn check_start_errors(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
    let error: (Atom, Atom) = node.eval_blocking(
        "dreamvm",
        "spawn_native",
        &[
            atom("gleam_counter_factory"),
            atom("bad_init"),
            atom("rejected_counter"),
        ],
        Duration::from_secs(5),
    )?;
    assert_eq!(error, (atom("error"), atom("badarg")));
    let error: (Atom, (Atom, Bytes)) = node.eval_blocking(
        "dreamvm",
        "spawn_native",
        &[
            atom("gleam_counter_panics"),
            atom("init"),
            atom("rejected_counter"),
        ],
        Duration::from_secs(5),
    )?;
    assert_eq!(error.0, atom("error"));
    assert_eq!((error.1).0, atom("rust_panic"));
    assert_eq!(&(error.1).1[..], b"constructor_refused");
    let owner: Atom = node.eval_blocking(
        "erlang",
        "whereis",
        &[atom("rejected_counter")],
        Duration::from_secs(5),
    )?;
    assert_eq!(owner, atom("undefined"));
    Ok(())
}

fn run(otp: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let applications = ApplicationBundle::new([
        EmbeddedApplication::from_zip_bytes(
            "gleam_counter",
            "0.1.0",
            include_bytes!(concat!(env!("OUT_DIR"), "/gleam_counter.zip")).as_slice(),
        )?,
        EmbeddedApplication::from_zip_bytes(
            "gleam_service",
            "0.1.0",
            include_bytes!(concat!(env!("OUT_DIR"), "/gleam_service.zip")).as_slice(),
        )?,
    ])?;
    let vm = Vm::start_blocking(
        VmConfig::new()
            .runtime_bundle(RuntimeBundle::minimal(applications))
            .library_dir(otp.join("lib"))
            .start_application("stdlib"),
    )?;
    let node = vm.node().clone();
    #[cfg(test)]
    check_start_errors(&node)?;
    let result: (bool, i64, i64, bool) = node.eval_blocking(
        "gleam_service",
        "run",
        &[] as &[i64],
        Duration::from_secs(10),
    )?;
    assert_eq!(result, (true, 5, 12, true));
    // Keep the VM and client handle alive while observing application-owned
    // service retirement; whole-VM teardown cannot satisfy these checks.
    assert_eq!(TERMINATIONS.load(Ordering::SeqCst), 1);
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    println!(
        "same service: {}\ncounts: {}, {}\napplication stopped: {}\nRust state drops: 1",
        result.0, result.1, result.2, result.3
    );
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let otp = PathBuf::from(
        std::env::var_os("DREAM_OTP_ROOT")
            .ok_or("set DREAM_OTP_ROOT to the pinned OTP installation")?,
    );
    run(otp)
}

#[cfg(test)]
mod tests {
    #[test]
    fn gleam_application_owns_its_rust_service_and_start_errors() {
        let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
        super::run(otp.root().to_path_buf()).unwrap();
    }
}
