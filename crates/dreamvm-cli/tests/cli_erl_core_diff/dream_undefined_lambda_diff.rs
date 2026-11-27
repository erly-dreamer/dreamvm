//! Calling a fun whose module has no current code, against C BEAM.
//!
//! `call_fun` in beam_common.c sends such a call to the process's error
//! handler, `error_handler:undefined_lambda(Module, Fun, Args)`, which loads
//! the module and applies the fun, or raises `undef` with `{Fun, Args, []}` as
//! the top frame. Loaded code that does not define the fun gives `badfun`.
//!
//! The single-node probe decodes funs with `binary_to_term/1` while their
//! module is unloaded (`undefined_lambda_probe`). The two-node case sends funs
//! from a pinned OTP driver to a node under test that has the module on its
//! code path (appended, as `-pz` does) but not loaded: OTP `erl` for the reference and `dreamvm erl` for
//! DREAM. Both must report the same results.

#[allow(unused_imports)]
use crate::support;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use dreamvm_test::toolchain::{OtpInstallation, SpawnedEpmd, free_port};

const WALL: Duration = Duration::from_secs(60);

fn fixture_dir() -> std::path::PathBuf {
    let probe = dreamvm_test_support::fixtures::fixture_path("undefined_lambda_probe");
    probe
        .parent()
        .expect("fixture has a parent directory")
        .to_path_buf()
}

/// The `RESULT=` line of a run, which follows any error reports.
fn result_line(output: &support::Run, who: &str) -> String {
    assert!(
        !output.timed_out && output.status.success(),
        "{who} failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    output
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("RESULT="))
        .unwrap_or_else(|| panic!("{who} printed no RESULT= line:\n{}", output.stdout))
        .to_owned()
}

fn node_command(otp: &OtpInstallation, dream: bool) -> Command {
    let mut command = if dream {
        let mut command = Command::new(support::dream_bin());
        command.arg("erl");
        command
    } else {
        Command::new(otp.executable("erl").expect("pinned erl"))
    };
    command
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn decoded_fun_of_unloaded_module_goes_to_undefined_lambda_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let eval = "io:format(\"RESULT=~0p~n\", [undefined_lambda_probe:run()]), halt(0).";
    let mut lines = Vec::new();
    for (who, dream) in [("C BEAM", false), ("DREAM", true)] {
        let mut command = node_command(&otp, dream);
        command
            .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixture_dir())
            .args(["-eval", eval]);
        lines.push(result_line(&support::run_bounded(command, WALL), who));
    }
    assert!(
        lines[0].contains("{target_call,{ok,{target,7}}}"),
        "OTP sanity: the decoded target fun autoloads its module: {}",
        lines[0]
    );
    assert_eq!(lines[1], lines[0]);
}

struct NodeGuard(Child);

impl Drop for NodeGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn fun_sent_to_a_node_without_its_module_loads_it_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(otp.root(), epmd_port).expect("private EPMD");
    let cookie = "undefined_lambda_cookie";
    // A node that fails writes its crash dump to its working directory.
    let scratch = support::tempdir("undefined-lambda-nodes");
    let mut lines = Vec::new();
    for (who, name, dream) in [
        ("C BEAM", "ul_callee_otp", false),
        ("DREAM", "ul_callee_dream", true),
    ] {
        let mut callee = node_command(&otp, dream);
        callee
            .current_dir(&scratch)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-sname", name, "-setcookie", cookie, "-pz"])
            .arg(fixture_dir())
            .args(["-eval", "receive stop -> halt() end."])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _callee = NodeGuard(callee.spawn().expect("start the node under test"));

        // The driver has the module loaded. The callee runs the target's funs with
        // `rpc:call(erlang, apply)`, then after purging it with `spawn/2`, and last an
        // absent module's fun, whose `undef` comes back through `rpc`.
        let eval = format!(
            "{{ok,H}}=inet:gethostname(), N=list_to_atom(\"{name}@\"++H), \
             Wait=fun W(0) -> timeout; W(K) -> case net_adm:ping(N) of pong -> ok; \
                 pang -> timer:sleep(100), W(K-1) end end, ok=Wait(150), \
             Me=self(), \
             Before=rpc:call(N, erlang, module_loaded, [undefined_lambda_target]), \
             Applied=rpc:call(N, erlang, apply, [undefined_lambda_target:make(3), []]), \
             Loaded=rpc:call(N, erlang, module_loaded, [undefined_lambda_target]), \
             true=rpc:call(N, code, delete, [undefined_lambda_target]), \
             _=rpc:call(N, code, purge, [undefined_lambda_target]), \
             Purged=rpc:call(N, erlang, module_loaded, [undefined_lambda_target]), \
             spawn(N, undefined_lambda_target:notify(Me)), \
             Spawned=receive {{ran, From}} -> From =:= N after 10000 -> timeout end, \
             Bin=term_to_binary(undefined_lambda_target:make(4)), \
             Absent=binary_to_term(binary:replace(Bin, <<\"undefined_lambda_target\">>, \
                 <<\"undefined_lambda_absent\">>, [global])), \
             {{badrpc, {{'EXIT', {{undef, [Top | _]}}}}}}=rpc:call(N, erlang, apply, [Absent, []]), \
             io:format(\"RESULT=~0p~n\", [{{Before, Applied, Loaded, Purged, Spawned, \
                 Top =:= {{Absent, [], []}}}}]), \
             rpc:cast(N, erlang, halt, []), halt(0)."
        );
        let mut driver = Command::new(otp.executable("erl").expect("pinned erl"));
        driver
            .current_dir(&scratch)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                "ul_driver",
                "-setcookie",
                cookie,
                "-pz",
            ])
            .arg(fixture_dir())
            .args(["-eval", &eval]);
        lines.push(result_line(
            &support::run_bounded(driver, WALL),
            &format!("{who} driver"),
        ));
    }
    assert_eq!(
        lines[0], "{false,{target,3},true,false,true,true}",
        "OTP sanity: the probe measures what it claims"
    );
    assert_eq!(lines[1], lines[0]);
}
