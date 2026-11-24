//! End-to-end Wave F (`Batch F1`) integration suite covering:
//! 1. `BeamCohortEncode` (`()`..`16`-tuples, single-tuple/list disambiguation, pre-encode
//!    arity check, borrowed `&str`/`&[u8]`/`&Fun`, and source-preserving `DecodeFailure`
//!    with `.items[3].price` path formatting without re-running side-effecting BEAM code).
//! 2. Caller-honest `#[beam_module("...")]` (`eval::`, `apply::`, `fiber::` submodules,
//!    `-> Result<Out, DomainErr>`, and boot-time `verify_beam_module_exports`).
//! 3. Lending serialized `AsyncHandleCall<Req>` (`SerializedServiceContext<'_>`) alongside
//!    concurrent `TypedCallReply::defer(fut)`.
//! 4. Atomic `spawn_monitored` (`BirthMonitorReceipt`, `0` `noproc` race on immediate exit,
//!    clean demonitor on drop) and `Vm::run` / `dreamvm::CoreVm::run` bounded shutdown on
//!    both `Ok` and early `?` `Err`.
//! 5. Zero-ceremony `#[bif(typed)]` (inferred arity, zero dynamic atom interning, `&str`
//!    borrows, leading `&mut BifCtx`, and `schedule = "dirty_cpu" | "dirty_io"`).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#![cfg(feature = "beam")]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifErr};
use dreamvm_host_runtime::{
    AsyncHandleCall, CallbackCtx, CallbackError, EvalError, FiberExit, Fun, Node, ProcessSpec,
    SerializedServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply, TypedGenServer, Vm,
    VmConfig, async_calls,
};
use dreamvm_nif::core_codec::DecodeFailure;
use dreamvm_nif::{
    BeamExportMismatch, BeamExportVerificationError, Bytes, Decode, Encode, ImportError, Request,
    beam_module, mfa,
};
use erly_symbols::Atom;

const F1_PROBE_ERL: &str = r#"-module(f1_probe).
-export([
    zero_arity/0,
    unpack_pair/1,
    sum_list/1,
    sum2/2,
    sum12/12,
    sum16/16,
    borrow_echo/3,
    init_side_effect_ets/0,
    side_effect_count/0,
    mutate_and_return_corrupt_order/0,
    quote/2,
    call_typed_bifs/1,
    call_dirty_bifs/1
]).

zero_arity() ->
    42.

unpack_pair({A, B}) ->
    A * 100 + B.

sum_list(Items) when is_list(Items) ->
    lists:sum(Items).

sum2(A, B) ->
    A + B.

sum12(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12) ->
    A1 + A2 + A3 + A4 + A5 + A6 + A7 + A8 + A9 + A10 + A11 + A12.

sum16(A1, A2, A3, A4, A5, A6, A7, A8, A9, A10, A11, A12, A13, A14, A15, A16) ->
    A1 + A2 + A3 + A4 + A5 + A6 + A7 + A8 + A9 + A10 + A11 + A12 + A13 + A14 + A15 + A16.

borrow_echo(StrBin, RawBin, F) ->
    {byte_size(StrBin), byte_size(RawBin), F(StrBin)}.

init_side_effect_ets() ->
    ok = persistent_term:put(f1_side_effect_runs, 0),
    ok.

side_effect_count() ->
    persistent_term:get(f1_side_effect_runs).

mutate_and_return_corrupt_order() ->
    Prev = persistent_term:get(f1_side_effect_runs),
    ok = persistent_term:put(f1_side_effect_runs, Prev + 1),
    #{
        items => [
            #{price => 100},
            #{price => 200},
            #{price => 300},
            #{price => nil}
        ]
    }.

quote(<<"OUT">>, _Qty) ->
    {error, out_of_stock};
quote(<<"BROKEN">>, _Qty) ->
    {ok, not_a_quote_tuple};
quote(Sku, Qty) when is_binary(Sku), is_integer(Qty) ->
    {ok, {quote, Sku, Qty * 250}}.

call_typed_bifs(DynamicAtom) ->
    {ok, 50} = f1_order_rules:service_fee(1000, gold),
    {error, unsupported_tier} = f1_order_rules:service_fee(1000, bronze),
    BadAtom = try f1_order_rules:service_fee(1000, DynamicAtom)
              catch error:badarg -> caught_badarg
              end,
    caught_badarg = BadAtom,
    5 = f1_order_rules:slice_prefix_len(<<"hello">>),
    Big = binary:copy(<<"abcdef01">>, 16),
    128 = f1_order_rules:slice_prefix_len(Big),
    42 = f1_order_rules:const_answer(),
    {echo, 77} = f1_order_rules:ctx_tag(77),
    ok.

