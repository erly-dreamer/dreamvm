//! Rust host that embeds a compiled Erlang rules module and a typed Rust
//! service in one executable. Rust calls `order_rules:quote/2` through a
//! typed `beam_module` import, and that Erlang function calls back into the
//! registered `DiscountRules` service and linked fee helper. Async and Thread
//! callers then enter that module as their original processes. The service
//! suspends its call callback for its own BEAM receive and fee computation,
//! retaining its identity and dictionary across collection. Callers retain pid,
//! mailbox and dictionary through a caught exception and return.
//!
//! `build.rs` runs `erlc` and packages the `.beam` files with `dreamvm-build`
//! (the embedding path, a Rust-owned VM, not `dreamvm build` assembly). The
//! VM boots the `minimal` runtime profile, which carries only modules and
//! BIFs. See the example `README.md` and `docs/reference/rust-sdk/embedding.md`.
use std::io;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_native::bif::{
    BifArgs, ExceptionSpec, NativeCall, NativeOutcome, TermIntegerSignMagnitude, bif,
};
use dreamvm_native::codec::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
use dreamvm_native::process::{ProcessApplyError, ProcessSpec};

use dreamvm_native::embed::{
    ApplicationBundle, ApplicationBundleError, EmbeddedApplication, RuntimeBundle,
};
use dreamvm_native::imports::beam_module;
use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Discounted)]
struct ApplyDiscount {
    subtotal: u64,
    credits: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Discounted {
    net: u64,
    service_fee: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Quote {
    net: u64,
    service_fee: u64,
    total: u64,
}

// This lexical helper runs at the BEAM call site. It does not own a process
// context or wait for another BEAM call.
#[bif(module = "order_rules", name = "service_fee", arity = 1, cost = 1)]
fn service_fee<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let net = match args.with_term_ref(0, |term| term.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(net))) => net,
        Ok(Ok(_)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("one exception terminal");
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("one exception terminal");
        }
    };
    call.return_built(args, &[], |builder| {
        let fee = builder.unsigned_integer(net / 10)?;
        builder.select(fee)
    })
    .expect("publish service fee into the caller")
}

#[derive(Decode)]
#[term(tuple)]
struct ProcessQuote {
    caller: Pid,
    quote: Quote,
}

struct ProcessReport {
    same_pid: bool,
    dictionary: bool,
    unread: u64,
    result: Quote,
}

fn decode_owned<T: Decode>(source: OwnedTerm) -> Result<T, io::Error> {
    let mut decode = OwnedDecodeSession::<T>::new(source);
    loop {
        decode = match decode.resume(128) {
            OwnedDecodeProgress::Pending { session, .. } => session,
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .map_err(|failure| {
                    io::Error::other(format!("decode cursor: {:?}", failure.rejection))
                })?,
            OwnedDecodeProgress::Ready { value, .. } => return Ok(value),
            OwnedDecodeProgress::NeedCapacity { .. } => {
                return Err(io::Error::other("decode storage unavailable"));
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                return Err(io::Error::other(format!("decode: {rejection:?}")));
            }
        };
    }
}

fn process_failure(error: impl std::fmt::Display) -> SelectedNativeExitSource {
    SelectedNativeExitSource::shutdown(error.to_string())
}

fn check_caught(error: ProcessApplyError) -> Result<(), io::Error> {
    match error {
        ProcessApplyError::Exception { class, reason, .. } => {
            let reason = decode_owned::<Atom>(reason)?;
            if class == atom("error") && reason == atom("function_clause") {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "expected function_clause, got {class}:{reason}"
                )))
            }
        }
        other => Err(io::Error::other(format!(
            "expected caught exception: {other}"
        ))),
    }
}

fn checked_mail<T>(delivery: Option<Delivery<T>>) -> Result<T, io::Error> {
    match delivery {
        Some(Delivery::Info(value)) => Ok(value),
        _ => Err(io::Error::other("expected ordinary process mail")),
    }
}

