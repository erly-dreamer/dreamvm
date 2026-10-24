//! Calling Erlang and Elixir functions from Rust.
//!
//! Four sections, each printing what it observed: calling library functions
//! nobody wrote for this example, calling a module compiled into the running
//! VM through a typed import, running that same import from the three Rust
//! process homes, and seeing what each failure looks like on the Rust side.
//!
//! OTP and Elixir come from filesystem roots (`DREAM_OTP_ROOT`,
//! `DREAM_ELIXIR_ROOT`), so the example needs no build step of its own.
//!
//! See the example `README.md` and
//! `docs/guides/calling-beam-from-rust.md`.
use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_native::codec::{
    EncodeSource, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
};
use dreamvm_native::imports::{ImportError, beam_module};
use dreamvm_native::prelude::*;
use dreamvm_native::process::{EvalError, Mfa, ProcessSpec};
use dreamvm_native::resources::{Resource, resource};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// How long to wait for one call into the VM. Milliseconds of real work (the
/// first `Orders.total/2` round trip measures 7.8ms); the rest is headroom.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for `Code.compile_string/1`. This one runs the Elixir
/// compiler inside the VM, so it is seconds of real work rather than
/// milliseconds, and it is the deadline worth thinking about.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for a reply handed back from the async process or the
/// scheduler fiber. The call it wraps already has its own deadline; this only
/// bounds the channel receive.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Multiply a deadline by [`timeout_scale`].
fn scaled(base: Duration) -> Duration {
    base.mul_f64(timeout_scale())
}

/// How much slower this build and this machine are than the release build on an
/// idle host that the deadlines above are written for.
///
/// Everything timed here runs BEAM code inside the embedded VM, so an
/// unoptimized build pays for an unoptimized interpreter on all of it. The gap
/// is not subtle: `Code.compile_string/1` costs milliseconds in a release build
/// and measured 9.7s in a debug build against a 10s base, a margin of 1.03x.
/// That is a coin flip against host load, and a busy machine turns it into a
/// certainty. The call deadlines are never the ones that fire; the round trip
/// they guard has three orders of magnitude of headroom.
///
/// So the default scale tracks the build, which is knowable here, and
/// `DREAM_EXAMPLE_TIMEOUT_SCALE` (a positive multiplier) covers the load, which
/// is not. Raise it on a loaded CI host or a slow machine rather than editing
/// the constants, so the numbers above keep describing the work instead of the
/// worst environment anyone has run this in.
fn timeout_scale() -> f64 {
    std::env::var("DREAM_EXAMPLE_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 6.0 } else { 1.0 })
}

/// Compiled into the running VM by section 2. A real application ships
/// already-compiled `.beam` files; this example compiles from source so it
/// stays self-contained.
const ORDERS_MODULE: &str = r#"
defmodule CallingBeam.Orders do
  def total(subtotal, credits) do
    {:total, subtotal - credits}
  end

  def boom(reason) do
    raise ArgumentError, message: reason
  end

  def opaque do
    Map.put(
      Map.new(1..40, fn key -> {key, :binary.copy(<<key>>, 2048)} end),
      :predicate,
      fn value -> is_atom(value) end
    )
  end
end
"#;

/// The Elixir tuple `{:total, cents}`. A derived struct names the tag with its
/// own type name, so no term unpacking appears in the call sites below.
#[derive(Clone, Copy, Debug, Decode, Encode, Eq, PartialEq)]
#[term(tuple)]
struct Total {
    cents: i64,
}

#[resource(name = "calling_beam_session")]
struct Session(usize);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(RetainedReply)]
struct RetainPayload {
    payload: OwnedTerm,
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct RetainedReply {
    session: Resource<Session>,
    payload: OwnedTerm,
}

/// Body-less signatures become typed Rust functions. The module attribute
/// names the BEAM module; each Rust name and its parameter count decide the
/// target function and arity.
#[beam_module("Elixir.CallingBeam.Orders")]
mod orders {
    /// `Elixir.CallingBeam.Orders:total/2`.
    #[import]
    pub fn total(subtotal: i64, credits: i64) -> super::Total;

    /// `Elixir.CallingBeam.Orders:boom/1`. Always raises.
    #[import]
    pub fn boom(reason: String) -> i64;
}

fn required_root(variable: &str) -> Result<PathBuf, io::Error> {
    std::env::var_os(variable).map(PathBuf::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{variable} is not set; point it at the matching installation root (for this checkout, `mise where erlang` or `mise where elixir`)"
            ),
        )
    })
}

