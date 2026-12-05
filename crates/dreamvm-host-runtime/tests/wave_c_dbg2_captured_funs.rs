//! End-to-end Wave C `Batch DBG-2` (Part 2) integration suite for First-Class Captured Rust Funs:
//! - `HDR_CLOSURE` `CLOSURE_FLAG_NATIVE_FUN` (wrapper-free native closures; this suite
//!   exercises arity 1 and the 255-argument boundary).
//! - All 5 constructors (`node.fun` / `cx.fun`, `node.fun_async` same-pid `ActivationStack`
//!   reentry with Tokio `.await` + `cx.apply_caught` preserving `self()`/`pdict`,
//!   `node.fun_mut` with `callback_busy` while running + `callback_poisoned` on panic,
//!   `node.fun_once` with pre-consume `badarity`/`badarg` + `callback_consumed`, and
//!   `node.with_callback_scope` with borrowed `'scope` captures + `callback_closed` after exit).
//! - `is_function/1,2`, `fun_info/1,2` (`{module, dreamvm_native_fun}`), structural equality &
//!   ordering, GC destructor drop, same-VM `term_to_binary` weak `LOCAL_EXT` roundtrip, and
//!   cross-VM remote `callback_unavailable`.

#![forbid(unsafe_code)]
#![cfg(all(feature = "beam-std", feature = "tokio"))]

