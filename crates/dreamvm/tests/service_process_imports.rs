//! `#[import(process)]` calls and `apply` run as the calling process in every
//! home: the BEAM code shares the caller's process dictionary, a typed
//! service's caller waits for the reply its resume callback decides, and a
//! thread waits while its scheduler runs the BEAM code.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm::codec::OwnedTerm;
use dreamvm::imports::{ImportError, ProcessImport, beam_module};
use dreamvm::prelude::*;
use dreamvm::process::{EvalError, SendError};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
#[term(tag = "quote")]
struct Quote(u64);

#[derive(Debug, PartialEq, Eq, Encode, Decode)]
enum PricingError {
    OutOfStock,
}

type QuoteResult = Result<Quote, PricingError>;

#[beam_module("erlang")]
mod process_erlang {
    #[import(process)]
    pub fn put(key: Atom, value: i64) -> OwnedTerm;

    #[import(process)]
    pub fn get(key: Atom) -> OwnedTerm;

    #[import(process)]
    pub fn list_to_tuple(list: Vec<i64>) -> (i64, i64);

    #[import(process, name = "hd")]
    pub fn first_quote(quotes: Vec<QuoteResult>) -> QuoteResult;

    #[import(name = "integer_to_binary")]
    pub fn decimal(number: u64) -> String;

    #[import(name = "integer_to_binary")]
    pub fn in_base(number: u64, base: u64) -> String;
}

#[beam_module("erlang")]
mod bare_erlang {
    #[import(bare, name = "hd")]
    pub fn first_quote(quotes: Vec<QuoteResult>) -> QuoteResult;
}

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Recorded;

#[derive(Encode, Decode)]
struct Record(i64);

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct Deferred;

struct Recorder {
    node: Node,
}

impl TypedGenServer for Recorder {
    type Calls = calls![Recorded, Deferred];
    type Cast = Record;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        record: Record,
        context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let put = process_erlang::put_prepare(context, atom("recorded"), record.0)
            .expect("a live service prepares the import");
        TypedAction::import(put, |_, previous: Result<OwnedTerm, ImportError>, _| {
            previous.expect("put/2 returns the previous value");
            TypedAction::Continue
        })
    }
}

impl HandleCall<Recorded> for Recorder {
    fn handle_call(
        &mut self,
        _: Recorded,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let prepared =
            process_erlang::get_prepare(context, atom("recorded")).expect("prepare get/1");
        TypedCallReply::import(prepared, |_, value, _| {
            let value = value.expect("get/1 returns the stored value");
            TypedCallReply::Reply(value.decode::<i64>().expect("an integer was stored"))
        })
    }
}

impl HandleCall<Deferred> for Recorder {
    fn handle_call(
        &mut self,
        _: Deferred,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        // The route keeps the caller's boxed `[alias | Ref]` tag.
        let to = context.take_reply_to().expect("a call has a reply route");
        self.node.reply(to, 7_i64).expect("deferred reply");
        TypedCallReply::NoReply
    }
}

#[test]
fn typed_callbacks_import_as_the_service_process() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let service = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || Recorder { node: node.clone() }))
        .expect("service starts");

    // The cast's import runs before the call that follows it reads the
    // service's dictionary.
    service.cast_blocking(Record(42)).expect("cast");
    assert_eq!(service.call_blocking(Recorded, TIMEOUT).expect("call"), 42);
    assert_eq!(
        service
            .call_blocking(Deferred, TIMEOUT)
            .expect("deferred call"),
        7
    );
    let _ = vm.stop_blocking();
}

#[test]
fn a_thread_applies_and_imports_as_its_own_process() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let previous: OwnedTerm = ctx
                .apply(
                    "erlang",
                    "put",
                    &[OwnedTerm::from_atom(atom("k")), OwnedTerm::from_i64(5)],
                )
                .expect("put/2 as this process");
            let stored = process_erlang::get_blocking(&mut ctx, atom("k"))
                .expect("the import reads this process's dictionary");
            let pair = process_erlang::list_to_tuple_blocking(&mut ctx, vec![1, 2])
                .expect("a BIF import returns a tuple");
            let raised = ctx.apply_caught::<OwnedTerm>("erlang", "error", &[atom("boom")]);
            let _ = tx.send((
                previous.as_atom() == Some(atom("undefined")),
                stored.decode::<i64>().ok(),
                pair,
                matches!(raised, Err(EvalError::Raised { reason, .. })
                    if reason.as_atom() == Some(atom("boom"))),
            ));
            Ok(())
        }))
        .expect("thread starts");
    assert_eq!(
        rx.recv_timeout(TIMEOUT).expect("thread reports"),
        (true, Some(5), (1, 2), true)
    );
    let _ = vm.stop_blocking();
}

#[test]
fn an_async_process_import_returns_a_boxed_term() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let pair = process_erlang::list_to_tuple(&mut ctx, vec![3, 4]).await;
            let _ = tx.send(pair.ok());
            Ok(())
        }))
        .expect("async process starts");
    assert_eq!(rx.recv_timeout(TIMEOUT).expect("reports"), Some((3, 4)));
    let _ = vm.stop_blocking();
}

