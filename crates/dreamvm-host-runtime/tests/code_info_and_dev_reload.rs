//! Integration tests for `dreamvm:code_info/0,1` and `VmConfig::enable_dev_reload()`.
//!
//! The timed assertion bounds one full SDK evaluation round trip, not an isolated
//! scan measurement; the implementation's RPC-free, lock-bearing read path is
//! documented in `src/code_info.rs`.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

use std::process::Command;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ProcessHandle, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
use erly_symbols::{Atom, Pid};

fn compile_erl_bytes(otp: &OtpInstallation, mod_name: &str, src: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let erl_path = dir.path().join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).expect("write erl");
    let erlc = otp.executable("erlc").expect("erlc path");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir.path()).arg(&erl_path);
    let out = output_bounded(&mut cmd, Duration::from_secs(10));
    assert!(
        out.status.success(),
        "erlc failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.path().join(format!("{mod_name}.beam"))).expect("read beam")
}

#[test]
fn code_info_reports_dev_reload_and_lingering_old_code_pids_without_sys_get_state() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    // Version 1: spawns a bare `receive` loop that IGNORES `sys:get_state/2` system messages!
    let v1_beam = compile_erl_bytes(
        &otp,
        "dev_lingering_probe",
        r#"
-module(dev_lingering_probe).
-export([start_bare_loop/0, version/0, loop/1]).

version() -> 1.

start_bare_loop() ->
    Parent = self(),
    Pid = spawn(fun() ->
        Parent ! {ready, self()},
        loop(initial_state)
    end),
    receive
        {ready, Pid} -> Pid
    end.

loop(State) ->
    receive
        stop -> State
    end.
"#,
    );

    let v2_beam = compile_erl_bytes(
        &otp,
        "dev_lingering_probe",
        r#"
-module(dev_lingering_probe).
-export([start_bare_loop/0, version/0, loop/1]).

version() -> 2.

start_bare_loop() ->
    spawn(fun() -> loop(v2_state) end).

loop(State) ->
    receive
        stop -> State
    end.
"#,
    );

    // A second old-code module whose atom ID interns AFTER `dev_lingering_probe`
    // but whose name sorts BEFORE it, so the summary's `old_modules` order is
    // observable.
    let peer_v1_beam = compile_erl_bytes(
        &otp,
        "dev_a_old_code_peer",
        r#"
-module(dev_a_old_code_peer).
-export([version/0, loop/1]).

version() -> 1.

loop(State) ->
    receive
        stop -> State
    end.
"#,
    );
    let peer_v2_beam = compile_erl_bytes(
        &otp,
        "dev_a_old_code_peer",
        r#"
-module(dev_a_old_code_peer).
-export([version/0, loop/1]).

version() -> 2.

loop(State) ->
    receive
        stop -> State
    end.
"#,
    );

    let inspector_beam = compile_erl_bytes(
        &otp,
        "dev_code_info_inspector",
        r#"
-module(dev_code_info_inspector).
-export([check_summary/0, check_module/2]).

check_summary() ->
    Info = dreamvm:code_info(),
    Old = maps:get(old_modules, Info),
    %% `dev_a_old_code_peer` interns after `dev_lingering_probe` (higher atom
    %% ID) but sorts before it by name, so only a name-sorted report passes.
    {maps:get(dev_reload, Info),
     lists:member(dev_lingering_probe, Old),
     lists:member(dev_a_old_code_peer, Old),
     Old == lists:sort(Old),
     is_list(maps:get(native_crates, Info)),
     is_integer(maps:get(stale_resources, Info))}.

check_module(Mod, ExpectedPid) ->
    MInfo = dreamvm:code_info(Mod),
    Pids = maps:get(lingering_pids, MInfo),
    Sites = maps:get(lingering_sites, MInfo),
    HasLine = lists:any(fun(S) -> maps:get(line, S) > 0 end, Sites),
    {maps:get(kind, MInfo),
     maps:get(has_current, MInfo),
     maps:get(has_old_code, MInfo),
     lists:member(ExpectedPid, Pids),
     HasLine}.
"#,
    );

    // 1. Default VmConfig leaves `dev_reload => false`.
    let plain_vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(inspector_beam.clone()),
    )
    .expect("plain VM starts");
    let (plain_dev, _, _, _, _, _): (bool, bool, bool, bool, bool, bool) = plain_vm
        .node()
        .eval_blocking(
            "dev_code_info_inspector",
            "check_summary",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("eval check_summary on plain VM");
    assert!(
        !plain_dev,
        "default VmConfig must report dev_reload => false"
    );
    assert_eq!(plain_vm.stop_blocking(), ShutdownOutcome::Drained);

    // 2. `enable_dev_reload()` reports `dev_reload => true` and tracks lingering old-code PIDs!
    let dev_vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(v1_beam)
            .with_beam_bytes(peer_v1_beam)
            .with_beam_bytes(inspector_beam),
    )
    .expect("dev VM starts");
    let node = dev_vm.node();

    let v1: i64 = node
        .eval_blocking(
            "dev_lingering_probe",
            "version",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("version 1");
    assert_eq!(v1, 1);

    let lingering_pid: Pid = node
        .eval_blocking(
            "dev_lingering_probe",
            "start_bare_loop",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("start bare loop");

    node.load_beam_bytes_blocking(&v2_beam)
        .expect("hot-load v2");
    let v2: i64 = node
        .eval_blocking(
            "dev_lingering_probe",
            "version",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("version 2");
    assert_eq!(v2, 2);

    node.load_beam_bytes_blocking(&peer_v2_beam)
        .expect("hot-load peer v2");
    let peer_v2: i64 = node
        .eval_blocking(
            "dev_a_old_code_peer",
            "version",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("peer version 2");
    assert_eq!(peer_v2, 2);

    let t0 = Instant::now();
    let (is_dev, has_old_mod, has_peer_old, old_sorted, crates_list, stale_int): (
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
    ) = node
        .eval_blocking(
            "dev_code_info_inspector",
            "check_summary",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("check_summary");
    let elapsed = t0.elapsed();
    assert!(is_dev);
    assert!(has_old_mod);
    assert!(has_peer_old, "the peer's unpurged old module is reported");
    assert!(
        old_sorted,
        "old_modules must be name-sorted, not atom-ID-ordered"
    );
    assert!(crates_list);
    assert!(stale_int);
    assert!(
        elapsed < Duration::from_millis(250),
        "code_info/0 must be non-blocking, took {elapsed:?}"
    );

    let (kind, has_curr, has_old, found_pid, has_line): (Atom, bool, bool, bool, bool) = node
        .eval_blocking(
            "dev_code_info_inspector",
            "check_module",
            &[
                OwnedTerm::from_atom(atom("dev_lingering_probe")),
                OwnedTerm::encode(&lingering_pid).expect("encode pid"),
            ],
            Duration::from_secs(5),
        )
        .expect("check_module");
    assert_eq!(kind.as_str(), "beam_module");
    assert!(has_curr);
    assert!(has_old);
    assert!(
        found_pid,
        "lingering_pids must contain the parked v1 process"
    );
    assert!(
        has_line,
        "lingering_sites must resolve line > 0 from .beam Line chunk"
    );

    let handle: ProcessHandle = node
        .try_assume_pid_scope(&lingering_pid)
        .expect("local pid");
    node.send_blocking(&handle, atom("stop"))
        .expect("send stop");
    let _: OwnedTerm = handle.wait_blocking().expect("process exits");
    assert_eq!(dev_vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn newly_registered_dev_bif_clears_negative_bif_ic_cache_on_running_vm() {
    use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
    use dreamvm_core_bif::{BifRet, BifVal};
    use dreamvm_core_word::RawWord;

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => return,
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    // Module `neg_ic_probe` starts with a pure-BEAM fallback `calc() -> 10` (populating negative BifIC!).
    let caller_beam = compile_erl_bytes(
        &otp,
        "neg_ic_probe",
        r#"
-module(neg_ic_probe).
-export([entry/0, dyn_added/0]).
entry() -> ?MODULE:dyn_added().
dyn_added() -> 10.
"#,
    );

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(caller_beam),
    )
    .expect("start dev VM");
    let node = vm.node();

    // First call hits pure-BEAM `dyn_added/0` -> 10 (populating BifIC negative state!).
    let before: i64 = node
        .eval_blocking(
            "neg_ic_probe",
            "entry",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("first call");
    assert_eq!(before, 10);

    // Dynamically register a new dev BIF `neg_ic_probe:dyn_added/0` returning 777!
    fn dyn_added_env<'ctx, 'call, 'vm>(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(env.ctx.brand_raw(RawWord::small(777)))
    }
    static DYN_REG: CoreBifRegistration = CoreBifRegistration {
        module: "neg_ic_probe",
        function: "dyn_added",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: dyn_added_env,
        reentrant: None,
        native_impl: "neg_ic_crate",
        origin: "code_info_and_dev_reload",
    };
    CoreBifRegistry::upsert_dev_bif(&DYN_REG, "neg_ic_crate", 1).expect("dev row");

    // Next call on the dev-reload VM re-probes negative BifIC and immediately returns 777!
    let after: i64 = node
        .eval_blocking(
            "neg_ic_probe",
            "entry",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("second call after dev BIF upsert");
    assert_eq!(after, 777);

    // Retire the crate's dev rows: dispatch stops resolving them, but the
    // registry keeps the slot and still reports the crate's generation.
    let outcome = CoreBifRegistry::retire_dev_bifs("neg_ic_crate", 2);
    assert_eq!(outcome.retired, [("neg_ic_probe", "dyn_added", 0)]);
    assert!(outcome.kept.is_empty());

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_retired_dev_bif_hands_calls_back_to_the_erlang_definition() {
    use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
    use dreamvm_core_bif::{BifRet, BifVal};
    use dreamvm_core_word::RawWord;

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => return,
        Err(e) => panic!("OTP discovery failed: {e}"),
    };
    let beam = compile_erl_bytes(
        &otp,
        "retire_probe",
        r#"
-module(retire_probe).
-export([entry/0, local/0, gone/0, dangling/0]).
entry() -> ?MODULE:gone().
local() -> gone().
gone() -> 10.
dangling() ->
    [{M, F, A} || #{module := M, function := F, arity := A}
                      <- maps:get(dangling_imports, dreamvm:code_info())].
"#,
    );
    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam),
    )
    .expect("start dev VM");
    let node = vm.node();
    let call_fn = |function: &str| -> i64 {
        node.eval_blocking(
            "retire_probe",
            function,
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| panic!("call {function}: {e:?}"))
    };
    let call = || call_fn("entry");
    let dangling = || -> Vec<(String, String, u32)> {
        node.eval_blocking(
            "retire_probe",
            "dangling",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("code_info dangling imports")
    };

    fn native_gone<'ctx, 'call, 'vm>(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(env.ctx.brand_raw(RawWord::small(777)))
    }
    static GONE: CoreBifRegistration = CoreBifRegistration {
        module: "retire_probe",
        function: "gone",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: native_gone,
        reentrant: None,
        native_impl: "retire_crate",
        origin: "code_info_and_dev_reload",
    };
    CoreBifRegistry::upsert_dev_bif(&GONE, "retire_crate", 1).expect("dev row");
    // Twice, so the call site has cached the native slot.
    assert_eq!(call(), 777);
    assert_eq!(call(), 777);

    // Registered after the module loaded, so local calls run the Erlang code.
    assert_eq!(call_fn("local"), 10);

    // The crate's generation 1 imports a function the module does not export.
    dreamvm_resources::record_dev_crate_beam_imports(
        "retire_crate",
        vec![("retire_probe".to_owned(), "absent".to_owned(), 1)],
    );
    assert!(dangling().contains(&("retire_probe".to_owned(), "absent".to_owned(), 1)));

    // Generation 2 of the crate registers no function and imports nothing.
    let outcome = CoreBifRegistry::retire_dev_bifs("retire_crate", 2);
    assert_eq!(outcome.retired, [("retire_probe", "gone", 0)]);
    assert!(outcome.kept.is_empty());
    dreamvm_resources::record_dev_crate_beam_imports("retire_crate", Vec::new());
    assert_eq!(call(), 10);
    assert_eq!(call(), 10);
    assert!(dangling().is_empty());

    // Generation 3 defines it again: the call site that cached its slot runs it.
    CoreBifRegistry::upsert_dev_bif(&GONE, "retire_crate", 3).expect("dev row");
    assert_eq!(call(), 777);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_dev_bif_a_loaded_module_was_patched_with_is_kept_rather_than_retired() {
    use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
    use dreamvm_core_bif::{BifRet, BifVal};
    use dreamvm_core_word::RawWord;

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => return,
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    fn native_gone<'ctx, 'call, 'vm>(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(env.ctx.brand_raw(RawWord::small(777)))
    }
    static GONE: CoreBifRegistration = CoreBifRegistration {
        module: "retire_loaded_probe",
        function: "gone",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: native_gone,
        reentrant: None,
        native_impl: "retire_loaded_crate",
        origin: "code_info_and_dev_reload",
    };
    // Registered before the module loads, as a prebuilt crate's rows are.
    CoreBifRegistry::upsert_dev_bif(&GONE, "retire_loaded_crate", 1).expect("dev row");

    let beam = compile_erl_bytes(
        &otp,
        "retire_loaded_probe",
        r#"
-module(retire_loaded_probe).
-export([entry/0, local/0, gone/0]).
entry() -> ?MODULE:gone().
local() -> gone().
gone() -> 10.
"#,
    );
    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam),
    )
    .expect("start dev VM");
    let node = vm.node();
    let call = |function: &str| -> i64 {
        node.eval_blocking(
            "retire_loaded_probe",
            function,
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| panic!("call {function}: {e:?}"))
    };
    assert_eq!(call("entry"), 777);
    assert_eq!(call("local"), 777);

    // The loader replaced `gone/0`'s entry with the row, so no Erlang
    // definition is left to return to: the row is kept and keeps serving.
    let outcome = CoreBifRegistry::retire_dev_bifs("retire_loaded_crate", 2);
    assert_eq!(outcome.kept, [("retire_loaded_probe", "gone", 0)]);
    assert!(outcome.retired.is_empty());
    assert_eq!(call("entry"), 777);
    assert_eq!(call("local"), 777);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
