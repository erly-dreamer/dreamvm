//! Stage 3A end-to-end verification of live `dev_reload` (`RTLD_NODELETE`) for
//! same-pid BEAM-reentrant `#[bif(typed)]` callbacks (`Async`, `Fiber`, and `Thread`):
//! - Boundary & `.dreamvm_abi_stamp` (`format_version = 4`, `vtable_version = 5`)
//!   guards (`core_word_abi_digest`, `PinnedDlopenError::RegisterFailed(-2)`,
//!   LOC caps, and zero `dlclose` tokens), and
//! - Live Gen 1 -> Gen 2 leaf `cdylib` hot-reload on a running `Vm`:
//!   `async_echo/1`, `fiber_step/1`, `thread_step/1`, in-flight Gen 1 `inflight_hold/2`
//!   surviving Gen 2 load with its Gen 1 `Resource<GenRes>`, `retire_me/1` retiring
//!   back to its Erlang fallback, `select_cancel/1` waking concurrently on an external
//!   future without stalling an untimed `cx.call(...)`, and Gen 2 quarantining Gen 1's
//!   layout-changed `Resource<GenRes>` with `StaleDevResource` (`error:badarg` and
//!   explicit status).

#![cfg(all(unix, feature = "dev-reload"))]
#![forbid(unsafe_code)]

use std::path::Path;

use dreamvm_host_runtime::dev_reload::{
    ABI_STAMP_FORMAT_VERSION, AbiStamp, AbiStampMismatch, DEV_HOST_VTABLE_VERSION, DevReloadError,
    DevReloadRegistry, PinnedDlopenError, core_word_abi_digest,
};

#[test]
fn stamp_v5_vtable_v6_guards_register_failed_and_ffi_bounds_hold() {
    assert_eq!(ABI_STAMP_FORMAT_VERSION, 5);
    assert_eq!(DEV_HOST_VTABLE_VERSION, 6);
    assert_eq!(AbiStamp::HOST.format_version, 5);
    assert_eq!(AbiStamp::HOST.vtable_version, 6);
    assert_eq!(AbiStamp::HOST.core_word_digest, core_word_abi_digest());

    // A corrupted `core_word_abi_digest` (simulating `dev_abi` or Rust layout drift)
    // must be rejected both by `AbiStamp::verify` and before `dlopen`.
    let mut bad_stamp = AbiStamp::HOST;
    bad_stamp.core_word_digest[0] ^= 0x5A;
    assert_eq!(
        AbiStamp::HOST.verify(&bad_stamp),
        Err(AbiStampMismatch::CoreWordAbiMismatch)
    );
    let pre_err = AbiStamp::HOST
        .verify_cdylib_bytes_before_dlopen(&bad_stamp.to_bytes())
        .expect_err("corrupted core_word_abi_digest must be rejected before dlopen");
    assert!(matches!(
        pre_err,
        PinnedDlopenError::AbiMismatch(AbiStampMismatch::CoreWordAbiMismatch)
    ));

    let tmp = tempfile::Builder::new()
        .prefix("dreamvm-dev-reent-stamp-")
        .tempdir()
        .expect("tempdir");
    let bad_so = tmp.path().join("bad_core_word_digest.so");
    std::fs::write(&bad_so, bad_stamp.to_bytes()).expect("write bad stamp image");
    let reg = DevReloadRegistry::new(tmp.path().join("gens"));
    let load_err = reg
        .load_crate_generation("bad_reent_leaf", &bad_so)
        .expect_err("registry must reject corrupted core_word_abi_digest before dlopen");
    #[cfg(debug_assertions)]
    assert!(
        matches!(load_err, DevReloadError::Loader(ref msg) if msg.contains("ABI")),
        "unexpected error: {load_err}"
    );
    #[cfg(not(debug_assertions))]
    assert!(
        matches!(load_err, DevReloadError::DlopenDisabledInRelease),
        "unexpected error in release build: {load_err}"
    );

    // `PinnedDlopenError::RegisterFailed(-2)` (unbound host allocator) is a distinct variant.
    let reg_failed = PinnedDlopenError::RegisterFailed(-2);
    assert!(matches!(reg_failed, PinnedDlopenError::RegisterFailed(-2)));
    assert!(!matches!(
        reg_failed,
        PinnedDlopenError::InvalidPath
            | PinnedDlopenError::DlopenFailed(_)
            | PinnedDlopenError::MissingSymbol { .. }
            | PinnedDlopenError::AbiMismatch(_)
    ));
    assert!(
        reg_failed.to_string().contains("-2"),
        "expected exit code -2 in display: {reg_failed}"
    );

    // Enforce `< 150` LOC on `dlopen_ffi.rs`, `< 200` LOC on `reentrant_ffi.rs`,
    // and zero `dlclose` code tokens across `dev_reload/*.rs`.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dev_reload_dir = manifest_dir
        .parent()
        .expect("crates dir")
        .join("dreamvm-host-runtime/src/dev_reload");

    let dlopen_src =
        std::fs::read_to_string(dev_reload_dir.join("dlopen_ffi.rs")).expect("read dlopen_ffi.rs");
    let dlopen_lines = dlopen_src.lines().count();
    assert!(
        dlopen_lines < 150,
        "dlopen_ffi.rs must stay < 150 LOC, found {dlopen_lines}"
    );

    let reentrant_src = std::fs::read_to_string(dev_reload_dir.join("reentrant_ffi.rs"))
        .expect("read reentrant_ffi.rs");
    let reentrant_lines = reentrant_src.lines().count();
    assert!(
        reentrant_lines < 200,
        "reentrant_ffi.rs must stay < 200 LOC, found {reentrant_lines}"
    );

    for entry in std::fs::read_dir(&dev_reload_dir).expect("read dev_reload dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|ext| ext == "rs") {
            let content = std::fs::read_to_string(&path).expect("read dev_reload source");
            for (idx, line) in content.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                assert!(
                    !code.contains("dlclose"),
                    "forbidden `dlclose` token in {}:{}",
                    path.display(),
                    idx + 1
                );
            }
        }
    }
}