call_dirty_bifs(Payload) ->
    Cpu = f1_order_rules:dirty_digest_cpu(Payload),
    Io = f1_order_rules:dirty_digest_io(Payload),
    {Cpu, Io}.
"#;

const F1_PROBE_ARITY_MISMATCH_ERL: &str = r#"-module(f1_probe).
-export([quote/1]).

quote(Sku) -> {ok, Sku}.
"#;

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[term(tag = "quote")]
pub struct Quote {
    pub sku: String,
    pub total_cents: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub enum PricingError {
    OutOfStock,
}

#[beam_module("f1_probe")]
pub mod f1_pricing {
    #[import]
    pub fn quote(sku: &str, qty: u64) -> Result<Quote, PricingError>;
}

#[derive(Debug, PartialEq, Eq, Decode)]
struct StrictLineItem {
    price: i64,
}

#[derive(Debug, PartialEq, Eq, Decode)]
struct StrictOrder {
    items: Vec<StrictLineItem>,
}

#[derive(Debug, PartialEq, Eq, Decode)]
struct LenientLineItem {
    price: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, Decode)]
struct LenientOrder {
    items: Vec<LenientLineItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum FeeTier {
    Gold,
    Silver,
    Bronze,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum RuleError {
    UnsupportedTier,
}

#[bif(module = "f1_order_rules", typed)]
pub fn service_fee(net: u64, tier: FeeTier) -> Result<u64, RuleError> {
    match tier {
        FeeTier::Gold => Ok(net / 20),
        FeeTier::Silver => Ok(net / 10),
        FeeTier::Bronze => Err(RuleError::UnsupportedTier),
    }
}

#[bif(module = "f1_order_rules", typed)]
pub fn slice_prefix_len(input: &str) -> usize {
    input.len()
}

#[bif(module = "f1_order_rules", typed)]
pub fn const_answer() -> i64 {
    42
}

#[derive(Debug, PartialEq, Eq, Encode)]
#[term(tag = "echo")]
pub struct EchoTag {
    pub value: i64,
}

#[bif(module = "f1_order_rules", typed)]
pub fn ctx_tag(ctx: &mut BifCtx<'_>, val: i64) -> Result<EchoTag, BifErr> {
    ctx.extra_reds = ctx.extra_reds.saturating_add(1);
    Ok(EchoTag { value: val })
}

#[bif(module = "f1_order_rules", typed, schedule = "dirty_cpu")]
pub fn dirty_digest_cpu(payload: Bytes) -> u64 {
    assert!(
        std::thread::current()
            .name()
            .is_some_and(|n| n.starts_with("dream-typed-dirty-cpu")),
        "dirty_cpu BIF must run on the dirty-cpu worker pool"
    );
    payload.as_slice().iter().fold(0_u64, |acc, &b| {
        acc.wrapping_mul(131).wrapping_add(u64::from(b))
    })
}

#[bif(module = "f1_order_rules", typed, schedule = "dirty_io")]
pub fn dirty_digest_io(payload: Bytes) -> u64 {
    assert!(
        std::thread::current()
            .name()
            .is_some_and(|n| n.starts_with("dream-typed-dirty-io")),
        "dirty_io BIF must run on the dirty-io worker pool"
    );
    payload.len() as u64
}

#[derive(Debug, Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(QuoteReply)]
struct QuoteRequest {
    sku: String,
    quantity: u64,
    hold_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
enum QuoteReply {
    Ok { quote: Quote, seq: u64 },
    Unavailable,
}

#[derive(Debug, Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct DeferSleepRequest {
    sleep_ms: u64,
    tag: u64,
}

#[derive(Debug, Clone, Encode, Decode, Request)]
#[reply(u64)]
struct ReadCallCount;

struct QuotesService {
    completed_quotes: u64,
    in_flight: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
}

impl TypedGenServer for QuotesService {
    type Calls = async_calls![QuoteRequest, DeferSleepRequest, ReadCallCount];
    type Cast = dreamvm_host_runtime::NoMessage;
    type Info = dreamvm_host_runtime::NoMessage;
}

impl AsyncHandleCall<QuoteRequest> for QuotesService {
    async fn handle_call(
        &mut self,
        req: QuoteRequest,
        cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<QuoteReply, Self> {
        let prev = self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.max_concurrent.fetch_max(prev + 1, Ordering::SeqCst);
        if req.hold_ms > 0 {
            cx.sleep(Duration::from_millis(req.hold_ms)).await;
        }
        let res = f1_pricing::apply::quote(cx, &req.sku, req.quantity).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        match res {
            Ok(quote) => {
                self.completed_quotes += 1;
                TypedCallReply::Reply(QuoteReply::Ok {
                    quote,
                    seq: self.completed_quotes,
                })
            }
            Err(_) => TypedCallReply::Reply(QuoteReply::Unavailable),
        }
    }
}

impl AsyncHandleCall<DeferSleepRequest> for QuotesService {
    async fn handle_call(
        &mut self,
        req: DeferSleepRequest,
        _cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::defer(async move {
            tokio::time::sleep(Duration::from_millis(req.sleep_ms)).await;
            req.tag + 1_000
        })
    }
}

impl AsyncHandleCall<ReadCallCount> for QuotesService {
    async fn handle_call(
        &mut self,
        _req: ReadCallCount,
        _cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(self.completed_quotes)
    }
}

fn compile_erl(otp: &dreamvm_test_toolchain::OtpInstallation, name: &str, src: &str) -> Vec<u8> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_path = tmp.path().join(format!("{name}.erl"));
    std::fs::write(&erl_path, src).expect("write .erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(tmp.path())
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed for {name}");
    std::fs::read(tmp.path().join(format!("{name}.beam"))).expect("read .beam")
}

#[tokio::test]
async fn cohort_encode_decode_failure_and_caller_honest_imports_work() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let probe_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ERL);
    let mismatch_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ARITY_MISMATCH_ERL);