fn async_quote(node: &Node) -> Result<ProcessReport, Box<dyn std::error::Error>> {
    let (done, received) = mpsc::channel();
    let _process =
        node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let pid = ctx.self_pid();
            ctx.send(pid.clone(), (atom("left"), 7_u64))
                .map_err(process_failure)?;
            ctx.send(pid.clone(), (atom("quote_request"), 120_u64, 20_u64))
                .map_err(process_failure)?;
            let result = ctx
                .apply(atom("order_rules"), atom("quote_in_process"), vec![])
                .await
                .map_err(process_failure)?;
            let ProcessQuote { caller, quote } = decode_owned(result).map_err(process_failure)?;
            let failure = ctx
                .apply_caught(
                    atom("order_rules"),
                    atom("quote"),
                    vec![
                        OwnedTerm::portable_small(-1).unwrap(),
                        OwnedTerm::portable_small(0).unwrap(),
                    ],
                )
                .await
                .unwrap_err();
            check_caught(failure).map_err(process_failure)?;
            let dictionary = decode_owned::<Quote>(
                ctx.apply(atom("order_rules"), atom("last_quote"), vec![])
                    .await
                    .map_err(process_failure)?,
            )
            .map_err(process_failure)?;
            let (tag, unread) =
                checked_mail(ctx.recv::<(Atom, u64)>().await).map_err(process_failure)?;
            let (ready, sent_quote) =
                checked_mail(ctx.recv::<(Atom, Quote)>().await).map_err(process_failure)?;
            if tag != atom("left") || ready != atom("quote_ready") || sent_quote != quote {
                return Err(process_failure("BEAM changed the queued mail"));
            }
            done.send(ProcessReport {
                same_pid: caller == pid,
                dictionary: dictionary == quote,
                unread,
                result: quote,
            })
            .map_err(process_failure)?;
            Ok(())
        }))?;
    Ok(received.recv_timeout(Duration::from_secs(5))?)
}

fn thread_quote(node: &Node) -> Result<ProcessReport, Box<dyn std::error::Error>> {
    let (done, received) = mpsc::channel();
    let _process = node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        let pid = ctx.self_pid();
        let original_thread = std::thread::current().id();
        ctx.send(pid.clone(), (atom("left"), 7_u64))
            .map_err(process_failure)?;
        ctx.send(pid.clone(), (atom("quote_request"), 120_u64, 20_u64))
            .map_err(process_failure)?;
        let result = ctx
            .apply(atom("order_rules"), atom("quote_in_process"), vec![])
            .map_err(process_failure)?;
        let ProcessQuote { caller, quote } = decode_owned(result).map_err(process_failure)?;
        let failure = ctx
            .apply_caught(
                atom("order_rules"),
                atom("quote"),
                vec![
                    OwnedTerm::portable_small(-1).unwrap(),
                    OwnedTerm::portable_small(0).unwrap(),
                ],
            )
            .unwrap_err();
        check_caught(failure).map_err(process_failure)?;
        let dictionary = decode_owned::<Quote>(
            ctx.apply(atom("order_rules"), atom("last_quote"), vec![])
                .map_err(process_failure)?,
        )
        .map_err(process_failure)?;
        let (tag, unread) = checked_mail(ctx.recv::<(Atom, u64)>()).map_err(process_failure)?;
        let (ready, sent_quote) =
            checked_mail(ctx.recv::<(Atom, Quote)>()).map_err(process_failure)?;
        if std::thread::current().id() != original_thread
            || tag != atom("left")
            || ready != atom("quote_ready")
            || sent_quote != quote
        {
            return Err(process_failure("thread or queued mail changed"));
        }
        done.send(ProcessReport {
            same_pid: caller == pid,
            dictionary: dictionary == quote,
            unread,
            result: quote,
        })
        .map_err(process_failure)?;
        Ok(())
    }))?;
    Ok(received.recv_timeout(Duration::from_secs(5))?)
}