#[cfg(all(
    debug_assertions,
    feature = "beam-std",
    feature = "fiber",
    feature = "actors"
))]
mod live_reload {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    use dreamvm::codec::OwnedTerm;
    use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm::messaging::Delivery;
    use dreamvm::process::{Pid, ProcessSpec, atom};
    use dreamvm_host_runtime::dev_reload::{
        DevReloadRegistry, ResourceReloadAction, build_dev_leaf_cdylib, discover_leaf_rust_crates,
    };
    use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
    use erly_symbols::Atom;

    const TIMEOUT: Duration = Duration::from_secs(10);

    const DEV_REENT_MOD_ERL: &str = r#"-module(dev_reent_mod).
-export([
    beam_double/1,
    retire_me/1,
    silent_server/0,
    start_silent/0,
    gate_server/1,
    start_gate/1,
    run_gen_suite/2,
    run_gen2_checks/2,
    try_borrow_res/1,
    start_inflight_worker/2
]).

beam_double(X) ->
    X * 2.

retire_me(X) ->
    {erlang_fallback, X}.

silent_server() ->
    receive
        stop -> ok
    end.

start_silent() ->
    spawn(fun() -> silent_server() end).

gate_server(NotifyPid) ->
    receive
        {'$gen_call', {_Caller, [alias | Alias] = Tag}, _Req} ->
            NotifyPid ! {gate_received_call, self()},
            receive
                release ->
                    Alias ! {Tag, 42}
            end
    end.

start_gate(NotifyPid) ->
    spawn(fun() -> gate_server(NotifyPid) end).

run_gen_suite(X, SilentPid) ->
    Self = self(),
    _ = erase(reent_key),
    A = ?MODULE:async_echo(X),
    PdictVal = erlang:get(reent_key),
    F = ?MODULE:fiber_step(X),
    T = ?MODULE:thread_step(X),
    R = ?MODULE:retire_me(X),
    S = ?MODULE:select_cancel(SilentPid),
    AfterSelf = self(),
    {Self =:= AfterSelf, PdictVal, A, F, T, R, S}.

run_gen2_checks(X, Gen1Res) ->
    Self = self(),
    _ = erase(reent_key),
    A = ?MODULE:async_echo(X),
    PdictVal = erlang:get(reent_key),
    F = ?MODULE:fiber_step(X),
    T = ?MODULE:thread_step(X),
    R = ?MODULE:retire_me(42),
    BorrowErr = try_borrow_res(Gen1Res),
    Status = ?MODULE:check_res_status(Gen1Res),
    AfterSelf = self(),
    {Self =:= AfterSelf, PdictVal, A, F, T, R, BorrowErr, Status}.

try_borrow_res(Res) ->
    try ?MODULE:borrow_res(Res) of
        Val -> {unexpected_ok, Val}
    catch
        Class:Reason -> {Class, Reason}
    end.

start_inflight_worker(NotifyPid, GatePid) ->
    spawn(fun() ->
        Res = ?MODULE:inflight_hold(NotifyPid, GatePid),
        NotifyPid ! {inflight_done, self(), Res}
    end).
"#;