    // 1. Boot-time export verification catches MissingModule and ArityMismatch before traffic!
    let bare_vm = Vm::start(VmConfig::new()).await.expect("bare VM");
    let err = bare_vm
        .node()
        .verify_beam_module_exports()
        .expect_err("missing f1_probe must fail verification");
    assert!(
        err.mismatches().iter().any(|m| matches!(
            m,
            BeamExportMismatch::MissingModule { module, .. } if module == "f1_probe"
        )),
        "expected MissingModule for f1_probe, got: {err:?}"
    );
    assert_eq!(bare_vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    let mismatch_vm = Vm::start(VmConfig::new().with_beam_bytes(mismatch_beam))
        .await
        .expect("mismatch VM");
    let err_arity: BeamExportVerificationError = mismatch_vm
        .node()
        .verify_beam_module_exports()
        .expect_err("quote/1 vs quote/2 must fail verification");
    assert!(
        err_arity.mismatches().iter().any(|m| matches!(
            m,
            BeamExportMismatch::ArityMismatch {
                module,
                function,
                expected_arity: 2,
                available_arities,
            } if module == "f1_probe" && function == "quote" && available_arities == &[1]
        )),
        "expected ArityMismatch for f1_probe:quote/2, got: {err_arity:?}"
    );
    assert_eq!(mismatch_vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // 2. Full VM with valid `f1_probe` passes `verify_beam_module_exports`!
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    node.verify_beam_module_exports()
        .expect("f1_probe:quote/2 satisfies #[beam_module]");
    let timeout = Duration::from_secs(5);

    // 3. `BeamCohortEncode`: 0-arity `()`, single 2-tuple `((x, y),)`, single list `(items,)`,
    //    12-tuple, 16-tuple, and pre-encode `ArityMismatch` check!
    let z: i64 = node
        .eval_args(&mfa!("f1_probe", "zero_arity", 0), (), timeout)
        .await
        .expect("0-arity cohort");
    assert_eq!(z, 42);

    let pair_val: i64 = node
        .eval_args(
            &mfa!("f1_probe", "unpack_pair", 1),
            ((7_i64, 9_i64),),
            timeout,
        )
        .await
        .expect("single 2-tuple cohort");
    assert_eq!(pair_val, 709);

    let list_sum: i64 = node
        .eval_args(
            &mfa!("f1_probe", "sum_list", 1),
            (vec![10_i64, 20, 30],),
            timeout,
        )
        .await
        .expect("single list cohort");
    assert_eq!(list_sum, 60);

    let s12: i64 = node
        .eval_args(
            &mfa!("f1_probe", "sum12", 12),
            (
                1_i64, 2_i64, 3_i64, 4_i64, 5_i64, 6_i64, 7_i64, 8_i64, 9_i64, 10_i64, 11_i64,
                12_i64,
            ),
            timeout,
        )
        .await
        .expect("12-tuple cohort");
    assert_eq!(s12, 78);

    let s16: i64 = node
        .eval_args(
            &mfa!("f1_probe", "sum16", 16),
            (
                1_i64, 2_i64, 3_i64, 4_i64, 5_i64, 6_i64, 7_i64, 8_i64, 9_i64, 10_i64, 11_i64,
                12_i64, 13_i64, 14_i64, 15_i64, 16_i64,
            ),
            timeout,
        )
        .await
        .expect("16-tuple cohort");
    assert_eq!(s16, 136);

    let arity_err = node
        .eval_args::<i64, _>(&mfa!("f1_probe", "sum2", 3), (1_i64, 2_i64), timeout)
        .await
        .expect_err("arity mismatch caught before encoding");
    assert!(matches!(
        arity_err,
        EvalError::ArityMismatch {
            expected: 3,
            got: 2,
            ..
        }
    ));

    // 4. Borrowed `&str`, `&[u8]`, and `&Fun` cohort inputs on `AsyncCtx`, `CallbackCtx`, and `Fiber`!
    let fun_len: Fun<(String,), usize> =
        node.fun(|(s,): (String,)| s.len() * 10).expect("node.fun");
    let async_res: (usize, usize, usize) = node
        .with_process(async |proc| {
            let local_s = String::from("borrowed_hello");
            let local_b = vec![1_u8, 2, 3, 4];
            let q = f1_pricing::apply::quote(proc, local_s.as_str(), 4)
                .await
                .expect("f1_pricing::apply::quote");
            assert_eq!(
                q,
                Quote {
                    sku: "borrowed_hello".to_owned(),
                    total_cents: 1_000,
                }
            );
            proc.apply_typed_caught(
                &mfa!("f1_probe", "borrow_echo", 3),
                (local_s.as_str(), local_b.as_slice(), &fun_len),
            )
            .await
            .expect("apply_typed_caught borrowed cohort")
        })
        .await
        .expect("with_process");
    assert_eq!(async_res, (14, 4, 140));

    // Verify `CallbackCtx::apply_typed_caught` inside `node.fun_async`:
    let cb_fun = node
        .fun_async(|cx: CallbackCtx, (sku,): (String,)| async move {
            let s: i64 = cx
                .apply_typed_caught(&mfa!("f1_probe", "sum2", 2), (sku.len() as i64, 100_i64))
                .await?;
            Ok::<_, CallbackError>(s)
        })
        .expect("fun_async");
    let cb_val: i64 = node
        .eval_args(
            &mfa!("erlang", "apply", 2),
            (&cb_fun, vec!["abcde".to_owned()]),
            timeout,
        )
        .await
        .expect("eval_args fun_async");
    assert_eq!(cb_val, 105);

    // Verify `Fiber::apply_typed_caught` and `f1_pricing::fiber::quote`:
    let (_fiber_proc, fiber_receipt) = node
        .spawn_monitored(ProcessSpec::fiber(|fiber| {
            let local_sku = String::from("FIBER-SKU");
            let q = f1_pricing::fiber::quote(fiber, local_sku.as_str(), 2)
                .expect("f1_pricing::fiber::quote");
            assert_eq!(q.total_cents, 500);
            let dom_err =
                f1_pricing::fiber::quote(fiber, "OUT", 1).expect_err("domain error in fiber");
            assert!(matches!(
                dom_err,
                ImportError::Domain(PricingError::OutOfStock)
            ));
            let s: i64 = fiber
                .apply_typed_caught(&mfa!("f1_probe", "sum2", 2), (21_i64, 21_i64))
                .expect("fiber apply_typed_caught");
            assert_eq!(s, 42);
            Ok(())
        }))
        .await
        .expect("spawn fiber");
    let exit_reason = fiber_receipt.wait().await.expect("fiber wait");
    assert_eq!(exit_reason.as_atom().unwrap().as_str(), "normal");

    // 5. `f1_pricing::eval::quote`: `Ok`, `Domain`, and `ResultDecode`!
    let ok_q = f1_pricing::eval::quote(&node, "EVAL-SKU", 3, timeout)
        .await
        .expect("eval::quote ok");
    assert_eq!(ok_q.total_cents, 750);

    let dom = f1_pricing::eval::quote(&node, "OUT", 3, timeout)
        .await
        .expect_err("eval::quote domain err");
    assert!(matches!(dom, ImportError::Domain(PricingError::OutOfStock)));

    let broken = f1_pricing::eval::quote(&node, "BROKEN", 3, timeout)
        .await
        .expect_err("eval::quote result decode err");
    match broken {
        ImportError::ResultDecode(df) => {
            let raw_tup: (Atom, Atom) = df.fallback_decode().expect("fallback decode raw return");
            assert_eq!(raw_tup.0.as_str(), "ok");
            assert_eq!(raw_tup.1.as_str(), "not_a_quote_tuple");
        }
        other => panic!("expected ImportError::ResultDecode, got {other:?}"),
    }

    // 6. Source-preserving `DecodeFailure` at `.items[3].price` without re-running side effects!
    let init_ok: Atom = node
        .eval_args(&mfa!("f1_probe", "init_side_effect_ets", 0), (), timeout)
        .await
        .expect("init_side_effect_ets");
    assert_eq!(init_ok.as_str(), "ok");

    let corrupt_err = node
        .eval_args::<StrictOrder, _>(
            &mfa!("f1_probe", "mutate_and_return_corrupt_order", 0),
            (),
            timeout,
        )
        .await
        .expect_err("corrupt order must fail StrictOrder decode");
    let df: DecodeFailure = match corrupt_err {
        EvalError::ResultDecode(df) => df,
        other => panic!("expected EvalError::ResultDecode, got {other:?}"),
    };
    assert_eq!(df.path(), ".items[3].price");
    assert_eq!(
        df.to_string(),
        "expected i64 at .items[3].price, got atom 'nil'"
    );
    let recovered: LenientOrder = df
        .fallback_decode()
        .expect("fallback decode from retained raw_term");
    assert_eq!(
        recovered.items,
        vec![
            LenientLineItem { price: Some(100) },
            LenientLineItem { price: Some(200) },
            LenientLineItem { price: Some(300) },
            LenientLineItem { price: None },
        ]
    );
    let runs: i64 = node
        .eval_args(&mfa!("f1_probe", "side_effect_count", 0), (), timeout)
        .await
        .expect("side_effect_count");
    assert_eq!(
        runs, 1,
        "side-effecting BEAM function ran exactly once before fallback_decode!"
    );

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}

#[tokio::test]
async fn async_handle_call_defer_spawn_monitored_vm_run_and_typed_bif_work() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let probe_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ERL);
    let make_cfg = || {
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam.clone())
    };

    // 1. Verify `Vm::run` drains cleanly on early `?` `Err` return!
    let (early_res, early_stop) = Vm::run(make_cfg(), async |_node| -> Result<(), &'static str> {
        Err("early_abort")
    })
    .await
    .expect("Vm::run boots");
    assert_eq!(early_res, Err("early_abort"));
    assert_eq!(early_stop, ShutdownOutcome::Drained);

    // Also verify `dreamvm::CoreVm::run` drains cleanly on both `Ok` and `Err`:
    let (core_ok, core_stop) = dreamvm::CoreVm::run(dreamvm::CoreVmConfig::default(), |_vm| {
        Ok::<i64, &'static str>(99)
    });
    assert_eq!(core_ok, Ok(99));
    assert_eq!(core_stop, dreamvm::CoreVmShutdownOutcome::Drained);

    // 2. Run full suite inside `Vm::run` (`Ok` path -> `ShutdownOutcome::Drained`):
    let (body_res, stop_res) = Vm::run(make_cfg(), async |node: Node| -> Result<u64, String> {
        let timeout = Duration::from_secs(5);

        // A. Serialized `AsyncHandleCall` (`0` concurrent interleaving across `.await`)
        //    + concurrent `TypedCallReply::defer(fut)` releasing `&mut self` immediately!
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let inf_c = Arc::clone(&in_flight);
        let max_c = Arc::clone(&max_concurrent);
        let svc = node
            .spawn_service(ServiceSpec::typed(move || QuotesService {
                completed_quotes: 0,
                in_flight: Arc::clone(&inf_c),
                max_concurrent: Arc::clone(&max_c),
            }))
            .await
            .map_err(|e| e.to_string())?;

        let svc_a = svc.clone();
        let svc_b = svc.clone();
        let (r1, r2) = tokio::join!(
            svc_a.call(
                QuoteRequest {
                    sku: "ITEM-A".to_owned(),
                    quantity: 2,
                    hold_ms: 25,
                },
                timeout,
            ),
            svc_b.call(
                QuoteRequest {
                    sku: "ITEM-B".to_owned(),
                    quantity: 4,
                    hold_ms: 25,
                },
                timeout,
            ),
        );
        let r1 = r1.map_err(|e| e.to_string())?;
        let r2 = r2.map_err(|e| e.to_string())?;
        assert_eq!(
            max_concurrent.load(Ordering::SeqCst),
            1,
            "AsyncHandleCall must never interleave concurrent turns!"
        );
        assert!(matches!(r1, QuoteReply::Ok { .. }));
        assert!(matches!(r2, QuoteReply::Ok { .. }));

        // Now start a 120ms deferred reply AND immediately send `ReadCallCount`:
        // `ReadCallCount` must complete while `DeferSleepRequest` is still sleeping!
        let svc_defer = svc.clone();
        let defer_task = tokio::spawn(async move {
            svc_defer
                .call(
                    DeferSleepRequest {
                        sleep_ms: 120,
                        tag: 7,
                    },
                    timeout,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let t0 = Instant::now();
        let count_now = svc
            .call(ReadCallCount, timeout)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(count_now, 2);
        assert!(
            t0.elapsed() < Duration::from_millis(90),
            "TypedCallReply::defer must release &mut self immediately so subsequent calls do not wait"
        );
        let defer_out = defer_task
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        assert_eq!(defer_out, 1_007);

        // B. `spawn_monitored` (`BirthMonitorReceipt`): 100 sub-microsecond immediate-exit children
        //    with `0` `noproc` race, plus dropping receipt demonitors without killing a live child!
        for _ in 0..100 {
            let (_child, receipt) = node
                .spawn_monitored(ProcessSpec::async_task(|mut ctx| async move {
                    ctx.ready();
                    Err(FiberExit::stop("flash_exit"))
                }))
                .await
                .map_err(|e| e.to_string())?;
            let down = receipt
                .wait_timeout(timeout)
                .await
                .map_err(|e| e.to_string())?;
            assert_eq!(
                down.as_atom(),
                Some(Atom::known("flash_exit")),
                "BirthMonitorReceipt must observe exact exit reason, never noproc"
            );
        }

        let (live_svc, live_receipt) = node
            .spawn_service_monitored(ServiceSpec::typed(move || QuotesService {
                completed_quotes: 77,
                in_flight: Arc::new(AtomicUsize::new(0)),
                max_concurrent: Arc::new(AtomicUsize::new(0)),
            }))
            .await
            .map_err(|e| e.to_string())?;
        drop(live_receipt);
        let still_alive_count = live_svc
            .call(ReadCallCount, timeout)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(
            still_alive_count, 77,
            "dropping BirthMonitorReceipt must demonitor cleanly without killing the child"
        );

        // C. `#[bif(typed)]` normal + `dirty_cpu` / `dirty_io`:
        let dyn_atom = node
            .intern_atom("f1_unknown_tier_probe")
            .map_err(|e| e.to_string())?;
        let atoms_before = node
            .eval_args::<u64, _>(
                &mfa!("erlang", "system_info", 1),
                (Atom::known("atom_count"),),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        let bif_ok: Atom = node
            .eval_args(
                &mfa!("f1_probe", "call_typed_bifs", 1),
                (dyn_atom,),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(bif_ok.as_str(), "ok");
        let atoms_after = node
            .eval_args::<u64, _>(
                &mfa!("erlang", "system_info", 1),
                (Atom::known("atom_count"),),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(
            atoms_before, atoms_after,
            "#[bif(typed)] enum decoding must not intern new atoms"
        );

        let payload = Bytes::from(vec![10_u8, 20, 30, 40, 50]);
        let expected_cpu = payload
            .as_slice()
            .iter()
            .fold(0_u64, |acc, &b| acc.wrapping_mul(131).wrapping_add(u64::from(b)));
        let (got_cpu, got_io): (u64, u64) = node
            .eval_args(&mfa!("f1_probe", "call_dirty_bifs", 1), (payload,), timeout)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(got_cpu, expected_cpu);
        assert_eq!(got_io, 5);

        Ok(still_alive_count)
    })
    .await
    .expect("Vm::run boots");

    assert_eq!(body_res, Ok(77));
    assert_eq!(stop_res, ShutdownOutcome::Drained);
}