use std::cell::Cell;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{CallbackCtx, CallbackError, Fun, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::{Bytes, OwnedTerm};
use dreamvm_test_toolchain::output_bounded;
use erly_symbols::Atom;

const FUN_PROBE_ERL: &str = r#"-module(fun_probe).
-export([
    map_with_fun/2,
    inspect_fun_reflection_and_eq/3,
    call_arity_255/1,
    call_async_with_pdict/2,
    double_it/1,
    test_fun_mut_recursion_and_poison/2,
    test_fun_mut_close_precedence/3,
    test_fun_once_semantics/1,
    stash_in_persistent_term_and_call/1,
    call_stashed_persistent_term/0,
    verify_young_roots_across_large_sync_return/1,
    call_scoped_f1/2,
    call_scoped_f2/2,
    test_t2b_roundtrip/1,
    decode_and_call_caught/1,
    pid_roundtrip/1,
    alloc_then_fail/1
]).

map_with_fun(F, List) ->
    lists:map(F, List).

inspect_fun_reflection_and_eq(F1, F1Clone, F2) ->
    true = is_function(F1),
    true = is_function(F1, 1),
    false = is_function(F1, 2),
    {type, local} = erlang:fun_info(F1, type),
    {module, dreamvm_native_fun} = erlang:fun_info(F1, module),
    {arity, 1} = erlang:fun_info(F1, arity),
    %% A second encoding of the same Rust closure must compare identical.
    true = (F1 =:= F1Clone),
    DistinctNeq = (F1 =/= F2),
    OrdConsistent = ((F1 < F2) xor (F2 < F1)),
    true = DistinctNeq andalso OrdConsistent,
    ok.

call_arity_255(F255) ->
    true = is_function(F255, 255),
    Args = lists:seq(1, 255),
    erlang:apply(F255, Args).

double_it(X) ->
    {erlang:self(), erlang:get(trace_tag), X * 2}.

call_async_with_pdict(AsyncFun, Input) ->
    erlang:put(trace_tag, <<"same_pid_verified">>),
    CallerPid = erlang:self(),
    {ChildPid, TagFromChild, Computed} = AsyncFun(Input),
    true = (CallerPid =:= ChildPid),
    <<"same_pid_verified">> = TagFromChild,
    Computed.

test_fun_mut_recursion_and_poison(MutRec, MutPanic) ->
    %% 1. Normal call increments state. `recurse` makes the body call the same
    %% fun from another process while it runs, which raises `error:callback_busy`:
    1 = MutRec(normal),
    BusyCaught = try MutRec(recurse) catch error:callback_busy -> ok end,
    ok = BusyCaught,
    %% State was NOT poisoned by `callback_busy` — subsequent normal call still works!
    2 = MutRec(normal),

    %% 2. Panicking inside `fun_mut` raises `{rust_panic, _}` and marks state `callback_poisoned`:
    PanicCaught = try MutPanic(boom) catch error:{rust_panic, _} -> ok end,
    ok = PanicCaught,
    PoisonCaught = try MutPanic(normal) catch error:callback_poisoned -> ok end,
    ok = PoisonCaught,
    ok.

test_fun_mut_close_precedence(ClosesThenPanics, Closed, ClosesThenCalls) ->
    %% A close requested while the body runs survives that body's panic:
    ok = try ClosesThenPanics(boom) catch error:{rust_panic, _} -> ok end,
    ok = try ClosesThenPanics(boom) catch error:callback_closed -> ok end,
    %% A call made after the running body closed its own fun is refused as closed:
    ok = try ClosesThenCalls(self_call) catch error:callback_closed -> ok end,
    %% A closed fun refuses before it decodes its arguments:
    ok = try Closed(not_an_atom) catch error:callback_closed -> ok end,
    ok = try Closed(1) catch error:callback_closed -> ok end,
    ok.

test_fun_once_semantics(OnceFun) ->
    %% Wrong arity (`badarity`) and wrong type (`badarg`) MUST NOT consume `OnceFun`!
    BadArity = try OnceFun(1, 2) catch error:{badarity, _} -> ok end,
    ok = BadArity,
    BadArg = try OnceFun(not_an_integer) catch error:badarg -> ok end,
    ok = BadArg,
    %% First valid call consumes the `FnOnce` body:
    142 = OnceFun(42),
    %% Subsequent call raises `error:callback_consumed`:
    Consumed = try OnceFun(42) catch error:callback_consumed -> ok end,
    ok = Consumed,
    ok.

stash_in_persistent_term_and_call(ScopedFun) ->
    ok = persistent_term:put(scoped_fun_stashed, ScopedFun),
    ScopedFun(7).

call_stashed_persistent_term() ->
    F = persistent_term:get(scoped_fun_stashed),
    _ = persistent_term:erase(scoped_fun_stashed),
    true = is_function(F, 1),
    try F(7)
    catch Class:Reason -> {caught, Class, Reason}
    end.

%% Holds live SPACE_YOUNG terms on Y-stack, in process dictionary, and in unread mailbox
%% across a synchronous Captured Rust Fun returning > 4 KiB (exceeding initial young capacity):
verify_young_roots_across_large_sync_return(BigFun) ->
    YStackYoung = erlang:iolist_to_binary([<<"ystack_young_">>, integer_to_binary(erlang:unique_integer([positive]))]),
    YTuple = {live_y_root, [10, 20, 30], YStackYoung},
    erlang:put(pdict_young_key, {live_pdict_root, lists:seq(1, 12)}),
    self() ! {unread_mail_young, lists:seq(100, 115)},
    BigList = BigFun(1024),
    BigList = lists:seq(1, 1024),
    {live_y_root, [10, 20, 30], YStackYoung} = YTuple,
    {live_pdict_root, PdictSeq} = erlang:get(pdict_young_key),
    PdictSeq = lists:seq(1, 12),
    MailSeq = receive
        {unread_mail_young, MSeq} -> MSeq
    after 1000 ->
        missing_mailbox_young_term
    end,
    MailSeq = lists:seq(100, 115),
    ok.

call_scoped_f1(F1, X) ->
    F1(X).

call_scoped_f2(F2, Y) ->
    F2(Y).

test_t2b_roundtrip(F) ->
    Bin = erlang:term_to_binary(F, [local]),
    FDecoded = erlang:binary_to_term(Bin),
    {FDecoded(10), Bin}.

alloc_then_fail(F) ->
    Held = {held, lists:seq(1, 20)},
    ok = try F(1) catch error:system_limit -> ok end,
    {held, Seq} = Held,
    210 = lists:sum(Seq),
    ok.

pid_roundtrip(F) ->
    Self = self(),
    F(Self) =:= Self.

decode_and_call_caught(Bin) ->
    F = erlang:binary_to_term(Bin),
    true = is_function(F, 1),
    try {ok, F(10)}
    catch Class:Reason -> {caught, Class, Reason}
    end.
"#;

/// Writes a list onto the caller's heap, then fails.
struct AllocThenFail;

impl dreamvm_nif::BeamEncode for AllocThenFail {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
        let _ = (1..=512_i64).collect::<Vec<_>>().encode_beam(sink)?;
        Err(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
    }
}

/// A list of `len` integers that counts how often it is encoded.
struct CountedList {
    len: i64,
    encodes: Arc<AtomicUsize>,
}

impl dreamvm_nif::BeamEncode for CountedList {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<dreamvm_core_word::RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
        self.encodes.fetch_add(1, Ordering::SeqCst);
        (1..=self.len).collect::<Vec<_>>().encode_beam(sink)
    }
}