    fn compile_erl(otp: &OtpInstallation, dir: &Path) -> Vec<u8> {
        let erl_path = dir.join("dev_reent_mod.erl");
        std::fs::write(&erl_path, DEV_REENT_MOD_ERL).expect("write dev_reent_mod.erl");
        let erlc = otp.executable("erlc").expect("erlc");
        let mut cmd = Command::new(erlc);
        cmd.arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(Stdio::null());
        let out = output_bounded(&mut cmd, Duration::from_secs(10));
        assert!(
            out.status.success(),
            "erlc failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read(dir.join("dev_reent_mod.beam")).expect("read dev_reent_mod.beam")
    }

    fn write_leaf_src(leaf_dir: &Path, gen_tag: i64, include_retire_me: bool, extra_field: bool) {
        let (extra_decl, extra_init) = if extra_field {
            ("    pub extra: u64,\n", "            extra: 999,\n")
        } else {
            ("", "")
        };
        let retire_fn = if include_retire_me {
            r#"
#[bif(module = "dev_reent_mod", typed)]
pub async fn retire_me(cx: &mut BifAsyncCtx<'_>, x: i64) -> Result<(Atom, i64), BifCallError> {
    let doubled: i64 = cx.apply("dev_reent_mod", "beam_double", &[x]).await?;
    Ok((atom("native_gen1"), doubled))
}
"#
        } else {
            ""
        };
        let src = format!(
            r#"#![forbid(unsafe_code)]

use std::sync::atomic::{{AtomicBool, Ordering}};
use std::sync::{{Arc, Mutex}};
use std::task::Waker;
use std::time::Duration;

use dreamvm::bif::{{BifAsyncCtx, BifCallError, BifErr, BifFiberCtx, BifThreadCtx, bif}};
use dreamvm::codec::{{Decode, DecodeError, Encode, OwnedTerm}};
use dreamvm::embed::ExtensionError;
use dreamvm::messaging::Request;
use dreamvm::process::{{Atom, Pid, atom}};
use dreamvm::resources::{{OnOwnerDown, Resource, ResourceError, resource}};

#[resource(name = "gen_res")]
pub struct GenRes {{
    pub val: i64,
{extra_decl}}}

impl OnOwnerDown for GenRes {{
    fn on_owner_down(&self, _owner: Pid) {{}}
}}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
pub struct GatePing {{
    pub val: i64,
}}

struct ThreadTimer {{
    done: Arc<(AtomicBool, Mutex<Option<Waker>>)>,
    started: bool,
}}

impl core::future::Future for ThreadTimer {{
    type Output = i64;

    fn poll(
        mut self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<i64> {{
        if self.done.0.load(Ordering::Acquire) {{
            return core::task::Poll::Ready(99);
        }}
        if let Ok(mut guard) = self.done.1.lock() {{
            *guard = Some(cx.waker().clone());
        }}
        if self.done.0.load(Ordering::Acquire) {{
            return core::task::Poll::Ready(99);
        }}
        if !self.started {{
            self.started = true;
            let done = Arc::clone(&self.done);
            std::thread::spawn(move || {{
                std::thread::sleep(Duration::from_millis(15));
                done.0.store(true, Ordering::Release);
                if let Ok(mut guard) = done.1.lock()
                    && let Some(waker) = guard.take()
                {{
                    waker.wake();
                }}
            }});
        }}
        core::task::Poll::Pending
    }}
}}

#[bif(module = "dev_reent_mod", typed)]
pub async fn async_echo(
    cx: &mut BifAsyncCtx<'_>,
    x: i64,
) -> Result<(i64, i64, Resource<GenRes>), BifCallError> {{
    if cx.try_extension::<u64>() != Err(ExtensionError::UnsupportedInDevReload) {{
        return Err(BifErr::BadArg.into());
    }}
    let doubled: i64 = cx.apply("dev_reent_mod", "beam_double", &[x]).await?;
    let _prev: Option<i64> = cx.pdict_put(atom("reent_key"), doubled).await?;
    let got: Option<i64> = cx.pdict_get(atom("reent_key")).await?;
    cx.sleep(Duration::from_millis(5)).await?;
    let result = got.unwrap_or(-1);
    let res = Resource::new_owned(
        GenRes {{
            val: result,
{extra_init}        }},
        cx.resource_owner(),
    )
    .map_err(|_| BifErr::SystemLimit)?;
    Ok(({gen_tag}, result, res))
}}

#[bif(module = "dev_reent_mod", typed, schedule = "fiber")]
pub fn fiber_step(cx: &mut BifFiberCtx<'_>, x: i64) -> Result<(i64, i64), BifCallError> {{
    if cx.try_extension::<u64>() != Err(ExtensionError::UnsupportedInDevReload) {{
        return Err(BifErr::BadArg.into());
    }}
    let result: i64 = cx.apply("dev_reent_mod", "beam_double", &[x])?;
    cx.sleep(Duration::from_millis(5))?;
    Ok(({gen_tag}, result))
}}

#[bif(module = "dev_reent_mod", typed, schedule = "thread")]
pub fn thread_step(cx: &mut BifThreadCtx<'_>, x: i64) -> Result<(i64, i64), BifCallError> {{
    if cx.try_extension::<u64>() != Err(ExtensionError::UnsupportedInDevReload) {{
        return Err(BifErr::BadArg.into());
    }}
    let result: i64 = cx.apply("dev_reent_mod", "beam_double", &[x])?;
    cx.sleep(Duration::from_millis(5))?;
    Ok(({gen_tag}, result))
}}

#[bif(module = "dev_reent_mod", typed)]
pub async fn inflight_hold(
    cx: &mut BifAsyncCtx<'_>,
    notify_pid: Pid,
    gate_pid: Pid,
) -> Result<(i64, Resource<GenRes>), BifCallError> {{
    let res = Resource::new_owned(
        GenRes {{
            val: 777,
{extra_init}        }},
        cx.resource_owner(),
    )
    .map_err(|_| BifErr::SystemLimit)?;
    cx.send(notify_pid, (atom("inflight_live"), cx.pid()))?;
    let reply = cx
        .call(gate_pid, GatePing {{ val: {gen_tag} }}, Duration::MAX)
        .await?;
    let stored = res.with_value(|r| r.val).map_err(|_| BifErr::BadArg)?;
    Ok(({gen_tag} * 1000 + stored + reply, res))
}}

#[bif(module = "dev_reent_mod", typed)]
pub async fn select_cancel(
    cx: &mut BifAsyncCtx<'_>,
    silent_pid: Pid,
) -> Result<(Atom, i64), BifCallError> {{
    let mut timer = core::pin::pin!(ThreadTimer {{
        done: Arc::new((AtomicBool::new(false), Mutex::new(None))),
        started: false,
    }});
    let mut call = core::pin::pin!(cx.call(silent_pid, GatePing {{ val: 0 }}, Duration::MAX));
    core::future::poll_fn(|task_cx| {{
        if let core::task::Poll::Ready(res) = call.as_mut().poll(task_cx) {{
            return core::task::Poll::Ready(res.map(|v| (atom("unexpected_call"), v)));
        }}
        if let core::task::Poll::Ready(v) = timer.as_mut().poll(task_cx) {{
            return core::task::Poll::Ready(Ok((atom("select_won"), v)));
        }}
        core::task::Poll::Pending
    }})
    .await
}}

#[bif(module = "dev_reent_mod", typed)]
pub async fn borrow_res(
    _cx: &mut BifAsyncCtx<'_>,
    res: Resource<GenRes>,
) -> Result<i64, BifCallError> {{
    let val = res.with_value(|r| r.val).map_err(|_| BifErr::BadArg)?;
    Ok(val)
}}

#[bif(module = "dev_reent_mod", typed)]
pub async fn check_res_status(
    _cx: &mut BifAsyncCtx<'_>,
    term: OwnedTerm,
) -> Result<(Atom, u32, u32), BifCallError> {{
    match term.decode::<Resource<GenRes>>() {{
        Ok(res) => {{
            let val = res.with_value(|r| r.val).unwrap_or(-1);
            Ok((atom("ok"), u32::try_from(val).unwrap_or(0), 0))
        }}
        Err(DecodeError::Resource(ResourceError::StaleDevResource {{
            old_gen,
            new_gen,
            ..
        }})) => Ok((atom("stale_dev_resource"), old_gen, new_gen)),
        Err(_) => Ok((atom("other_error"), 0, 0)),
    }}
}}
{retire_fn}"#
        );
        std::fs::write(leaf_dir.join("src/lib.rs"), src).expect("write leaf lib.rs");
    }