/// A VM that can run Erlang and Elixir code.
///
/// `VmConfig::new()` alone has an empty BEAM code path: it can execute
/// bytecode but has no modules to execute. The library directories are what
/// make `lists`, `Elixir.String`, and the rest reachable.
fn vm_config() -> Result<VmConfig, Error> {
    let otp_root = required_root("DREAM_OTP_ROOT")?;
    let elixir_root = required_root("DREAM_ELIXIR_ROOT")?;

    Ok(VmConfig::new()
        .library_dirs([otp_root.join("lib"), elixir_root.join("lib")])
        .start_application("elixir"))
}

/// Section 1: call functions that already exist in the runtime.
///
/// A BEAM module name is just an atom. Erlang and Gleam modules use their
/// lowercase name; Elixir modules carry the `Elixir.` prefix the Elixir
/// compiler gives them.
///
/// Targets may be BEAM bytecode or VM-provided built-ins. Both use ordinary
/// BEAM dispatch precedence.
fn call_library_functions(node: &Node) -> Result<(), Error> {
    println!("1. call code you did not write");

    let native: bool = node.eval_blocking(
        "erlang",
        "is_atom",
        &[atom("native_target")],
        scaled(CALL_TIMEOUT),
    )?;
    println!("   erlang:is_atom(native_target) = {native}");

    let range: Vec<i64> = node.eval_blocking("lists", "seq", &[1_i64, 5], scaled(CALL_TIMEOUT))?;
    println!("   lists:seq(1, 5) = {range:?}");

    let shouted: String =
        node.eval_blocking("Elixir.String", "upcase", &["dream"], scaled(CALL_TIMEOUT))?;
    println!("   Elixir.String.upcase(\"dream\") = {shouted:?}");

    // Arguments with different Rust types retain their values until the
    // destination builds them. The reply stays open as an `OwnedTerm`.
    let joined = node.eval_selected_sources_blocking(
        "Elixir.Enum",
        "join",
        vec![
            EncodeSource::from_owned(vec![1_i64, 2, 3]),
            EncodeSource::from_owned(String::from("-")),
        ],
        scaled(CALL_TIMEOUT),
    )?;
    let mut decode = OwnedDecodeSession::<String>::new(joined);
    let joined = loop {
        decode = match decode.resume(256) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .map_err(|failure| {
                    io::Error::other(format!("join reply cursor: {:?}", failure.rejection))
                })?,
            OwnedDecodeProgress::Ready { value, .. } => break value,
            OwnedDecodeProgress::NeedCapacity { .. } => {
                return Err(io::Error::other("join reply decode storage unavailable").into());
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                return Err(io::Error::other(format!("join reply decode: {rejection:?}")).into());
            }
        };
    };
    println!("   Elixir.Enum.join([1,2,3], \"-\") = {joined:?}");

    // A BEAM function's side effects are real. `IO.inspect/1` writes through
    // its group leader, which is this program's stdout, and returns its
    // argument. The bare `42` in the output below is Elixir writing, not Rust.
    let inspected: i64 =
        node.eval_blocking("Elixir.IO", "inspect", &[42_i64], scaled(CALL_TIMEOUT))?;
    println!("   Elixir.IO.inspect(42) wrote the line above and returned {inspected}");

    Ok(())
}

/// Section 2: compile a module into this VM, then call it through a typed
/// import instead of a stringly-typed target.
fn call_your_own_module(node: &Node) -> Result<Total, Error> {
    println!("2. call a module you compiled into this VM");

    let _compiled = node.eval_selected_sources_blocking(
        "Elixir.Code",
        "compile_string",
        vec![EncodeSource::from_owned(ORDERS_MODULE)],
        scaled(COMPILE_TIMEOUT),
    )?;

    let total = orders::total_blocking(node, 1_000, 150, scaled(CALL_TIMEOUT))?;
    println!("   Orders.total(1000, 150) = {total:?}");

    Ok(total)
}