#[test]
fn an_uncaught_exception_from_a_thread_apply_ends_the_process() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (released_tx, released_rx) = mpsc::channel();
    let applier = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            let ended = ctx.apply::<OwnedTerm>("erlang", "error", &[atom("boom")]);
            let _ = released_tx.send(matches!(ended, Err(EvalError::WorkerUnavailable(_))));
            Ok(())
        }))
        .expect("applier starts");
    let target = applier.pid();
    let (down_tx, down_rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.monitor(&target).expect("monitor the applier");
            ctx.send(&target, atom("go")).expect("go");
            if let Ok(Delivery::Down { reason, .. }) = ctx.recv_timeout::<OwnedTerm>(TIMEOUT) {
                let _ = down_tx.send(reason.decode::<(Atom, Vec<OwnedTerm>)>().ok());
            }
            Ok(())
        }))
        .expect("watcher starts");
    assert!(
        released_rx
            .recv_timeout(TIMEOUT)
            .expect("the thread is released"),
        "apply reports that the process ended"
    );
    let (reason, _stack) = down_rx
        .recv_timeout(TIMEOUT)
        .expect("DOWN")
        .expect("{Reason, Stack}");
    assert_eq!(reason, atom("boom"));
    let _ = vm.stop_blocking();
}

struct PreparedQuote(Option<ProcessImport<Quote, PricingError>>);

impl TypedGenServer for PreparedQuote {
    type Calls = Recorded;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Recorded> for PreparedQuote {
    fn handle_call(
        &mut self,
        _: Recorded,
        cx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let prepared = self.0.take().unwrap_or_else(|| {
            process_erlang::first_quote_prepare(cx, vec![Err(PricingError::OutOfStock)])
                .expect("prepare local quote")
        });
        TypedCallReply::import(prepared, |_, result, _| {
            let reply = match result {
                Err(ImportError::Domain(PricingError::OutOfStock)) => 1,
                Err(ImportError::ForeignVm) => 2,
                other => panic!("unexpected quote result: {other:?}"),
            };
            TypedCallReply::Reply(reply)
        })
    }
}

#[test]
fn prepared_import_keeps_the_aliased_domain_policy_and_its_vm() {
    let first = Vm::start_blocking(VmConfig::new()).expect("first VM");
    let second = Vm::start_blocking(VmConfig::new()).expect("second VM");
    let (prepared_tx, prepared_rx) = mpsc::channel();
    first
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut cx| {
            prepared_tx
                .send(
                    process_erlang::first_quote_prepare(
                        &mut cx,
                        vec![Err(PricingError::OutOfStock)],
                    )
                    .expect("prepare foreign quote"),
                )
                .expect("send prepared quote");
            Ok(())
        }))
        .expect("origin process");
    let foreign = prepared_rx.recv_timeout(TIMEOUT).expect("prepared quote");
    let mut foreign = Some(foreign);
    let service = second
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || PreparedQuote(foreign.take())))
        .expect("second VM service");
    assert_eq!(service.call_blocking(Recorded, TIMEOUT).unwrap(), 2);
    assert_eq!(service.call_blocking(Recorded, TIMEOUT).unwrap(), 1);
    let node = second.node();
    assert_eq!(
        process_erlang::decimal_blocking(node, 255, TIMEOUT).unwrap(),
        "255"
    );
    assert_eq!(
        process_erlang::in_base_blocking(node, 255, 16, TIMEOUT).unwrap(),
        "FF"
    );
    assert_eq!(
        bare_erlang::first_quote_blocking(node, vec![Err(PricingError::OutOfStock)], TIMEOUT)
            .unwrap(),
        Err(PricingError::OutOfStock)
    );
    let _ = second.stop_blocking();
    let _ = first.stop_blocking();
}

#[test]
fn deferred_reply_rejects_a_foreign_node() {
    let first = Vm::start_blocking(VmConfig::new().native_only()).expect("first VM");
    let second = Vm::start_blocking(VmConfig::new().native_only()).expect("second VM");
    let foreign = second.node().clone();
    let (reported, result) = mpsc::channel();
    let process = first
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut cx| {
            cx.ready();
            if let Ok(Delivery::Call { from, .. }) = cx.recv_timeout::<OwnedTerm>(TIMEOUT) {
                reported
                    .send(foreign.reply(from, 42_i64))
                    .expect("report reply attempt");
            }
            Ok(())
        }))
        .expect("receiver");
    let _ = first.node().call_blocking(process, Recorded, TIMEOUT);
    assert!(matches!(
        result.recv_timeout(TIMEOUT).unwrap(),
        Err(SendError::ForeignReplyHandle)
    ));
    let _ = second.stop_blocking();
    let _ = first.stop_blocking();
}

#[cfg(feature = "fiber")]
#[test]
fn fiber_reply_rejects_a_foreign_vm() {
    use dreamvm::process::FiberSendError;

    let first = Vm::start_blocking(VmConfig::new().native_only()).expect("first VM");
    let second = Vm::start_blocking(VmConfig::new().native_only()).expect("second VM");
    let (handoff, handle) = mpsc::channel();
    let process = first
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut cx| {
            cx.ready();
            if let Ok(Delivery::Call { from, .. }) = cx.recv_timeout::<OwnedTerm>(TIMEOUT) {
                handoff.send(from).expect("hand off caller's reply handle");
            }
            Ok(())
        }))
        .expect("origin receiver");
    std::thread::scope(|scope| {
        let caller = scope.spawn(|| first.node().call_blocking(process, Recorded, TIMEOUT));
        let from = handle
            .recv_timeout(TIMEOUT)
            .expect("first VM dispatches call");
        let (_, receipt) = second
            .node()
            .spawn_monitored_blocking(ProcessSpec::fiber(move |cx| {
                assert!(matches!(
                    cx.reply(from, 42_i64),
                    Err(FiberSendError::ForeignProcessHandle { .. })
                ));
                Ok(())
            }))
            .expect("second VM fiber");
        assert_eq!(
            receipt.wait_timeout_blocking(TIMEOUT).unwrap().as_atom(),
            Some(atom("normal"))
        );
        let _ = caller.join().expect("caller exits");
    });
    let _ = second.stop_blocking();
    let _ = first.stop_blocking();
}