    #[test]
    fn live_reentrant_bifs_hot_reload_across_async_fiber_thread_inflight_retire_and_select() {
        let otp = match OtpInstallation::discover() {
            Ok(otp) => otp,
            Err(e) if e.is_absent() => {
                eprintln!("skip: requires mise-pinned OTP ({e})");
                return;
            }
            Err(e) => panic!("OTP discovery failed: {e}"),
        };

        let tmp = tempfile::Builder::new()
            .prefix("dreamvm-dev-reent-test-")
            .tempdir()
            .expect("tempdir");
        let beam_bytes = compile_erl(&otp, tmp.path());

        let cache_root = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let project_root = cache_root.join("dev-reent-leaf-workspace/sample_project");
        let leaf_dir = project_root.join("native/dev_reent_leaf");
        std::fs::create_dir_all(leaf_dir.join("src")).expect("create leaf src");

        let dream_crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace crates dir");

        let cargo_toml = format!(
            r#"[package]
name = "dev_reent_leaf"
version = "0.1.0"
edition = "2024"

[dependencies]
dreamvm = {{ path = {:?} }}
"#,
            dream_crates_dir.join("dreamvm"),
        );
        std::fs::write(leaf_dir.join("Cargo.toml"), cargo_toml).expect("write leaf Cargo.toml");

        let work_dir = cache_root.join("dev-reent-leaf-workspace/work");
        let target_dir = cache_root.join("dev-reent-leaf-cache");
        let registry = DevReloadRegistry::new(tmp.path().join("generations"));

        // Boot VM with `dev_reent_mod.beam` loaded BEFORE Gen 1 so `retire_me/1`
        // does not mark `replaces_loaded_code = true` and can cleanly retire in Gen 2.
        let vm = Vm::start_blocking(
            VmConfig::new()
                .enable_dev_reload()
                .library_dir(otp.root().join("lib"))
                .with_beam_bytes(beam_bytes),
        )
        .expect("VM boots with dev_reload");
        let node = vm.node().clone();

        // Build & load Gen 1.
        write_leaf_src(&leaf_dir, 1, true, false);
        let leaves = discover_leaf_rust_crates(&project_root).expect("discover leaf");
        assert_eq!(leaves.len(), 1);
        let cdylib_g1 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
            .expect("build gen 1 cdylib");
        let rep1 = registry
            .load_crate_generation("dev_reent_leaf", &cdylib_g1)
            .expect("load gen 1");
        assert_eq!(rep1.dylib_gen, 1);

        // Spawn a silent BEAM process for `select_cancel` to target with an untimed `cx.call`.
        let silent_pid: Pid = node
            .eval_blocking("dev_reent_mod", "start_silent", &[] as &[i64], TIMEOUT)
            .expect("start silent server");

        // Exercise Gen 1 `async_echo`, `fiber_step`, `thread_step`, `retire_me`, and `select_cancel`
        // on the same BEAM Pid (twice so `BifIC` slots are populated before Gen 2).
        type Gen1Suite = (
            bool,
            i64,
            (i64, i64, OwnedTerm),
            (i64, i64),
            (i64, i64),
            (Atom, i64),
            (Atom, i64),
        );
        let mut gen1_res_term = None;
        for _ in 0..2 {
            let (same_pid, pdict_val, async_res, fiber_res, thread_res, retire_res, select_res): Gen1Suite = node
                .eval_blocking(
                    "dev_reent_mod",
                    "run_gen_suite",
                    vec![
                        OwnedTerm::encode(&7_i64).expect("encode arg"),
                        OwnedTerm::encode(&silent_pid).expect("encode silent pid"),
                    ],
                    TIMEOUT,
                )
                .expect("run_gen_suite in Gen 1");
            assert!(same_pid, "all reentrant BIF calls must preserve caller Pid");
            assert_eq!(pdict_val, 14, "pdict_put must update caller process dict");
            assert_eq!(async_res.0, 1);
            assert_eq!(async_res.1, 14);
            assert_eq!(fiber_res, (1, 14));
            assert_eq!(thread_res, (1, 14));
            assert_eq!(retire_res, (atom("native_gen1"), 14));
            assert_eq!(select_res, (atom("select_won"), 99));
            gen1_res_term = Some(async_res.2);
        }
        let gen1_res_term = gen1_res_term.expect("gen 1 resource term");

        let silent_handle = node
            .try_assume_pid_scope(&silent_pid)
            .expect("local silent pid");
        node.send_blocking(&silent_handle, atom("stop"))
            .expect("stop silent server");

        // Spawn observer + gate server, then launch in-flight Gen 1 `inflight_hold/2`.
        let (obs_ready_tx, obs_ready_rx) = mpsc::channel::<Pid>();
        let (live_tx, live_rx) = mpsc::channel::<Pid>();
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<(i64, OwnedTerm)>();
        let _observer = node
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                let _ = obs_ready_tx.send(ctx.self_pid());
                loop {
                    match ctx.recv_timeout::<OwnedTerm>(Duration::from_secs(20)).await {
                        Ok(Delivery::Info(term)) => {
                            if let Ok((tag, pid)) = term.decode::<(Atom, Pid)>() {
                                if tag.as_str() == "inflight_live" {
                                    let _ = live_tx.send(pid);
                                } else if tag.as_str() == "gate_received_call" {
                                    let _ = gate_tx.send(());
                                }
                            } else if let Ok((tag, _pid, (val, res))) =
                                term.decode::<(Atom, Pid, (i64, OwnedTerm))>()
                                && tag.as_str() == "inflight_done"
                            {
                                let _ = done_tx.send((val, res));
                                break;
                            }
                        }
                        Ok(_) => continue,
                        Err(_) => break,
                    }
                }
                Ok(())
            }))
            .expect("spawn observer");
        let obs_pid = obs_ready_rx.recv_timeout(TIMEOUT).expect("observer pid");

        let gate_pid: Pid = node
            .eval_blocking(
                "dev_reent_mod",
                "start_gate",
                std::slice::from_ref(&obs_pid),
                TIMEOUT,
            )
            .expect("start gate");
        let _worker_pid: Pid = node
            .eval_blocking(
                "dev_reent_mod",
                "start_inflight_worker",
                &[obs_pid, gate_pid.clone()],
                TIMEOUT,
            )
            .expect("start inflight worker");

        let live_worker = live_rx.recv_timeout(TIMEOUT).expect("inflight_live signal");
        gate_rx
            .recv_timeout(TIMEOUT)
            .expect("gate received $gen_call while Gen 1 inflight_hold is suspended");

        // Mutate leaf crate to Gen 2 while `inflight_hold` is suspended:
        // - change `GenRes` layout (`+ extra: u64`),
        // - update return tag from `1` to `2`,
        // - remove `retire_me/1`.
        write_leaf_src(&leaf_dir, 2, false, true);
        let cdylib_g2 = build_dev_leaf_cdylib(&leaves[0], dream_crates_dir, &work_dir, &target_dir)
            .expect("build gen 2 cdylib");
        let rep2 = registry
            .load_crate_generation("dev_reent_leaf", &cdylib_g2)
            .expect("load gen 2");
        assert_eq!(rep2.dylib_gen, 2);
        assert!(
            rep2.retired_bifs
                .contains(&("dev_reent_mod".to_owned(), "retire_me".to_owned(), 1)),
            "expected dev_reent_mod:retire_me/1 to retire in Gen 2, got: {:?}",
            rep2.retired_bifs
        );
        assert!(
            matches!(
                rep2.resource_actions.as_slice(),
                [ResourceReloadAction::QuarantinedStale {
                    label,
                    old_gen: 1,
                    new_gen: 2,
                    old_hash,
                    new_hash,
                }] if label == "gen_res" && old_hash != new_hash
            ),
            "expected QuarantinedStale with changed layout_hash for gen_res, got: {:?}",
            rep2.resource_actions
        );

        // Release the suspended Gen 1 `inflight_hold` call and verify it completes cleanly
        // with Gen 1's value (`1 * 1000 + 777 + 42 = 1819`) and its Gen 1 `Resource<GenRes>`.
        let gate_handle = node
            .try_assume_pid_scope(&gate_pid)
            .expect("local gate pid");
        node.send_blocking(&gate_handle, atom("release"))
            .expect("release gate");
        let (inflight_val, inflight_res_term) = done_rx
            .recv_timeout(TIMEOUT)
            .expect("inflight_hold completes cleanly after Gen 2 load");
        assert_eq!(
            inflight_val, 1819,
            "in-flight Gen 1 activation (pid={live_worker}) must complete with Gen 1 value"
        );

        // Exercise Gen 2 on a BEAM Pid:
        // - `async_echo`, `fiber_step`, `thread_step` all return tag `2`,
        // - `retire_me(42)` falls back to Erlang `{erlang_fallback, 42}`,
        // - passing Gen 1's `Resource<GenRes>` into Gen 2's `borrow_res/1` raises `error:badarg`,
        // - passing Gen 1's `Resource<GenRes>` into Gen 2's `check_res_status/1` reports
        //   `{stale_dev_resource, 1, 2}` with zero crash!
        type Gen2Checks = (
            bool,
            i64,
            (i64, i64, OwnedTerm),
            (i64, i64),
            (i64, i64),
            (Atom, i64),
            (Atom, Atom),
            (Atom, u32, u32),
        );
        let (same_pid, pdict_val, async_g2, fiber_g2, thread_g2, retire_g2, borrow_err, status_g1): Gen2Checks = node
            .eval_blocking(
                "dev_reent_mod",
                "run_gen2_checks",
                vec![OwnedTerm::encode(&9_i64).expect("encode arg"), gen1_res_term],
                TIMEOUT,
            )
            .expect("run_gen2_checks in Gen 2");
        assert!(same_pid);
        assert_eq!(pdict_val, 18);
        assert_eq!(async_g2.0, 2);
        assert_eq!(async_g2.1, 18);
        assert_eq!(fiber_g2, (2, 18));
        assert_eq!(thread_g2, (2, 18));
        assert_eq!(retire_g2, (atom("erlang_fallback"), 42));
        assert_eq!(
            borrow_err,
            (atom("error"), atom("badarg")),
            "Gen 2 typed decode of Gen 1 Resource<GenRes> must quarantine cleanly as error:badarg"
        );
        assert_eq!(
            status_g1,
            (atom("stale_dev_resource"), 1, 2),
            "Gen 2 must surface StaleDevResource {{ old_gen: 1, new_gen: 2 }}"
        );

        // Also confirm the Gen 1 resource returned by the completed `inflight_hold`
        // is cleanly quarantined by Gen 2.
        let inflight_borrow_err: (Atom, Atom) = node
            .eval_blocking(
                "dev_reent_mod",
                "try_borrow_res",
                vec![inflight_res_term],
                TIMEOUT,
            )
            .expect("try_borrow_res on inflight Gen 1 resource");
        assert_eq!(inflight_borrow_err, (atom("error"), atom("badarg")));

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