/// Section 3: the same import, reached from each Rust process home.
///
/// The declaration in `mod orders` generated all three wrappers. Which one to
/// call is decided by where the calling code runs, not by what it is calling.
fn call_from_every_process_home(node: &Node, expected: Total) -> Result<(), Error> {
    println!("3. the same import from three process homes");

    // This ordinary OS thread uses the `_blocking` wrapper.
    let from_thread = orders::total_blocking(node, 1_000, 150, scaled(CALL_TIMEOUT))?;
    println!("   host thread      = {from_thread:?}");

    // An async process awaits the plain wrapper. Its body is a future, so
    // parking it costs no thread.
    let (async_tx, async_rx) = mpsc::channel();
    let async_node = node.clone();
    node.spawn_process_blocking(ProcessSpec::async_task(move |_ctx| async move {
        let total = orders::total(&async_node, 1_000, 150, scaled(CALL_TIMEOUT)).await;
        async_tx.send(total.map_err(|error| error.to_string())).ok();
        Ok(())
    }))?;
    let from_async = async_rx.recv_timeout(scaled(REPLY_TIMEOUT))??;
    println!("   async process    = {from_async:?}");

    // A fiber runs on a VM scheduler stack. The `_fiber` wrapper parks the
    // fiber rather than blocking the scheduler thread underneath it.
    let (fiber_tx, fiber_rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let total = orders::total_fiber(fiber, 1_000, 150, scaled(CALL_TIMEOUT));
        fiber_tx.send(total.map_err(|error| error.to_string())).ok();
        Ok(())
    }))?;
    let from_fiber = fiber_rx.recv_timeout(scaled(REPLY_TIMEOUT))??;
    println!("   scheduler fiber  = {from_fiber:?}");

    if from_thread != expected || from_async != expected || from_fiber != expected {
        return Err(io::Error::other("the three process homes disagreed").into());
    }

    // When the target is dynamic, `Node::eval` skips the declaration. Parsing
    // an `Mfa` once keeps a reused target canonical. The text is Erlang atom
    // syntax, so an Elixir module name needs the quotes Erlang would need.
    let target: Mfa = "'Elixir.CallingBeam.Orders':total/2".parse()?;
    let from_eval: Total =
        node.eval_mfa_blocking(&target, &[1_000_i64, 150], scaled(CALL_TIMEOUT))?;
    println!("   Node::eval_mfa   = {from_eval:?}");

    Ok(())
}

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct GetCount;

struct Counter;
impl HandleCall<GetCount> for Counter {
    fn handle_call(
        &mut self,
        _: GetCount,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(42)
    }
}
impl TypedGenServer for Counter {
    type Calls = GetCount;
    type Cast = NoMessage;
    type Info = NoMessage;
}

/// Registry resolution and the request run under the original Rust process.
fn call_service_as_process(node: &Node) -> Result<(), Error> {
    let counter = node.spawn_service_blocking(ServiceSpec::typed(|| Counter))?;
    let target = counter.pid().clone();
    let retained = node.spawn_service_blocking(ServiceSpec::typed({
        let counter = target.clone();
        move || RetainingService {
            counter: counter.clone(),
        }
    }))?;
    let retained_pid = retained.pid().clone();
    let (done, completed) = mpsc::channel();
    let process =
        node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let reply = ctx
                .call(target, GetCount, scaled(CALL_TIMEOUT))
                .await
                .map_err(|error| SelectedNativeExitSource::shutdown(error.to_string()))?;
            let delegated = ctx
                .call(retained_pid, GetCount, scaled(CALL_TIMEOUT))
                .await
                .map_err(|error| SelectedNativeExitSource::shutdown(error.to_string()))?;
            done.send((ctx.self_pid(), reply, delegated)).ok();
            Ok(())
        }))?;
    let (caller, count, delegated) = completed.recv_timeout(scaled(REPLY_TIMEOUT))?;
    assert_eq!(&caller, process.pid());
    assert_eq!(count, 42);
    assert_eq!(delegated, 42);
    println!("   process service call = {count}, same pid = true");
    println!("   serialized service action request = {delegated}");

    // Keep a native resource and an opaque, Store-backed BEAM map in one
    // ordinary typed reply. The opaque field includes a large binary map and
    // an anonymous fun, then goes back into BEAM without decoding its shape.
    let payload = node.eval_terms_blocking(
        "Elixir.CallingBeam.Orders",
        "opaque",
        Vec::new(),
        scaled(CALL_TIMEOUT),
    )?;
    let RetainedReply { session, payload } =
        retained.call_blocking(RetainPayload { payload }, scaled(CALL_TIMEOUT))?;
    let session_id = session.with_value(|session| session.0)?;
    let map_size: usize =
        node.eval_blocking("maps", "size", &[payload.clone()], scaled(CALL_TIMEOUT))?;
    let predicate = node.eval_selected_sources_blocking(
        "maps",
        "get",
        vec![
            EncodeSource::from_owned(atom("predicate")),
            EncodeSource::from_owned(payload.clone()),
        ],
        scaled(CALL_TIMEOUT),
    )?;
    drop(payload);
    drop(session);
    let predicate_result = node.eval_selected_sources_blocking(
        "erlang",
        "apply",
        vec![
            EncodeSource::from_owned(predicate),
            EncodeSource::from_owned(vec![atom("retained_fun")]),
        ],
        scaled(CALL_TIMEOUT),
    )?;
    let predicate_is_true = predicate_result
        .as_portable_atom()
        .is_some_and(|value| value.as_str() == "true");
    if session_id != 7 || map_size != 41 || !predicate_is_true {
        return Err(io::Error::other("the retained reply changed while it was reused").into());
    }
    println!(
        "   nested retained reply = session {session_id}, opaque map size {map_size}, retained fun = {predicate_is_true}"
    );
    Ok(())
}