#[beam_module("order_rules")]
mod order_rules {
    /// Calculate an order quote through the bundled Erlang rules module.
    #[import]
    pub fn quote(subtotal: u64, credits: u64) -> Quote;

    /// Read a process's last quote, or `undefined` before it has made one.
    #[import]
    pub fn last_quote() -> Atom;
}

#[derive(Decode)]
#[term(tuple)]
struct ServiceDiscount {
    caller: Pid,
    net: u64,
    service_fee: u64,
}

struct DiscountRules;

impl TypedGenServer for DiscountRules {
    type Calls = ApplyDiscount;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<ApplyDiscount> for DiscountRules {
    fn handle_call(
        &mut self,
        request: ApplyDiscount,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Discounted, Self> {
        let service_pid = context.self_pid().clone();
        context
            .send_self((atom("discount_request"), request.subtotal, request.credits))
            .expect("live service queues its owned request");
        TypedCallReply::<_, Self>::apply(
            atom("order_rules"),
            atom("discount_in_process"),
            vec![],
            move |_, result, _| {
                let discount: ServiceDiscount =
                    decode_owned(result.expect("loaded discount function returns"))
                        .expect("BEAM returns the declared service discount");
                assert_eq!(discount.caller, service_pid);
                TypedCallReply::Reply(Discounted {
                    net: discount.net,
                    service_fee: discount.service_fee,
                })
            },
        )
    }
}

fn application_bundle() -> Result<ApplicationBundle, ApplicationBundleError> {
    let application = EmbeddedApplication::from_zip_bytes(
        "embedded_rules",
        "0.1.0",
        include_bytes!(concat!(env!("OUT_DIR"), "/embedded_rules.zip")).as_slice(),
    )?;
    ApplicationBundle::new([application])
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = RuntimeBundle::minimal(application_bundle()?);
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))?;
    let node = vm.node();

    // BEAM code sees this as an ordinary registered gen_server. The derive
    // attributes keep its request and reply tuples typed on the Rust side.
    // An ordinary typed import loads the bundled module. Same-pid init calls
    // require the target to be loaded and do not perform initial autoload.
    assert_eq!(
        order_rules::last_quote_blocking(node, Duration::from_secs(2))?,
        atom("undefined")
    );
    let name = atom("discount_rules");
    let _rules = node.spawn_service_blocking(
        ServiceSpec::typed_async(|context| {
            Box::pin(async move {
                let initialized = context
                    .apply_caught(atom("order_rules"), atom("initialize_discount"), vec![])
                    .await
                    .map_err(|error| error.to_string())?;
                let discount: ServiceDiscount =
                    decode_owned(initialized).map_err(|error| error.to_string())?;
                if discount.caller != *context.self_pid() || discount.net != 0 {
                    return Err("discount initialization returned a different process".to_owned());
                }
                Ok(DiscountRules)
            })
        })
        .registered(name),
    )?;

    // build.rs compiled and packed the Erlang application. The generated
    // import turns the module, function, and arity into an ordinary Rust
    // function signature.
    let quote = order_rules::quote_blocking(node, 120, 20, Duration::from_secs(2))
        .map_err(|error| io::Error::other(error.to_string()))?;

    println!(
        "quote: net={} service_fee={} total={}",
        quote.net, quote.service_fee, quote.total
    );
    // The quote query loaded the bundled module before service initialization.
    // Process-owned apply requires that target to be loaded before entering it.
    for (home, report) in [
        ("async", async_quote(node)?),
        ("thread", thread_quote(node)?),
    ] {
        println!(
            "{home}: same_pid={} dictionary={} unread={} total={}",
            report.same_pid, report.dictionary, report.unread, report.result.total
        );
    }

    let shutdown = vm.stop_blocking();
    if shutdown != ShutdownOutcome::Drained {
        return Err(
            io::Error::other(format!("DREAM did not shut down cleanly: {shutdown:?}")).into(),
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()
}
