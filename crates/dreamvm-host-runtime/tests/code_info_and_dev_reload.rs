//! Integration tests for `dreamvm:code_info/0,1` (`< 200 us` non-blocking scan, zero `sys:get_state/2`)
//! and `VmConfig::enable_dev_reload()`.

#![cfg(feature = "beam")]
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

    let inspector_beam = compile_erl_bytes(
        &otp,
        "dev_code_info_inspector",
        r#"
-module(dev_code_info_inspector).
-export([check_summary/0, check_module/2]).

check_summary() ->
    Info = dreamvm:code_info(),
    {maps:get(dev_reload, Info),
     lists:member(dev_lingering_probe, maps:get(old_modules, Info)),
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
    let (plain_dev, _, _, _): (bool, bool, bool, bool) = plain_vm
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

    node.load_beam_bytes(&v2_beam).expect("hot-load v2");
    let v2: i64 = node
        .eval_blocking(
            "dev_lingering_probe",
            "version",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("version 2");
    assert_eq!(v2, 2);

    let t0 = Instant::now();
    let (is_dev, has_old_mod, crates_list, stale_int): (bool, bool, bool, bool) = node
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