struct RetainingService {
    counter: Pid,
}

impl TypedGenServer for RetainingService {
    type Calls = calls![GetCount, RetainPayload];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<GetCount> for RetainingService {
    fn handle_call(
        &mut self,
        request: GetCount,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let counter = self.counter.clone();
        let original = context.self_pid().clone();
        TypedCallReply::call(
            context,
            counter,
            request,
            scaled(CALL_TIMEOUT),
            move |_, result, context| {
                assert_eq!(context.self_pid(), &original);
                TypedCallReply::Reply(result.expect("counter request succeeds"))
            },
        )
    }
}

impl HandleCall<RetainPayload> for RetainingService {
    fn handle_call(
        &mut self,
        request: RetainPayload,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<RetainedReply, Self> {
        TypedCallReply::Reply(RetainedReply {
            session: Resource::new(Session(7)),
            payload: request.payload,
        })
    }
}

/// Section 4: every way the call itself can fail, as a typed Rust value.
///
/// Each BEAM call runs in its own throwaway process, so none of these take
/// down the Rust program.
fn see_what_failure_looks_like(node: &Node) -> Result<(), Error> {
    println!("4. what failure looks like");

    // The BEAM function raised. Class, reason, and stacktrace survive as BEAM
    // values rather than a formatted string.
    match orders::boom_blocking(node, "invalid order".to_owned(), scaled(CALL_TIMEOUT)) {
        Err(ImportError::Raised(exception)) => {
            println!(
                "   raised     -> ImportError::Raised({})",
                exception.class.as_str()
            );
        }
        other => return Err(unexpected("a raise", other)),
    }

    // The deadline elapsed. DREAM cancelled the helper process; nothing is
    // left running behind the call.
    //
    // Deliberately NOT scaled: unlike the deadlines above this one is an
    // assertion rather than headroom. It has to elapse for the example to
    // demonstrate anything, and it is set against a sleep 240x longer than
    // itself, so no plausible scale would change the outcome.
    let sleeping: Result<(), EvalError> = node.eval_blocking(
        "Elixir.Process",
        "sleep",
        &[60_000_i64],
        Duration::from_millis(250),
    );
    match sleeping {
        Err(EvalError::Timeout) => println!("   timed out  -> EvalError::Timeout"),
        other => return Err(unexpected("a timeout", other)),
    }

    // A dynamic name that cannot be a BEAM atom is rejected before dispatch.
    let overlong = "m".repeat(300);
    let bad_name: Result<(), EvalError> =
        node.eval_blocking(&overlong, "run", &[] as &[i64], scaled(CALL_TIMEOUT));
    match bad_name {
        Err(EvalError::InvalidModuleName { .. }) => {
            println!("   bad name   -> EvalError::InvalidModuleName");
        }
        other => return Err(unexpected("an invalid module name", other)),
    }

    println!("   the Rust program is still running");
    Ok(())
}

fn unexpected<T: std::fmt::Debug, E: std::fmt::Debug>(wanted: &str, got: Result<T, E>) -> Error {
    io::Error::other(format!("expected {wanted}, observed {got:?}")).into()
}

fn run() -> Result<ShutdownOutcome, Error> {
    let vm = Vm::start_blocking(vm_config()?)?;
    let node = vm.node();

    call_library_functions(node)?;
    let total = call_your_own_module(node)?;
    call_from_every_process_home(node, total)?;
    call_service_as_process(node)?;
    see_what_failure_looks_like(node)?;

    Ok(vm.stop_blocking())
}

fn main() -> Result<(), Error> {
    let shutdown = run()?;
    if shutdown != ShutdownOutcome::Drained {
        return Err(
            io::Error::other(format!("DREAM stopped without a clean drain: {shutdown:?}")).into(),
        );
    }
    println!("shutdown: {shutdown:?}");
    Ok(())
}
