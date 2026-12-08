//! End-to-end Wave F (`Batch F1`) integration suite covering:
//! 1. `EvalArgs` (`()`..`16`-tuples, single-tuple/list disambiguation, pre-encode
//!    arity check, borrowed `&str`/`&[u8]`/`&Fun`, and source-preserving `DecodeFailure`
//!    with `.items[3].price` path formatting without re-running side-effecting BEAM code).
//! 2. Caller-honest `#[beam_module("...")]` (`eval::`, `apply::`, `fiber::` submodules,
//!    `-> Result<Out, DomainErr>`, and boot-time `verify_beam_module_exports`).
//! 3. Lending serialized `AsyncHandleCall<Req>` (`SerializedServiceContext<'_>`) alongside
//!    concurrent `TypedCallReply::defer(fut)`.
//! 4. Atomic `spawn_monitored` (`BirthMonitorReceipt`, `0` `noproc` race on immediate exit,
//!    clean demonitor on drop) and `Vm::run` / `dreamvm_host_runtime::core_vm::VmIsolate::run` bounded shutdown on
//!    both `Ok` and early `?` `Err`.
//! 5. Zero-ceremony `#[bif(typed)]` (inferred arity, zero dynamic atom interning, `&str`
//!    borrows, leading `&mut BifCtx`, and `schedule = "dirty_cpu" | "dirty_io"`).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#![cfg(all(feature = "beam-std", feature = "fiber", feature = "tokio"))]

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifErr};
use dreamvm_host_runtime::{
    AsyncHandleCall, CallbackCtx, CallbackError, EvalError, Fun, Node, ProcessExit, ProcessSpec,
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
    call_dirty_bifs/1,
    spawn_parked_dirty_caller/0,
    kill_and_await/1,
    suspend_and_sync/1,
    verify_identity_roundtrip/2,
    run_core_vm_dirty_roundtrip/1,
    probe_serialized_seq_trace/2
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

spawn_parked_dirty_caller() ->
    spawn(fun() ->
        _ = f1_order_rules:dirty_gated_alloc(),
        ok
    end).

kill_and_await(Pid) ->
    Ref = erlang:monitor(process, Pid),
    true = erlang:exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 3000 ->
        timeout
    end.

suspend_and_sync(Pid) ->
    Parent = self(),
    Suspender = spawn(fun() ->
        Ref = erlang:monitor(process, Pid),
        true = erlang:suspend_process(Pid),
        Parent ! {suspended_ok, self()},
        receive
            {'DOWN', Ref, process, Pid, _} -> ok
        after 10000 ->
            ok
        end
    end),
    receive
        {suspended_ok, Suspender} -> ok
    after 3000 ->
        error(suspend_timeout)
    end.

verify_identity_roundtrip(LocalTriple, RemoteTriple) ->
    {LocalPid, _LocalPort, _LocalRef} = LocalTriple,
    {RemotePid, _RemotePort, _RemoteRef} = RemoteTriple,
    true = is_pid(LocalPid),
    true = is_pid(RemotePid),
    'alpha@127.0.0.1' = node(LocalPid),
    'beta@127.0.0.1' = node(RemotePid),
    {NormLocal, NormRemote} = f1_order_rules:echo_identities(LocalTriple, RemoteTriple),
    true = (NormLocal =:= LocalTriple),
    true = (NormRemote =:= RemoteTriple),
    {DirtyLocal, DirtyRemote} = f1_order_rules:dirty_echo_identities(LocalTriple, RemoteTriple),
    true = (DirtyLocal =:= LocalTriple),
    true = (DirtyRemote =:= RemoteTriple),
    lists:foreach(
        fun(_) ->
            {DL, DR} = f1_order_rules:dirty_echo_identities(LocalTriple, RemoteTriple),
            true = (DL =:= LocalTriple),
            true = (DR =:= RemoteTriple)
        end,
        lists:seq(1, 32)
    ),
    ok.

run_core_vm_dirty_roundtrip(PeerPid) ->
    Res0 = f1_order_rules:mint_val_resource(777),
    {MintedAtom, OutVal, Res1, OutPeer} =
        f1_order_rules:dirty_standalone_roundtrip(silver, Res0, PeerPid),
    true = (MintedAtom =:= f1_standalone_minted_atom),
    888 = OutVal,
    888 = f1_order_rules:read_val_resource(Res1),
    true = (OutPeer =:= PeerPid),
    ok.

probe_serialized_seq_trace(VaultPid, ProbeReq) ->
    Self = self(),
    Tracer = spawn(fun() ->
        receive
            {trace, VaultPid, send, {from_sync_cb, _, _} = Msg, To} ->
                Self ! {observed_vault_send, 4242, VaultPid, To, Msg}
        after 3000 ->
            Self ! trace_timeout
        end
    end),
    1 = erlang:trace(VaultPid, true, [send, {tracer, Tracer}]),
    Reply = gen_server:call(VaultPid, ProbeReq, 3000),
    1 = erlang:trace(VaultPid, false, [send]),
    DirectMsg = receive
        {from_sync_cb, SenderPid, TagAtom} -> {SenderPid, TagAtom}
    after 3000 ->
        missing_direct
    end,
    TraceMsg = receive
        {observed_vault_send, Lbl, TracedFrom, TracedTo, TracedPayload} ->
            {Lbl, TracedFrom, TracedTo, TracedPayload};
        trace_timeout ->
            trace_timeout
    after 3000 ->
        trace_timeout
    end,
    {Reply, DirectMsg, TraceMsg}.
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

pub type QuoteResult = Result<Quote, PricingError>;

#[beam_module("f1_probe")]
pub mod f1_pricing {
    #[import]
    pub fn quote(sku: &str, qty: u64) -> QuoteResult;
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
struct ParkedDeferRequest {
    tag: u64,
}

/// The deferred-reply fixtures signal through these so the test observes the
/// exact moments: the deferred future has started, and the test releases it.
/// Each nextest test runs in its own process, so the process-wide statics are
/// test-local state.
static DEFER_STARTED: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static DEFER_RELEASE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

#[derive(Debug, Clone, Encode, Decode, Request)]
#[reply(u64)]
struct ReadCallCount;

struct QuotesService {
    completed_quotes: u64,
    in_flight: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
}

impl TypedGenServer for QuotesService {
    type Calls = async_calls![QuoteRequest, ParkedDeferRequest, ReadCallCount];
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

impl AsyncHandleCall<ParkedDeferRequest> for QuotesService {
    async fn handle_call(
        &mut self,
        req: ParkedDeferRequest,
        _cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::defer(async move {
            DEFER_STARTED.notify_one();
            DEFER_RELEASE.notified().await;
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

#[test]
fn typed_bif_functions_stay_callable_by_their_own_names() {
    assert_eq!(service_fee(200, FeeTier::Gold), Ok(10));
    assert_eq!(
        service_fee(200, FeeTier::Bronze),
        Err(RuleError::UnsupportedTier)
    );
    assert_eq!(slice_prefix_len("abc"), 3);
    assert_eq!(const_answer(), 42);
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
    let borrowed = String::from("borrowed");
    assert_eq!(
        node.eval::<usize>("erlang", "byte_size", (borrowed.as_str(),), timeout)
            .await
            .unwrap(),
        8
    );
    let args = [borrowed.as_str()];
    assert_eq!(
        node.eval_bounded::<usize>(
            "erlang",
            "byte_size",
            args.as_slice(),
            dreamvm_host_runtime::EntryBudget {
                max_reductions: 20_000,
                max_idle: timeout,
            }
        )
        .await
        .unwrap(),
        8
    );

    // 3. `EvalArgs`: 0-arity `()`, single 2-tuple `((x, y),)`, single list `(items,)`,
    //    12-tuple, 16-tuple, and pre-encode `ArityMismatch` check!
    let z: i64 = node
        .eval_mfa(&mfa!("f1_probe", "zero_arity", 0), (), timeout)
        .await
        .expect("0-arity cohort");
    assert_eq!(z, 42);

    let pair_val: i64 = node
        .eval_mfa(
            &mfa!("f1_probe", "unpack_pair", 1),
            ((7_i64, 9_i64),),
            timeout,
        )
        .await
        .expect("single 2-tuple cohort");
    assert_eq!(pair_val, 709);

    let list_sum: i64 = node
        .eval_mfa(
            &mfa!("f1_probe", "sum_list", 1),
            (vec![10_i64, 20, 30],),
            timeout,
        )
        .await
        .expect("single list cohort");
    assert_eq!(list_sum, 60);

    let s12: i64 = node
        .eval_mfa(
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
        .eval_mfa(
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
        .eval_mfa::<i64>(&mfa!("f1_probe", "sum2", 3), (1_i64, 2_i64), timeout)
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
            proc.apply_mfa_caught(
                &mfa!("f1_probe", "borrow_echo", 3),
                (local_s.as_str(), local_b.as_slice(), &fun_len),
            )
            .await
            .expect("apply_mfa_caught borrowed cohort")
        })
        .await
        .expect("with_process");
    assert_eq!(async_res, (14, 4, 140));

    // Verify `CallbackCtx::apply_mfa_caught` inside `node.fun_async`:
    let cb_fun = node
        .fun_async(|cx: CallbackCtx, (sku,): (String,)| async move {
            let s: i64 = cx
                .apply_mfa_caught(&mfa!("f1_probe", "sum2", 2), (sku.len() as i64, 100_i64))
                .await?;
            Ok::<_, CallbackError>(s)
        })
        .expect("fun_async");
    let cb_val: i64 = node
        .eval_mfa(
            &mfa!("erlang", "apply", 2),
            (&cb_fun, vec!["abcde".to_owned()]),
            timeout,
        )
        .await
        .expect("eval_args fun_async");
    assert_eq!(cb_val, 105);

    // Verify `Fiber::apply_mfa_caught` and `f1_pricing::fiber::quote`:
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
                .apply_mfa_caught(&mfa!("f1_probe", "sum2", 2), (21_i64, 21_i64))
                .expect("fiber apply_mfa_caught");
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
        .eval_mfa(&mfa!("f1_probe", "init_side_effect_ets", 0), (), timeout)
        .await
        .expect("init_side_effect_ets");
    assert_eq!(init_ok.as_str(), "ok");

    let corrupt_err = node
        .eval_mfa::<StrictOrder>(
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
        .eval_mfa(&mfa!("f1_probe", "side_effect_count", 0), (), timeout)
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

    // Also verify `dreamvm_host_runtime::core_vm::VmIsolate::run` drains cleanly on both `Ok` and `Err`:
    let (core_ok, core_stop) = dreamvm_host_runtime::core_vm::VmIsolate::run(
        dreamvm_host_runtime::core_vm::VmIsolateConfig::default(),
        |_vm| Ok::<i64, &'static str>(99),
    );
    assert_eq!(core_ok, Ok(99));
    assert_eq!(
        core_stop,
        dreamvm_host_runtime::core_vm::VmIsolateShutdownOutcome::Drained
    );

    // 2. Run full suite inside `Vm::run` (`Ok` path -> `ShutdownOutcome::Drained`):
    let (body_res, stop_outcome) = Vm::run(make_cfg(), async |node: Node| -> Result<u64, String> {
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

        // Now start a deferred reply whose future parks until the test
        // releases it, and issue `ReadCallCount` while it is parked:
        // completing the read there proves `TypedCallReply::defer` released
        // `&mut self` immediately, with no timing window to miss.
        let svc_defer = svc.clone();
        let defer_task =
            tokio::spawn(
                async move { svc_defer.call(ParkedDeferRequest { tag: 7 }, timeout).await },
            );
        tokio::time::timeout(timeout, DEFER_STARTED.notified())
            .await
            .expect("the deferred reply future starts");
        let count_now = svc
            .call(ReadCallCount, timeout)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(
            count_now, 2,
            "the parked deferred reply must not block a subsequent call"
        );
        DEFER_RELEASE.notify_one();
        let defer_out = defer_task
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        assert_eq!(defer_out, 1_007);

        // B. `spawn_monitored` (`BirthMonitorReceipt`): 100 immediate-exit children
        //    each observed with its exact exit reason (`0` `noproc` race), plus
        //    dropping a receipt demonitors without killing a live child!
        for _ in 0..100 {
            let (_child, receipt) = node
                .spawn_monitored(ProcessSpec::async_task(|mut ctx| async move {
                    ctx.ready();
                    Err(ProcessExit::stop("flash_exit"))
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
            .eval_mfa::<u64>(
                &mfa!("erlang", "system_info", 1),
                (Atom::known("atom_count"),),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        let bif_ok: Atom = node
            .eval_mfa(
                &mfa!("f1_probe", "call_typed_bifs", 1),
                (dyn_atom,),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(bif_ok.as_str(), "ok");
        let atoms_after = node
            .eval_mfa::<u64>(
                &mfa!("erlang", "system_info", 1),
                (Atom::known("atom_count"),),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(
            atoms_before, atoms_after,
            "#[bif(typed)] enum decoding must leave the atom count unchanged (no net interning)"
        );

        // The dirty CPU digest is specified independently of the worker's own
        // accumulation loop: for the fixed payload `[10, 20, 30, 40, 50]`,
        // `acc = acc*131 + byte` over `u64` (wrapping) equals `2_990_481_150`.
        // Computing it here again from the worker's formula would validate
        // nothing, so the value is pinned literally.
        let payload = Bytes::from(vec![10_u8, 20, 30, 40, 50]);
        let expected_cpu: u64 = 2_990_481_150;
        let (got_cpu, got_io): (u64, u64) = node
            .eval_mfa(&mfa!("f1_probe", "call_dirty_bifs", 1), (payload,), timeout)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(got_cpu, expected_cpu);
        assert_eq!(got_io, 5);

        Ok(still_alive_count)
    })
    .await
    .expect("Vm::run boots");

    assert_eq!(body_res, Ok(77));
    assert_eq!(stop_outcome, ShutdownOutcome::Drained);
}

// ============================================================================
// Fresh-Eyes Regression Coverage (`[P0-1]`, `[P1-1]`, `[P1-2]`)
// ============================================================================

#[dreamvm_nif::resource(name = "f1_dirty_drop_probe")]
pub struct DirtyDropProbe(pub Arc<AtomicUsize>);

impl Drop for DirtyDropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[dreamvm_nif::resource(name = "f1_dirty_val_probe")]
pub struct DirtyValProbe(pub u64);

struct DirtyGateState {
    entered: bool,
    released: bool,
    finished: bool,
    drops: Arc<AtomicUsize>,
}

struct DirtyGate {
    mu: std::sync::Mutex<DirtyGateState>,
    cv: std::sync::Condvar,
}

static DIRTY_GATE: std::sync::LazyLock<DirtyGate> = std::sync::LazyLock::new(|| DirtyGate {
    mu: std::sync::Mutex::new(DirtyGateState {
        entered: false,
        released: false,
        finished: false,
        drops: Arc::new(AtomicUsize::new(0)),
    }),
    cv: std::sync::Condvar::new(),
});

impl DirtyGate {
    fn reset(&self) -> Arc<AtomicUsize> {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut g = self.mu.lock().unwrap();
        g.entered = false;
        g.released = false;
        g.finished = false;
        g.drops = Arc::clone(&drops);
        drops
    }

    fn wait_entered(&self) {
        let mut g = self.mu.lock().unwrap();
        while !g.entered {
            g = self.cv.wait(g).unwrap();
        }
    }

    fn release(&self) {
        let mut g = self.mu.lock().unwrap();
        g.released = true;
        self.cv.notify_all();
    }

    fn wait_finished(&self) {
        let mut g = self.mu.lock().unwrap();
        while !g.finished {
            g = self.cv.wait(g).unwrap();
        }
    }
}

#[bif(module = "f1_order_rules", typed)]
pub fn current_resources_table_id(env: &mut dreamvm_core_bif::CoreBifEnv<'_, '_, '_>) -> u64 {
    env.resources.table_id() as u64
}

#[bif(module = "f1_order_rules", typed, schedule = "dirty_io")]
pub fn dirty_gated_alloc() -> (dreamvm_nif::Resource<DirtyDropProbe>, Bytes) {
    let drops = {
        let mut g = DIRTY_GATE.mu.lock().unwrap();
        g.entered = true;
        DIRTY_GATE.cv.notify_all();
        while !g.released {
            g = DIRTY_GATE.cv.wait(g).unwrap();
        }
        Arc::clone(&g.drops)
    };
    let res = dreamvm_nif::Resource::new(DirtyDropProbe(drops));
    let payload = Bytes::from(vec![0xAB_u8; 256]);
    {
        let mut g = DIRTY_GATE.mu.lock().unwrap();
        g.finished = true;
        DIRTY_GATE.cv.notify_all();
    }
    (res, payload)
}

#[bif(module = "f1_order_rules", typed)]
pub fn mint_val_resource(val: u64) -> dreamvm_nif::Resource<DirtyValProbe> {
    dreamvm_nif::Resource::new(DirtyValProbe(val))
}

#[bif(module = "f1_order_rules", typed)]
pub fn read_val_resource(res: dreamvm_nif::Resource<DirtyValProbe>) -> Result<u64, BifErr> {
    res.with_value(|v| v.0).map_err(|_| BifErr::BadArg)
}

#[bif(module = "f1_order_rules", typed, schedule = "dirty_cpu")]
pub fn dirty_standalone_roundtrip(
    tier: FeeTier,
    res: dreamvm_nif::Resource<DirtyValProbe>,
    peer: erly_symbols::Pid,
) -> Result<
    (
        Atom,
        u64,
        dreamvm_nif::Resource<DirtyValProbe>,
        erly_symbols::Pid,
    ),
    BifErr,
> {
    if tier != FeeTier::Silver {
        return Err(BifErr::BadArg);
    }
    let val = res.with_value(|v| v.0).map_err(|_| BifErr::BadArg)?;
    let out = val + 111;
    let minted = dreamvm_nif::Resource::new(DirtyValProbe(out));
    Ok((Atom::known("f1_standalone_minted_atom"), out, minted, peer))
}

type IdentityTriple = (erly_symbols::Pid, erly_symbols::Port, erly_symbols::Ref);

fn assert_expected_identities(local: &IdentityTriple, remote: &IdentityTriple) {
    assert_eq!(local.0.node().as_str(), "alpha@127.0.0.1");
    assert_eq!(local.0.creation(), 3);
    assert_eq!(local.1.node().as_str(), "alpha@127.0.0.1");
    assert_eq!(local.1.creation(), 3);
    assert_eq!(local.2.node().as_str(), "alpha@127.0.0.1");
    assert_eq!(local.2.creation(), 3);

    assert_eq!(remote.0.node().as_str(), "beta@127.0.0.1");
    assert_eq!(remote.0.creation(), 7);
    assert_eq!(remote.1.node().as_str(), "beta@127.0.0.1");
    assert_eq!(remote.1.creation(), 7);
    assert_eq!(remote.2.node().as_str(), "beta@127.0.0.1");
    assert_eq!(remote.2.creation(), 7);
}

#[bif(module = "f1_order_rules", typed)]
pub fn echo_identities(
    local: IdentityTriple,
    remote: IdentityTriple,
) -> (IdentityTriple, IdentityTriple) {
    assert_expected_identities(&local, &remote);
    (local, remote)
}

#[bif(module = "f1_order_rules", typed, schedule = "dirty_cpu")]
pub fn dirty_echo_identities(
    local: IdentityTriple,
    remote: IdentityTriple,
) -> (IdentityTriple, IdentityTriple) {
    assert_expected_identities(&local, &remote);
    (local, remote)
}

#[tokio::test]
async fn dirty_typed_bif_killed_caller_cleanup_and_standalone_core_vm_fallback() {
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_word::{AtomTable, FrozenAtomBase, NodeIdentityTable, RawWord};
    use dreamvm_nif::core_codec::{BeamDecode as _, BifCtxSink, TurnByteScratch};
    use dreamvm_nif::typed_bif::{
        TypedBifNodeCtx, in_flight_dirty_bif_count, make_typed_bif_decoder,
    };

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let probe_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ERL);

    // Part 1 (`[P0-1]` Bug A): killed caller while Running AND while Finished(outcome) in `vm.in_flight`
    // must never leak `DirtyCallSlot`, `RefcBin`, or `Resource<DirtyDropProbe>`!
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);
    let res_key = node
        .eval_mfa::<u64>(
            &mfa!("f1_order_rules", "current_resources_table_id", 0),
            (),
            timeout,
        )
        .await
        .expect("current_resources_table_id") as usize;
    assert_eq!(in_flight_dirty_bif_count(res_key), 0);

    // Scenario A1: caller is killed with `exit(Pid, kill)` WHILE the dirty worker is still running.
    let drops_a1 = DIRTY_GATE.reset();
    let caller_a1: erly_symbols::Pid = node
        .eval_mfa(
            &mfa!("f1_probe", "spawn_parked_dirty_caller", 0),
            (),
            timeout,
        )
        .await
        .expect("spawn_parked_dirty_caller A1");
    tokio::task::spawn_blocking(|| DIRTY_GATE.wait_entered())
        .await
        .expect("wait_entered A1");
    assert_eq!(
        in_flight_dirty_bif_count(res_key),
        1,
        "parked caller must register 1 Running slot in vm.in_flight"
    );

    let down_reason_a1: Atom = node
        .eval_mfa(
            &mfa!("f1_probe", "kill_and_await", 1),
            (caller_a1,),
            timeout,
        )
        .await
        .expect("kill_and_await A1");
    assert_eq!(down_reason_a1.as_str(), "killed");
    assert_eq!(
        in_flight_dirty_bif_count(res_key),
        0,
        "on_actor_exit_dirty_bif must immediately remove Running slot on kill"
    );

    DIRTY_GATE.release();
    tokio::task::spawn_blocking(|| DIRTY_GATE.wait_finished())
        .await
        .expect("wait_finished A1");
    let wait_drop_deadline = Instant::now() + Duration::from_secs(2);
    while drops_a1.load(Ordering::SeqCst) == 0 && Instant::now() < wait_drop_deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(in_flight_dirty_bif_count(res_key), 0);
    assert_eq!(
        drops_a1.load(Ordering::SeqCst),
        1,
        "unclaimed dirty Resource<DirtyDropProbe> must drop & finalize without leaking"
    );

    // Scenario A2: suspend caller while parked in `AwaitDirty`, let worker finish so
    // `DirtyCallSlot::Finished(outcome)` sits in `vm.in_flight`, then `exit(Pid, kill)`!
    let drops_a2 = DIRTY_GATE.reset();
    let caller_a2: erly_symbols::Pid = node
        .eval_mfa(
            &mfa!("f1_probe", "spawn_parked_dirty_caller", 0),
            (),
            timeout,
        )
        .await
        .expect("spawn_parked_dirty_caller A2");
    tokio::task::spawn_blocking(|| DIRTY_GATE.wait_entered())
        .await
        .expect("wait_entered A2");
    let _: Atom = node
        .eval_mfa(
            &mfa!("f1_probe", "suspend_and_sync", 1),
            (caller_a2.clone(),),
            timeout,
        )
        .await
        .expect("suspend_and_sync A2");

    DIRTY_GATE.release();
    tokio::task::spawn_blocking(|| DIRTY_GATE.wait_finished())
        .await
        .expect("wait_finished A2");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        in_flight_dirty_bif_count(res_key),
        1,
        "suspended caller holds Finished(outcome) in vm.in_flight before kill"
    );
    assert_eq!(drops_a2.load(Ordering::SeqCst), 0);

    let down_reason_a2: Atom = node
        .eval_mfa(
            &mfa!("f1_probe", "kill_and_await", 1),
            (caller_a2,),
            timeout,
        )
        .await
        .expect("kill_and_await A2");
    assert_eq!(down_reason_a2.as_str(), "killed");
    assert_eq!(
        in_flight_dirty_bif_count(res_key),
        0,
        "killing caller with Finished(outcome) in vm.in_flight must leave 0 leaked entries"
    );
    assert_eq!(
        drops_a2.load(Ordering::SeqCst),
        1,
        "on_actor_exit must drop & finalize Resource<DirtyDropProbe> held inside Finished(outcome)"
    );
    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);

    // Part 2 (`[P0-1]` Bug B.1): direct standalone `CoreBifEnv` seeded with a custom non-bootstrap
    // `FrozenAtomBase`, dynamic delta atoms, `SharedColdResourceTable`, and `NodeIdentityTable`!
    let mut custom_frozen_names: Vec<String> = FrozenAtomBase::bootstrap()
        .iter()
        .map(|(_, boot_name)| boot_name.to_owned())
        .collect();
    for extra in ["custom_bundle_first_atom", "silver", "gold"] {
        if !custom_frozen_names.iter().any(|s| s == extra) {
            custom_frozen_names.push(extra.to_owned());
        }
    }
    let custom_base =
        Arc::new(FrozenAtomBase::from_ordered_atoms(custom_frozen_names).expect("custom base"));
    assert!(
        FrozenAtomBase::bootstrap().lookup("silver").is_none()
            && custom_base.lookup("silver").is_some(),
        "silver sits inside custom FrozenAtomBase above bootstrap"
    );
    let standalone_atoms = AtomTable::with_frozen_base(custom_base);
    let _delta_pre = standalone_atoms.intern("preexisting_delta_atom");
    let standalone_nodes = Arc::new(NodeIdentityTable::new());
    standalone_nodes.set_local("standalone@127.0.0.1", 5);
    standalone_atoms.attach_node_table(Arc::clone(&standalone_nodes));
    let standalone_res = SharedColdResourceTable::new();
    assert!(
        standalone_atoms
            .lookup("f1_standalone_minted_atom")
            .is_none(),
        "minted atom is not yet in standalone_atoms before dirty BIF call"
    );

    let remote_peer = erly_symbols::Pid::new(Atom::known("peer@127.0.0.1"), 9, 2, 4);
    let bif_fn = inventory::iter::<dreamvm_core_bif::CoreBifRegistration>
        .into_iter()
        .find(|r| {
            r.module == "f1_order_rules"
                && r.function == "dirty_standalone_roundtrip"
                && r.arity == 3
        })
        .expect("find dirty_standalone_roundtrip/3 registration")
        .func;
    let mut owner = RegionOwner::with_capacity(128, 16);
    let raw_ret = owner
        .with_bif_ctx(|bctx| {
            let (a0, a1, a2) = {
                let mut sink = BifCtxSink::new(bctx, &standalone_atoms)
                    .with_shared_cold_table(&standalone_res)
                    .with_node_table(&standalone_nodes)
                    .with_local_node("standalone@127.0.0.1", 5);
                let w0 = sink.encode_val(&FeeTier::Silver).expect("encode tier");
                let w1 = sink
                    .encode_val(&dreamvm_nif::Resource::new(DirtyValProbe(777)))
                    .expect("encode resource");
                let w2 = sink.encode_val(&remote_peer).expect("encode remote pid");
                (w0, w1, w2)
            };
            let mut env = dreamvm_core_bif::CoreBifEnv::with_defaults(
                bctx,
                RawWord::pid(1, 0),
                &standalone_atoms,
                dreamvm_core_bif::registry::fallback_ets_registry(),
            );
            env.resources = &standalone_res;
            let ret = bif_fn(&mut env, &[a0, a1, a2]);
            ret.into_result()
                .expect("standalone dirty BIF succeeded")
                .raw()
        })
        .map(|(w, _)| w)
        .expect("with_bif_ctx");

    assert!(
        standalone_atoms
            .lookup("f1_standalone_minted_atom")
            .is_some(),
        "dirty BIF return value atom must be remapped & interned into env.atoms"
    );
    owner
        .with_turn_read(raw_ret, |read, bw| {
            let scratch = TurnByteScratch::new();
            let node_ctx = TypedBifNodeCtx::from_atoms(&standalone_atoms);
            let dec = make_typed_bif_decoder(
                read,
                &standalone_atoms,
                &standalone_res,
                &scratch,
                &node_ctx,
            );
            let (atom_out, num_out, res_out, pid_out): (
                Atom,
                u64,
                dreamvm_nif::Resource<DirtyValProbe>,
                erly_symbols::Pid,
            ) = <_>::decode_beam(&dec, bw).expect("decode standalone dirty tuple");
            assert_eq!(atom_out.as_str(), "f1_standalone_minted_atom");
            assert_eq!(num_out, 888);
            assert_eq!(res_out.with_value(|v| v.0).expect("live resource"), 888);
            assert_eq!(pid_out, remote_peer);
            assert_eq!(pid_out.creation(), 4);
        })
        .expect("with_turn_read");

    // Part 3 (`[P0-1]` Bug B.2): `dreamvm_host_runtime::core_vm::VmIsolate` end-to-end execution of dirty `#[bif(typed)]`!
    let mut core_vm = dreamvm_host_runtime::core_vm::VmIsolate::new();
    core_vm
        .load_bytes(&probe_beam, "f1_probe")
        .expect("load f1_probe into VmIsolate");
    let peer_etf = erly_etf::Term::Pid(remote_peer);
    let outcome = core_vm
        .run_scheduled_etf("f1_probe", "run_core_vm_dirty_roundtrip", &[peer_etf])
        .expect("VmIsolate run_core_vm_dirty_roundtrip");
    assert_eq!(
        outcome,
        dreamvm_host_runtime::core_vm::ExecOutcome::Value(erly_etf::Term::Atom(Atom::known("ok")))
    );
}

#[tokio::test]
async fn typed_bif_preserves_named_local_and_remote_identities_normal_and_dirty() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let probe_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ERL);

    let vm = Vm::start(
        VmConfig::new()
            .node_name("alpha@127.0.0.1")
            .creation(3)
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam),
    )
    .await
    .expect("named VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);

    let local_pid = erly_symbols::Pid::new(Atom::known("alpha@127.0.0.1"), 5, 0, 3);
    let local_port = erly_symbols::Port::new(Atom::known("alpha@127.0.0.1"), 11, 3);
    let local_ref =
        erly_symbols::Ref::new(Atom::known("alpha@127.0.0.1"), 3, &[101, 202, 303]).expect("ref");

    let remote_pid = erly_symbols::Pid::new(Atom::known("beta@127.0.0.1"), 19, 2, 7);
    let remote_port = erly_symbols::Port::new(Atom::known("beta@127.0.0.1"), 23, 7);
    let remote_ref =
        erly_symbols::Ref::new(Atom::known("beta@127.0.0.1"), 7, &[404, 505, 606]).expect("ref");

    let local_triple: IdentityTriple = (local_pid, local_port, local_ref);
    let remote_triple: IdentityTriple = (remote_pid, remote_port, remote_ref);

    let res: Atom = node
        .eval_mfa(
            &mfa!("f1_probe", "verify_identity_roundtrip", 2),
            (local_triple, remote_triple),
            timeout,
        )
        .await
        .expect("verify_identity_roundtrip");
    assert_eq!(res.as_str(), "ok");

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}

#[derive(Debug, Clone, Encode, Decode, Request)]
#[reply(u64)]
enum AsyncVaultCall {
    #[term(rename = "bump_and_hibernate")]
    BumpAndHibernate(u64),
    #[term(rename = "read_rev")]
    ReadRev,
    #[term(rename = "mark_sensitive")]
    MarkSensitive,
    #[term(rename = "stop_and_notify")]
    StopAndNotify(erly_symbols::Pid),
}

#[derive(Debug, Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct SyncVaultSendProbe {
    observer: erly_symbols::Pid,
}

#[derive(Debug, Clone, Encode, Decode)]
enum VaultCast {
    #[term(rename = "notify_and_hibernate")]
    NotifyAndHibernate(erly_symbols::Pid),
}

#[derive(Debug, Clone, Encode, Decode)]
struct VaultInfoNotify(erly_symbols::Pid);

#[derive(Clone, Default)]
struct VaultStats {
    hibernations: Arc<AtomicUsize>,
    resumes: Arc<AtomicUsize>,
    term_observer: Arc<std::sync::Mutex<Option<erly_symbols::Pid>>>,
}

struct DormantVault {
    public_rev: u64,
    api_secret: String,
    stats: VaultStats,
}

#[derive(dreamvm_nif::Inspect)]
struct VaultAsyncService {
    public_rev: u64,
    #[inspect(redact)]
    api_secret: String,
    #[inspect(skip)]
    stats: VaultStats,
}

impl TypedGenServer for VaultAsyncService {
    type Calls = dreamvm_host_runtime::calls![
        dreamvm_host_runtime::AsyncCall<AsyncVaultCall>,
        SyncVaultSendProbe
    ];
    type Cast = VaultCast;
    type Info = VaultInfoNotify;

    fn handle_cast(
        &mut self,
        msg: Self::Cast,
        ctx: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        match msg {
            VaultCast::NotifyAndHibernate(obs) => {
                ctx.send(obs, (Atom::known("from_cast"), ctx.pid()))
                    .expect("cast send");
                dreamvm_host_runtime::TypedAction::Hibernate
            }
        }
    }

    fn handle_info(
        &mut self,
        msg: Self::Info,
        ctx: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> dreamvm_host_runtime::TypedAction<Self> {
        ctx.send(msg.0, (Atom::known("from_info"), ctx.pid()))
            .expect("info send");
        dreamvm_host_runtime::TypedAction::Continue
    }

    fn terminate(
        self,
        _reason: dreamvm_nif::core_codec::OwnedTerm,
        ctx: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) {
        if let Some(obs) = self.stats.term_observer.lock().unwrap().clone() {
            let _ = ctx.send(obs, (Atom::known("from_terminate"), ctx.pid()));
        }
    }

    fn inspect(&self) -> Option<&dyn dreamvm_nif::DynInspect> {
        Some(self)
    }
}

impl dreamvm_host_runtime::TypedHibernate for VaultAsyncService {
    type Dormant = DormantVault;

    fn hibernate(self) -> Self::Dormant {
        self.stats.hibernations.fetch_add(1, Ordering::SeqCst);
        DormantVault {
            public_rev: self.public_rev,
            api_secret: self.api_secret,
            stats: self.stats,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self, dreamvm_nif::core_codec::OwnedTerm> {
        dormant.stats.resumes.fetch_add(1, Ordering::SeqCst);
        Ok(Self {
            public_rev: dormant.public_rev,
            api_secret: dormant.api_secret,
            stats: dormant.stats,
        })
    }
}

impl dreamvm_host_runtime::HandleCall<SyncVaultSendProbe> for VaultAsyncService {
    fn handle_call(
        &mut self,
        req: SyncVaultSendProbe,
        ctx: &mut dreamvm_host_runtime::ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        self.public_rev += 1;
        ctx.send(
            req.observer,
            (
                Atom::known("from_sync_cb"),
                ctx.pid(),
                Atom::known("sync_call"),
            ),
        )
        .expect("sync handle_call send");
        TypedCallReply::Reply(self.public_rev)
    }
}

impl AsyncHandleCall<AsyncVaultCall> for VaultAsyncService {
    async fn handle_call(
        &mut self,
        req: AsyncVaultCall,
        cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        match req {
            AsyncVaultCall::BumpAndHibernate(delta) => {
                self.public_rev += delta;
                TypedCallReply::ReplyHibernate(self.public_rev)
            }
            AsyncVaultCall::ReadRev => TypedCallReply::Reply(self.public_rev),
            AsyncVaultCall::MarkSensitive => {
                let prev: bool = cx
                    .apply_mfa_caught(
                        &mfa!("erlang", "process_flag", 2),
                        (Atom::known("sensitive"), true),
                    )
                    .await
                    .expect("process_flag(sensitive, true)");
                TypedCallReply::Reply(u64::from(prev))
            }
            AsyncVaultCall::StopAndNotify(obs) => {
                cx.send(obs, (Atom::known("before_stop"), cx.pid()))
                    .expect("send before stop");
                TypedCallReply::stop(self.public_rev, "normal")
            }
        }
    }
}

#[tokio::test]
async fn serialized_service_preserves_sender_pid_honors_hibernate_and_redacts_sensitive_state() {
    use dreamvm_host_runtime::HibernateAfter;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let probe_beam = compile_erl(&otp, "f1_probe", F1_PROBE_ERL);
    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(5);

    let stats = VaultStats::default();
    let stats_init = stats.clone();
    let vault = node
        .spawn_service(ServiceSpec::hibernating_typed(
            move || VaultAsyncService {
                public_rev: 10,
                api_secret: "sk-live-top-secret".to_owned(),
                stats: stats_init.clone(),
            },
            HibernateAfter::After(Duration::from_millis(30)),
        ))
        .await
        .expect("spawn hibernating serialized service");
    let vault_pid = vault.pid();

    // 1. Verify `ServiceContext::send` inside sync `HandleCall` on a serialized service
    //    preserves `self_pid` as the kernel sender PID (`seq_trace` send event shows `From == vault_pid`)!
    type SeqTraceProbeOut = (
        u64,
        (erly_symbols::Pid, Atom),
        (
            i64,
            erly_symbols::Pid,
            erly_symbols::Pid,
            (Atom, erly_symbols::Pid, Atom),
        ),
    );
    let probe_out: SeqTraceProbeOut = node
        .with_process(async |proc| {
            let caller_pid = proc.pid();
            proc.apply_mfa_caught(
                &mfa!("f1_probe", "probe_serialized_seq_trace", 2),
                (
                    vault_pid.clone(),
                    SyncVaultSendProbe {
                        observer: caller_pid,
                    },
                ),
            )
            .await
            .expect("probe_serialized_seq_trace")
        })
        .await
        .expect("with_process");
    assert_eq!(probe_out.0, 11);
    assert_eq!(probe_out.1, (vault_pid.clone(), Atom::known("sync_call")));
    assert_eq!(probe_out.2.0, 4242);
    assert_eq!(
        probe_out.2.1, vault_pid,
        "TurnSends must emit send from VaultPid, never anonymous nil!"
    );

    // 2. Verify `TypedHibernate`:
    //    (a) Explicit `TypedCallReply::ReplyHibernate`:
    let hib_before = stats.hibernations.load(Ordering::SeqCst);
    let res_before = stats.resumes.load(Ordering::SeqCst);
    let rev_after_hib: u64 = vault
        .call(AsyncVaultCall::BumpAndHibernate(5), timeout)
        .await
        .expect("BumpAndHibernate");
    assert_eq!(rev_after_hib, 16);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(
        stats.hibernations.load(Ordering::SeqCst) > hib_before,
        "ReplyHibernate must compact service into Dormant"
    );
    let rev_resumed: u64 = vault
        .call(AsyncVaultCall::ReadRev, timeout)
        .await
        .expect("ReadRev after ReplyHibernate");
    assert_eq!(rev_resumed, 16);
    assert!(
        stats.resumes.load(Ordering::SeqCst) > res_before,
        "next call must resume service via TypedHibernate::resume"
    );

    //    (b) Explicit `TypedAction::Hibernate` + `ctx.send` from `handle_cast` & `handle_info`:
    node.with_process(async |proc| {
        use dreamvm_host_runtime::Delivery;
        let me = proc.pid();
        let hib_pre_cast = stats.hibernations.load(Ordering::SeqCst);
        vault
            .cast(VaultCast::NotifyAndHibernate(me.clone()))
            .await
            .expect("cast NotifyAndHibernate");
        let Delivery::Info(cast_msg): Delivery<(Atom, erly_symbols::Pid)> =
            proc.recv_timeout(timeout).await.expect("recv from_cast")
        else {
            panic!("expected Delivery::Info for from_cast");
        };
        assert_eq!(cast_msg, (Atom::known("from_cast"), vault_pid.clone()));
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(
            stats.hibernations.load(Ordering::SeqCst) > hib_pre_cast,
            "TypedAction::Hibernate from handle_cast must compact service"
        );

        let res_pre_info = stats.resumes.load(Ordering::SeqCst);
        proc.send(vault_pid.clone(), VaultInfoNotify(me))
            .expect("send info");
        let Delivery::Info(info_msg): Delivery<(Atom, erly_symbols::Pid)> =
            proc.recv_timeout(timeout).await.expect("recv from_info")
        else {
            panic!("expected Delivery::Info for from_info");
        };
        assert_eq!(info_msg, (Atom::known("from_info"), vault_pid.clone()));
        assert!(
            stats.resumes.load(Ordering::SeqCst) > res_pre_info,
            "handle_info must resume Dormant state"
        );
    })
    .await
    .expect("cast/info checks");

    //    (c) Inspect active state BEFORE idle hibernation or `sensitive`:
    #[derive(Debug, PartialEq, Eq, Decode)]
    struct InspectedVault {
        public_rev: u64,
        api_secret: Atom,
    }
    let inspected: InspectedVault = node
        .eval_mfa(
            &mfa!("dreamvm_native", "get_state", 2),
            (vault_pid.clone(), 2_000_i64),
            timeout,
        )
        .await
        .expect("get_state active");
    assert_eq!(
        inspected,
        InspectedVault {
            public_rev: 16,
            api_secret: Atom::known("$redacted"),
        }
    );

    //    (d) Idle `HibernateAfter::After(30ms)`: wait until idle hibernation compacts state!
    let hib_pre_idle = stats.hibernations.load(Ordering::SeqCst);
    let idle_deadline = Instant::now() + Duration::from_secs(2);
    while stats.hibernations.load(Ordering::SeqCst) == hib_pre_idle
        && Instant::now() < idle_deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        stats.hibernations.load(Ordering::SeqCst) > hib_pre_idle,
        "HibernateAfter::After must hibernate idle serialized service"
    );
    let dormant_state: Atom = node
        .eval_mfa(
            &mfa!("dreamvm_native", "get_state", 2),
            (vault_pid.clone(), 2_000_i64),
            timeout,
        )
        .await
        .expect("get_state while dormant");
    assert_eq!(dormant_state, Atom::known("$opaque"));

    // 3. Verify `process_flag(sensitive, true)` redacts `SystemMessage::GetState` (`sys:get_state`,
    //    `dreamvm_native:get_state`, and `dreamvm_native:inspect_state`)!
    let was_sens: u64 = vault
        .call(AsyncVaultCall::MarkSensitive, timeout)
        .await
        .expect("MarkSensitive");
    assert_eq!(was_sens, 0);

    let sys_state: Atom = node
        .eval_mfa(&mfa!("sys", "get_state", 1), (vault_pid.clone(),), timeout)
        .await
        .expect("sys:get_state sensitive");
    assert_eq!(sys_state, Atom::known("$redacted"));

    let native_state: Atom = node
        .eval_mfa(
            &mfa!("dreamvm_native", "get_state", 2),
            (vault_pid.clone(), 2_000_i64),
            timeout,
        )
        .await
        .expect("dreamvm_native:get_state sensitive");
    assert_eq!(native_state, Atom::known("$redacted"));

    let tagged_state: (Atom, Atom) = node
        .eval_mfa(
            &mfa!("dreamvm_native", "inspect_state", 2),
            (vault_pid.clone(), 2_000_i64),
            timeout,
        )
        .await
        .expect("dreamvm_native:inspect_state sensitive");
    assert_eq!(tagged_state, (Atom::known("ok"), Atom::known("$redacted")));

    // 4. Verify `terminate` also flushes `ServiceContext::send` via `TurnSends` before exit:
    let term_pair: ((Atom, erly_symbols::Pid), (Atom, erly_symbols::Pid)) = node
        .with_process(async |proc| {
            use dreamvm_host_runtime::Delivery;
            *stats.term_observer.lock().unwrap() = Some(proc.pid());
            let rev: u64 = vault
                .call(AsyncVaultCall::StopAndNotify(proc.pid()), timeout)
                .await
                .expect("StopAndNotify");
            assert_eq!(rev, 16);
            let Delivery::Info(m1): Delivery<(Atom, erly_symbols::Pid)> =
                proc.recv_timeout(timeout).await.expect("before_stop")
            else {
                panic!("expected Delivery::Info for before_stop");
            };
            let Delivery::Info(m2): Delivery<(Atom, erly_symbols::Pid)> =
                proc.recv_timeout(timeout).await.expect("from_terminate")
            else {
                panic!("expected Delivery::Info for from_terminate");
            };
            (m1, m2)
        })
        .await
        .expect("terminate send check");
    assert_eq!(term_pair.0, (Atom::known("before_stop"), vault_pid.clone()));
    assert_eq!(term_pair.1, (Atom::known("from_terminate"), vault_pid));

    assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
}