struct DropCounter(Arc<AtomicUsize>);
impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn all_five_captured_rust_fun_modes_gc_and_transport_rules_work() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_path = tmp.path().join("fun_probe.erl");
    std::fs::write(&erl_path, FUN_PROBE_ERL).expect("write fun_probe.erl");
    let erl_out = output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(tmp.path())
            .arg(&erl_path),
        Duration::from_secs(10),
    );
    assert!(
        erl_out.status.success(),
        "erlc compiling fun_probe failed: {}",
        String::from_utf8_lossy(&erl_out.stderr)
    );
    let probe_beam = std::fs::read(tmp.path().join("fun_probe.beam")).expect("read beam");

    let vm = Vm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam.clone()),
    )
    .await
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(10);
    // The probes added for single cases answer within milliseconds.
    let short = Duration::from_secs(3);

    // 1. Mode 1 (`node.fun` & `cx.fun`): `lists:map/2`, reflection, equality/ordering, & arity 255!
    let add7: Fun<(i64,), i64> = node.fun(|(x,): (i64,)| x + 7).expect("node.fun");
    let add7_other: Fun<(i64,), i64> = node.fun(|(x,): (i64,)| x + 7).expect("node.fun #2");

    let mapped: Vec<i64> = node
        .with_process(async |proc| {
            let local_fun = proc.fun(|(x,): (i64,)| x * 10).expect("proc.fun");
            let v1: Vec<i64> = proc
                .apply(
                    "lists",
                    "map",
                    &[
                        proc.node().encode_term(&local_fun).unwrap(),
                        proc.node().encode_term(&vec![1_i64, 2, 3]).unwrap(),
                    ],
                )
                .await
                .expect("lists:map proc.fun");
            assert_eq!(v1, vec![10, 20, 30]);
            proc.apply(
                "fun_probe",
                "map_with_fun",
                &[
                    proc.node().encode_term(&add7).unwrap(),
                    proc.node().encode_term(&vec![1_i64, 2, 3]).unwrap(),
                ],
            )
            .await
            .expect("map_with_fun")
        })
        .await
        .expect("with_process");
    assert_eq!(mapped, vec![8, 9, 10]);

    let refl_ok: Atom = node
        .eval(
            "fun_probe",
            "inspect_fun_reflection_and_eq",
            vec![add7.clone(), add7.clone(), add7_other],
            timeout,
        )
        .await
        .expect("inspect_fun_reflection_and_eq");
    assert_eq!(refl_ok.as_str(), "ok");

    // Full 255-argument native closure (`0` `.beam` wrappers, no `254` free-var ceiling!):
    let echo255 = node
        .fun_arity(255, |args: Vec<OwnedTerm>| {
            args.iter()
                .map(|t| t.as_i64().expect("int arg"))
                .collect::<Vec<i64>>()
        })
        .expect("fun_arity(255)");
    let echoed_255: Vec<i64> = node
        .eval("fun_probe", "call_arity_255", vec![echo255], timeout)
        .await
        .expect("call_arity_255");
    assert_eq!(echoed_255, (1..=255).collect::<Vec<i64>>());

    // 2. Mode 2 (`node.fun_async`): Tokio `.await` + same-pid `cx.apply_caught` preserving `self()` & `pdict`!
    let async_fun = node
        .fun_async(|cx: CallbackCtx, (x,): (i64,)| async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let (child_pid, tag, doubled): (erly_symbols::Pid, Bytes, i64) =
                cx.apply_caught("fun_probe", "double_it", &[x]).await?;
            Ok::<_, CallbackError>((child_pid, tag, doubled + 1))
        })
        .expect("node.fun_async");
    let async_out: i64 = node
        .with_process(async |proc| {
            proc.apply(
                "fun_probe",
                "call_async_with_pdict",
                &[
                    proc.node().encode_term(&async_fun).unwrap(),
                    proc.node().encode_term(&20_i64).unwrap(),
                ],
            )
            .await
            .expect("call_async_with_pdict")
        })
        .await
        .expect("with_process async_fun");
    assert_eq!(async_out, 41);

    // 3. Mode 3 (`node.fun_mut` with `!Sync` `Cell<i64>` state): a call while the body runs ->
    // `callback_busy`, panic -> `callback_poisoned`.
    type CmdFun = Fun<(Atom,), i64>;
    let holder: Arc<std::sync::Mutex<Option<CmdFun>>> = Arc::new(std::sync::Mutex::new(None));
    let holder_cl = Arc::clone(&holder);
    let node_cl = node.clone();
    let counter_cell = Cell::new(0_i64); // `!Sync` proof!
    let mut_rec: Fun<(Atom,), i64> = node
        .fun_mut(move |(cmd,): (Atom,)| {
            if cmd.as_str() == "recurse" {
                let self_f = holder_cl.lock().unwrap().clone().unwrap();
                // Call the same `fun_mut` from a fresh process while this body runs.
                return match node_cl.eval_blocking::<_, i64>(
                    "erlang",
                    "apply",
                    &[
                        node_cl.encode_term(&self_f).unwrap(),
                        node_cl.encode_term(&vec![Atom::known("normal")]).unwrap(),
                    ],
                    Duration::from_secs(2),
                ) {
                    Ok(v) => Ok(v),
                    Err(e) => Err(CallbackError::Eval(e)),
                };
            }
            let next = counter_cell.get() + 1;
            counter_cell.set(next);
            Ok(next)
        })
        .expect("fun_mut");
    *holder.lock().unwrap() = Some(mut_rec.clone());

    let mut_panic: Fun<(Atom,), i64> = node
        .fun_mut(|(cmd,): (Atom,)| {
            assert!(cmd.as_str() != "boom", "intentional_fun_mut_panic");
            1_i64
        })
        .expect("fun_mut panic");

    let mut_ok: Atom = node
        .eval(
            "fun_probe",
            "test_fun_mut_recursion_and_poison",
            vec![mut_rec, mut_panic],
            timeout,
        )
        .await
        .expect("test_fun_mut_recursion_and_poison");
    assert_eq!(mut_ok.as_str(), "ok");
    // Break `holder -> Fun -> holder` cycle via `FunControl::close()`!
    holder.lock().unwrap().take().unwrap().control().close();

    // A close made inside the body outlives its panic, and a closed fun says so
    // before it looks at its arguments.
    let control_slot: Arc<std::sync::Mutex<Option<dreamvm_host_runtime::FunControl>>> =
        Arc::new(std::sync::Mutex::new(None));
    let control_in_body = Arc::clone(&control_slot);
    let closes_then_panics: Fun<(Atom,), i64> = node
        .fun_mut(move |(_cmd,): (Atom,)| -> i64 {
            if let Some(control) = control_in_body.lock().unwrap().as_ref() {
                control.close();
            }
            panic!("intentional panic after close");
        })
        .expect("fun_mut closes then panics");
    let closes_control = closes_then_panics.control();
    *control_slot.lock().unwrap() = Some(closes_control.clone());
    let closed: Fun<(Atom,), i64> = node.fun_mut(|(_cmd,): (Atom,)| 0_i64).expect("fun_mut");
    closed.control().close();
    // Closes itself, then has a fresh process call it before returning; that
    // call's error is what this body raises.
    type SelfFun = Fun<(Atom,), i64>;
    let self_slot: Arc<std::sync::Mutex<Option<SelfFun>>> = Arc::new(std::sync::Mutex::new(None));
    let self_in_body = Arc::clone(&self_slot);
    let node_in_body = node.clone();
    let closes_then_calls: SelfFun = node
        .fun_mut(move |(_cmd,): (Atom,)| -> Result<i64, CallbackError> {
            let me = self_in_body
                .lock()
                .unwrap()
                .clone()
                .expect("self installed");
            me.control().close();
            node_in_body
                .eval_blocking::<_, i64>(
                    "erlang",
                    "apply",
                    &[
                        node_in_body.encode_term(&me).unwrap(),
                        node_in_body
                            .encode_term(&vec![Atom::known("normal")])
                            .unwrap(),
                    ],
                    Duration::from_secs(2),
                )
                .map_err(CallbackError::Eval)
        })
        .expect("fun_mut closes then calls");
    *self_slot.lock().unwrap() = Some(closes_then_calls.clone());
    let close_ok: Atom = node
        .eval(
            "fun_probe",
            "test_fun_mut_close_precedence",
            vec![closes_then_panics, closed, closes_then_calls],
            short,
        )
        .await
        .expect("test_fun_mut_close_precedence");
    assert_eq!(close_ok.as_str(), "ok");
    assert!(closes_control.is_closed());
    control_slot.lock().unwrap().take();
    self_slot.lock().unwrap().take();

    // 4. Mode 4 (`node.fun_once`): `badarity` & `badarg` do NOT consume; 2nd valid call raises `callback_consumed`!
    let owned_secret = Box::new(100_i64);
    let once_fun: Fun<(i64,), i64> = node
        .fun_once(move |(x,): (i64,)| *owned_secret + x)
        .expect("fun_once");
    let once_ok: Atom = node
        .eval(
            "fun_probe",
            "test_fun_once_semantics",
            vec![once_fun],
            timeout,
        )
        .await
        .expect("test_fun_once_semantics");
    assert_eq!(once_ok.as_str(), "ok");

    // 5. Mode 5 (`node.with_callback_scope`): borrows local `'scope` data with `#![forbid(unsafe_code)]`;
    //    an escaped persistent_term copy raises `error:callback_closed` after scope exits!
    let node_for_scope = node.clone();
    let scoped_val = tokio::task::spawn_blocking(move || {
        let stack_local = vec![10_i64, 20, 30];
        node_for_scope.with_callback_scope(|scope| {
            let borrowed_ref: &[i64] = &stack_local;
            let sf = scope
                .fun(move |(x,): (i64,)| borrowed_ref.iter().sum::<i64>() + x)
                .expect("scope.fun");
            node_for_scope
                .eval_blocking(
                    "fun_probe",
                    "stash_in_persistent_term_and_call",
                    &[sf],
                    timeout,
                )
                .expect("stash_in_persistent_term_and_call")
        })
    })
    .await
    .expect("join scope task");
    let scoped_val: i64 = scoped_val;
    assert_eq!(scoped_val, 67);

    // Closing one scoped fun drops its idle captures before the scope ends.
    let node_for_close = node.clone();
    tokio::task::spawn_blocking(move || {
        let drops = Arc::new(AtomicUsize::new(0));
        node_for_close.with_callback_scope(|scope| {
            let guard = DropCounter(Arc::clone(&drops));
            let closable = scope
                .fun(move |(x,): (i64,)| {
                    let _keep = &guard;
                    x
                })
                .expect("scope.fun");
            closable.control().close();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while drops.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(
                drops.load(Ordering::SeqCst),
                1,
                "a closed scoped fun keeps its captures until scope exit"
            );
        });
    })
    .await
    .expect("join close scope task");

    let (caught_tag, caught_cls, caught_rsn): (Atom, Atom, Atom) = node
        .eval(
            "fun_probe",
            "call_stashed_persistent_term",
            Vec::<i64>::new(),
            timeout,
        )
        .await
        .expect("call_stashed_persistent_term");
    assert_eq!(caught_tag.as_str(), "caught");
    assert_eq!(caught_cls.as_str(), "error");
    assert_eq!(caught_rsn.as_str(), "callback_closed");

    // 6. GC drop cleanup + same-VM weak `LOCAL_EXT` `term_to_binary` + cross-VM `callback_unavailable`:
    let drops = Arc::new(AtomicUsize::new(0));
    let wire_bytes: Bytes = {
        let guard = DropCounter(Arc::clone(&drops));
        let transient_fun: Fun<(i64,), i64> = node
            .fun(move |(x,): (i64,)| {
                let _keep = &guard;
                x + 5
            })
            .expect("transient fun");
        // Live same-VM `term_to_binary(F, [local])` -> `binary_to_term` roundtrips and invokes!
        let (live_val, raw_bin): (i64, Bytes) = node
            .eval(
                "fun_probe",
                "test_t2b_roundtrip",
                vec![transient_fun],
                timeout,
            )
            .await
            .expect("test_t2b_roundtrip");
        assert_eq!(live_val, 15);
        raw_bin
    };

    // Once Rust `Fun` + ephemeral `eval` process drop, finalizer drain drops `DropCounter`
    // and decoding `wire_bytes` later on the SAME VM raises `error:callback_closed` (no immortal leak!):
    let mut gc_succeeded = false;
    for _ in 0..20 {
        if drops.load(Ordering::SeqCst) >= 1 {
            break;
        }
        if let Ok(true) = node
            .eval::<_, bool>("erlang", "garbage_collect", Vec::<i64>::new(), timeout)
            .await
        {
            gc_succeeded = true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "expected NativeCallable destructor to run (garbage_collect{})",
        if gc_succeeded {
            " ran"
        } else {
            " never succeeded"
        }
    );

    let (t2b_tag, t2b_cls, t2b_rsn): (Atom, Atom, Atom) = node
        .eval(
            "fun_probe",
            "decode_and_call_caught",
            vec![wire_bytes],
            timeout,
        )
        .await
        .expect("decode_and_call_caught after drop");
    assert_eq!(
        (t2b_tag.as_str(), t2b_cls.as_str(), t2b_rsn.as_str()),
        ("caught", "error", "callback_closed")
    );

    // Foreign-VM ETF decode of non-local `term_to_binary(Fun)` bytes — no
    // distribution transport between the two VMs — raises
    // `error:callback_unavailable`!
    let live_foreign_fun: Fun<(i64,), i64> = node.fun(|(x,): (i64,)| x + 1).expect("foreign fun");
    let non_local_bin: Bytes = node
        .eval(
            "erlang",
            "term_to_binary",
            vec![live_foreign_fun.clone()],
            timeout,
        )
        .await
        .expect("non-local term_to_binary");
    let probe_beam_for_vm2 = probe_beam.clone();
    let vm2 = Vm::start(
        VmConfig::new()
            .node_name("other_vm@127.0.0.1")
            .schedulers(1)
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(probe_beam_for_vm2),
    )
    .await
    .expect("VM2 boots");
    let (rem_tag, rem_cls, rem_rsn): (Atom, Atom, Atom) = vm2
        .node()
        .eval(
            "fun_probe",
            "decode_and_call_caught",
            vec![non_local_bin],
            timeout,
        )
        .await
        .expect("remote decode_and_call_caught");
    assert_eq!(
        (rem_tag.as_str(), rem_cls.as_str(), rem_rsn.as_str()),
        ("caught", "error", "callback_unavailable")
    );

    // Encoding a fun into another VM keeps its arity for Rust as for BEAM.
    let foreign_term = vm2
        .node()
        .encode_term(&live_foreign_fun)
        .expect("encode into VM2");
    let foreign_in_vm2: Fun<(i64,), i64> = foreign_term.decode().expect("decode in VM2");
    assert_eq!(foreign_in_vm2.arity(), 1);

    // A callback on a named node returns that node's own pids as local pids.
    let echo_pid: Fun<(erly_symbols::Pid,), erly_symbols::Pid> = vm2
        .node()
        .fun(|(pid,): (erly_symbols::Pid,)| pid)
        .expect("echo pid fun");
    let same_pid: bool = vm2
        .node()
        .eval("fun_probe", "pid_roundtrip", vec![echo_pid], short)
        .await
        .expect("pid_roundtrip");
    assert!(same_pid, "a returned local pid must equal the original");

    // Regression [P0]: Caller holds live SPACE_YOUNG terms in Y-stack, pdict, and unread mailbox
    // while a synchronous `node.fun` returns a > 4 KiB list (`1024` integers = `2048` words = `16 KiB`)
    // spilling past initial young heap capacity:
    let big_sync_fun: Fun<(i64,), Vec<i64>> = node
        .fun(|(n,): (i64,)| (1..=n).collect::<Vec<i64>>())
        .expect("big_sync_fun");
    let roots_ok: Atom = node
        .eval(
            "fun_probe",
            "verify_young_roots_across_large_sync_return",
            vec![big_sync_fun],
            timeout,
        )
        .await
        .expect("verify_young_roots_across_large_sync_return");
    assert_eq!(roots_ok.as_str(), "ok");

    // A result that spills past the caller's young heap is encoded once.
    let encodes = Arc::new(AtomicUsize::new(0));
    let encodes_in_fun = Arc::clone(&encodes);
    let counted_fun: Fun<(i64,), CountedList> = node
        .fun(move |(len,): (i64,)| CountedList {
            len,
            encodes: Arc::clone(&encodes_in_fun),
        })
        .expect("counted fun");
    let counted_ok: Atom = node
        .eval(
            "fun_probe",
            "verify_young_roots_across_large_sync_return",
            vec![counted_fun],
            short,
        )
        .await
        .expect("spilled result");
    assert_eq!(counted_ok.as_str(), "ok");
    assert_eq!(
        encodes.load(Ordering::SeqCst),
        1,
        "the result is encoded once"
    );

    // An encoder that allocates on the caller's heap and then fails raises
    // `system_limit` and leaves the caller's own terms intact.
    let failing_fun: Fun<(i64,), AllocThenFail> = node
        .fun(|(_n,): (i64,)| AllocThenFail)
        .expect("failing fun");
    let failed_ok: Atom = node
        .eval("fun_probe", "alloc_then_fail", vec![failing_fun], short)
        .await
        .expect("alloc_then_fail");
    assert_eq!(failed_ok.as_str(), "ok");

    // Regression [P1]: Nested `with_callback_scope` reentry (`f1 -> BEAM -> f2`) on a 1-scheduler VM (`vm2`)!
    let vm2_node = vm2.node().clone();
    let nested_res = tokio::task::spawn_blocking(move || {
        let local_prefix = vec![100_i64, 200_i64];
        let prefix_ref: &[i64] = &local_prefix;
        let local_scale = 3_i64;
        vm2_node.with_callback_scope(|scope| {
            let f2: Fun<(i64,), i64> = scope
                .fun(move |(y,): (i64,)| y * local_scale + prefix_ref[0])
                .expect("scoped f2");
            let vm2_for_f1 = vm2_node.clone();
            let f1: Fun<(i64,), i64> = scope
                .fun(move |(x,): (i64,)| {
                    let inner: i64 = vm2_for_f1
                        .eval_blocking(
                            "fun_probe",
                            "call_scoped_f2",
                            &[
                                vm2_for_f1.encode_term(&f2).unwrap(),
                                OwnedTerm::encode(&(x + 5)).unwrap(),
                            ],
                            timeout,
                        )
                        .expect("nested eval_blocking call_scoped_f2");
                    inner + prefix_ref[1]
                })
                .expect("scoped f1");
            vm2_node
                .eval_blocking::<_, i64>(
                    "fun_probe",
                    "call_scoped_f1",
                    &[
                        vm2_node.encode_term(&f1).unwrap(),
                        OwnedTerm::encode(&7_i64).unwrap(),
                    ],
                    timeout,
                )
                .expect("outer eval_blocking call_scoped_f1")
        })
    })
    .await
    .expect("join nested scope");
    // f2(7 + 5) = 12 * 3 + 100 = 136; f1(7) = 136 + 200 = 336!
    assert_eq!(nested_res, 336);

    assert_eq!(
        vm2.stop().await.expect("stop vm2"),
        ShutdownOutcome::Drained
    );
    assert_eq!(vm.stop().await.expect("stop vm"), ShutdownOutcome::Drained);
}
