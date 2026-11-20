//! Rust host that embeds a compiled Erlang rules module and a typed Rust
//! service in one executable. Rust calls `order_rules:quote/2` through a
//! typed `beam_module` import, and that Erlang function calls back into the
//! registered `DiscountRules` service and linked fee helper. Async and Thread
//! callers then enter that module as their original processes. The service
//! suspends its call callback for its own BEAM receive and fee computation,
//! retaining its identity and dictionary. Callers retain pid,
//! mailbox and dictionary through a caught exception and return.
//!
//! `build.rs` runs `erlc` and packages the `.beam` files with `dreamvm-build`
//! (the embedding path, a Rust-owned VM, not `dreamvm build` assembly). The
//! VM boots the `minimal` runtime profile, which carries only modules and
//! BIFs. See the example `README.md` and `docs/reference/rust-sdk/embedding.md`.
use std::io;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_native::bif::{BifCtx, BifErr, BifRet, BifVal, bif};
use dreamvm_native::codec::ExceptionClass;
use dreamvm_native::process::{EvalError, ProcessSpec};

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
fn service_fee<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    match args[0].as_small() {
        Some(net) if net >= 0 => BifRet::ok(BifVal::small(net / 10)),
        _ => BifRet::err(BifErr::BadArg),
    }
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

fn process_failure(error: impl std::fmt::Display) -> FiberExit {
    FiberExit::shutdown(error.to_string())
}

fn check_caught(error: EvalError) -> Result<(), io::Error> {
    match error {
        EvalError::Raised { class, reason } => {
            let reason: Atom = reason
                .decode()
                .map_err(|error| io::Error::other(format!("exception reason: {error}")))?;
            if class == ExceptionClass::Error && reason == atom("function_clause") {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "expected function_clause, got {}:{reason}",
                    class.as_str()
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
        Some(Delivery::Foreign(source)) => Err(io::Error::other(format!(
            "process mail did not decode as the expected type: {source:?}"
        ))),
        _ => Err(io::Error::other("expected ordinary process mail")),
    }
}

fn async_quote(node: &Node) -> Result<ProcessReport, Box<dyn std::error::Error>> {
    let (done, received) = mpsc::channel();
    let _process =
        node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let pid = ctx.self_pid();
            ctx.send(pid.clone(), (atom("left"), 7_u64))
                .await
                .map_err(process_failure)?;
            ctx.send(pid.clone(), (atom("quote_request"), 120_u64, 20_u64))
                .await
                .map_err(process_failure)?;
            let ProcessQuote { caller, quote } = process_rules::quote_in_process(&mut ctx)
                .await
                .map_err(process_failure)?;
            let failure = ctx
                .apply_caught::<i64, OwnedTerm>("order_rules", "quote", &[-1, 0])
                .await
                .unwrap_err();
            check_caught(failure).map_err(process_failure)?;
            let dictionary = process_rules::last_quote(&mut ctx)
                .await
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
        let ProcessQuote { caller, quote } =
            process_rules::quote_in_process_blocking(&mut ctx).map_err(process_failure)?;
        let failure = ctx
            .apply_caught::<i64, OwnedTerm>("order_rules", "quote", &[-1, 0])
            .unwrap_err();
        check_caught(failure).map_err(process_failure)?;
        let dictionary = process_rules::last_quote_blocking(&mut ctx).map_err(process_failure)?;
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

#[beam_module("order_rules")]
mod process_rules {
    /// Compute a quote using this process's queued request.
    #[import(process)]
    pub fn quote_in_process() -> ProcessQuote;

    /// Read the quote retained in this process's dictionary.
    #[import(process)]
    pub fn last_quote() -> Quote;

    /// Initialize the Rust service under its original process identity.
    #[import(process)]
    pub fn initialize_discount() -> ServiceDiscount;

    /// Apply the queued request without leaving the service's original process.
    #[import(process)]
    pub fn discount_in_process() -> ServiceDiscount;
}

#[derive(Decode)]
#[term(tuple)]
struct ServiceDiscount {
    caller: Pid,
    net: u64,
    service_fee: u64,
}

/// The discount service; its first call initializes its dictionary.
struct DiscountRules {
    initialized: bool,
}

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
        if self.initialized {
            return apply_discount(request, context);
        }
        // The first call seeds the service's dictionary as the service itself,
        // then applies the discount it came for.
        let service_pid = context.self_pid().clone();
        let prepared = process_rules::initialize_discount_prepare(context)
            .expect("live service prepares its argument-free import");
        TypedCallReply::<_, Self>::import(prepared, move |rules, result, context| {
            let discount = result.expect("BEAM returns the initial discount");
            assert_eq!(discount.caller, service_pid);
            assert_eq!(discount.net, 0);
            rules.initialized = true;
            apply_discount(request, context)
        })
    }
}

/// Queues `request` to the service's own mailbox and lets BEAM apply it
/// there, as the service.
fn apply_discount(
    request: ApplyDiscount,
    context: &mut ServiceContext<'_>,
) -> TypedCallReply<Discounted, DiscountRules> {
    let service_pid = context.self_pid().clone();
    context
        .send_self((atom("discount_request"), request.subtotal, request.credits))
        .expect("live service queues its owned request");
    let prepared = process_rules::discount_in_process_prepare(context)
        .expect("live service prepares its argument-free import");
    TypedCallReply::import(prepared, move |_, result, _| {
        let discount = result.expect("BEAM returns the declared service discount");
        assert_eq!(discount.caller, service_pid);
        TypedCallReply::Reply(Discounted {
            net: discount.net,
            service_fee: discount.service_fee,
        })
    })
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
    // An isolated import reads the module without sharing the service's
    // dictionary. The process import below initializes the service itself.
    assert_eq!(
        order_rules::last_quote_blocking(node, Duration::from_secs(2))?,
        atom("undefined")
    );
    let name = atom("discount_rules");
    let _rules = node.spawn_service_blocking(
        ServiceSpec::typed(|| DiscountRules { initialized: false }).registered(name),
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
    // Generated process imports read each caller's own quote and dictionary.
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
