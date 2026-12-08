//! `#[import(process)]` mailbox, selective-receive, process-dictionary,
//! caught-exception, thread-identity, and chained `TypedCallReply::import`
//! invariants across `Async`, `Thread`, and `TypedGenServer` boundaries.
//!
//! Loads the committed `process_import_order_rules.beam` fixture compiled
//! against the pinned OTP toolchain and pairs it with a linked `#[bif]` helper
//! and a registered `TypedGenServer`.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use dreamvm_core_bif::BIF_RAW;
use std::io;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm::bif::{BifEnv, BifErr, BifRet, BifVal, bif};
use dreamvm::codec::ExceptionClass;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm::process::{EvalError, ProcessSpec};

const TIMEOUT: Duration = Duration::from_secs(5);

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

#[derive(Decode)]
#[term(tuple)]
struct ProcessQuote {
    caller: Pid,
    quote: Quote,
}

#[derive(Decode)]
#[term(tuple)]
struct ServiceDiscount {
    caller: Pid,
    net: u64,
    service_fee: u64,
}

#[bif(
    raw,
    module = "process_import_order_rules",
    name = "service_fee",
    arity = 1
)]
fn service_fee<'call>(_env: &mut BifEnv<'_, 'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    match args[0].as_small() {
        Some(net) if net >= 0 => BifRet::ok(BifVal::small(BIF_RAW, net / 10)),
        _ => BifRet::err(BifErr::BadArg),
    }
}

#[beam_module("process_import_order_rules")]
mod order_rules {
    #[import]
    pub fn quote(subtotal: u64, credits: u64) -> Quote;

    #[import]
    pub fn last_quote() -> Atom;
}

#[beam_module("process_import_order_rules")]
mod process_rules {
    #[import(process)]
    pub fn quote_in_process() -> ProcessQuote;

    #[import(process)]
    pub fn last_quote() -> Quote;

    #[import(process)]
    pub fn initialize_discount() -> ServiceDiscount;

    #[import(process)]
    pub fn discount_in_process() -> ServiceDiscount;
}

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
        let service_pid = context.pid().clone();
        let prepared = process_rules::initialize_discount_prepare(context)
            .expect("live service prepares argument-free import");
        TypedCallReply::<_, Self>::import(prepared, move |rules, result, context| {
            let discount = result.expect("BEAM returns initial discount");
            assert_eq!(discount.caller, service_pid);
            assert_eq!(discount.net, 0);
            rules.initialized = true;
            apply_discount(request, context)
        })
    }
}

fn apply_discount(
    request: ApplyDiscount,
    context: &mut ServiceContext<'_>,
) -> TypedCallReply<Discounted, DiscountRules> {
    let service_pid = context.pid().clone();
    context
        .send_self((atom("discount_request"), request.subtotal, request.credits))
        .expect("live service queues its owned request");
    let prepared = process_rules::discount_in_process_prepare(context)
        .expect("live service prepares discount import");
    TypedCallReply::import(prepared, move |_, result, _| {
        let discount = result.expect("BEAM returns service discount");
        assert_eq!(discount.caller, service_pid);
        TypedCallReply::Reply(Discounted {
            net: discount.net,
            service_fee: discount.service_fee,
        })
    })
}

fn process_failure(error: impl std::fmt::Display) -> ProcessExit {
    ProcessExit::shutdown_with(error.to_string())
}

fn check_caught(error: EvalError) -> Result<(), io::Error> {
    match error {
        EvalError::Raised { class, reason, .. } => {
            let reason: Atom = reason
                .decode()
                .map_err(|err| io::Error::other(format!("exception reason: {err}")))?;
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
            "process mail did not decode as expected: {source:?}"
        ))),
        _ => Err(io::Error::other("expected ordinary process mail")),
    }
}

#[test]
fn process_imports_preserve_pid_mailbox_dictionary_and_thread_across_caught_errors() {
    let beam = dreamvm_test_support::fixtures::fixture_bytes("process_import_order_rules").to_vec();
    let vm = Vm::start_blocking(VmConfig::new().with_beam_bytes(beam)).expect("VM boots");
    let node = vm.node();

    // Isolated import does not share any service dictionary.
    assert_eq!(
        order_rules::last_quote_blocking(node, TIMEOUT).expect("isolated last_quote"),
        atom("undefined")
    );

    let _rules = node
        .spawn_service_blocking(
            ServiceSpec::typed(|| DiscountRules { initialized: false })
                .registered(atom("process_import_discount_rules")),
        )
        .expect("spawn DiscountRules");

    let expected_quote = Quote {
        net: 100,
        service_fee: 10,
        total: 110,
    };
    let quote = order_rules::quote_blocking(node, 120, 20, TIMEOUT).expect("quote/2");
    assert_eq!(quote, expected_quote);

    // Async home: selective receive skips `(left, 7)`, updates dictionary,
    // survives `apply_caught` `function_clause`, and preserves unread mail order.
    let (async_tx, async_rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
        let pid = ctx.pid();
        ctx.send(pid.clone(), (atom("left"), 7_u64))
            .map_err(process_failure)?;
        ctx.send(pid.clone(), (atom("quote_request"), 120_u64, 20_u64))
            .map_err(process_failure)?;
        let ProcessQuote { caller, quote } = process_rules::quote_in_process(&mut ctx)
            .await
            .map_err(process_failure)?;
        let failure = ctx
            .apply_caught::<OwnedTerm>("process_import_order_rules", "quote", &[-1, 0])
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
            return Err(process_failure("BEAM changed queued mail"));
        }
        async_tx
            .send((caller == pid, dictionary == quote, unread, quote))
            .map_err(process_failure)?;
        Ok(())
    }))
    .expect("spawn async process");
    assert_eq!(
        async_rx.recv_timeout(TIMEOUT).expect("async report"),
        (true, true, 7, expected_quote.clone())
    );

    // Thread home: same invariants plus OS thread identity preserved.
    let (thread_tx, thread_rx) = mpsc::channel();
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        let pid = ctx.pid();
        let original_thread = std::thread::current().id();
        ctx.send(pid.clone(), (atom("left"), 7_u64))
            .map_err(process_failure)?;
        ctx.send(pid.clone(), (atom("quote_request"), 120_u64, 20_u64))
            .map_err(process_failure)?;
        let ProcessQuote { caller, quote } =
            process_rules::quote_in_process_blocking(&mut ctx).map_err(process_failure)?;
        let failure = ctx
            .apply_caught::<OwnedTerm>("process_import_order_rules", "quote", &[-1, 0])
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
        thread_tx
            .send((caller == pid, dictionary == quote, unread, quote))
            .map_err(process_failure)?;
        Ok(())
    }))
    .expect("spawn thread process");
    assert_eq!(
        thread_rx.recv_timeout(TIMEOUT).expect("thread report"),
        (true, true, 7, expected_quote)
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
