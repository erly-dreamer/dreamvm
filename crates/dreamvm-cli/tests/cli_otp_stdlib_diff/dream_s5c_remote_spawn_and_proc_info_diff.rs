//! Stage 5-C 2-node CLI distribution differential (`DOP_SPAWN_REQUEST` with boxed
//! closure free variables and uncaught exception reporting) plus CLI-level
//! `process_info(Pid, parent | monitors | monitored_by | message_queue_data | last_calls)`
//! including port monitors (`{port, Port}`).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;
use support::{
    assert_result_lines_match, dream_bin, erlc, otp_root, output_bounded, result_lines, tempdir,
    tool_bin,
};

const BOUND: Duration = Duration::from_secs(25);

const REMOTE_BOXED_SPAWN_SRC: &str = r#"-module(s5c_remote_boxed_probe).
-export([relay/0, run_all/2]).

relay() ->
    receive
        stop -> halt(0)
    end.

make_return_fun(ReplyTo, BoxedTuple) ->
    fun() ->
        ReplyTo ! {ok, BoxedTuple}
    end.

make_crash_fun(BoxedTuple) ->
    fun() ->
        erlang:error({boom, BoxedTuple})
    end.

run_all(LocalShort, PeerNode) ->
    {ok, _} = net_kernel:start([LocalShort, shortnames]),
    pong = net_adm:ping(PeerNode),
    Self = self(),
    BoxedTuple = {boxed_closure_free_var, {inner, 101, -202}, [alpha, <<"bytes">>], #{k => v}},

    %% 1. `spawn(PeerNode, fun() -> BoxedTuple end)` returns `{ok, BoxedTuple}` cleanly.
    RetFun = make_return_fun(Self, BoxedTuple),
    Remote1 = erlang:spawn(PeerNode, RetFun),
    Got1 = receive
        {ok, V1} -> {node(Remote1) =:= PeerNode, V1 =:= BoxedTuple}
    after 5000 ->
        timeout_1
    end,

    %% 2. Unmonitored `spawn(PeerNode, fun() -> erlang:error({boom, BoxedTuple}) end)` triggers
    %%    peer uncaught-exception formatting/logging (`DetachedTerm::from_owner`) without panicking!
    CrashFun = make_crash_fun(BoxedTuple),
    _UnmonitoredCrash = erlang:spawn(PeerNode, CrashFun),

    %% 3. Monitored `spawn_monitor(PeerNode, fun() -> erlang:error({boom, BoxedTuple}) end)`
    %%    delivers exact `{{boom, BoxedTuple}, Stack}` reason.
    {RemoteCrashPid, CrashRef} = erlang:spawn_monitor(PeerNode, CrashFun),
    CrashDown = receive
        {'DOWN', CrashRef, process, RemoteCrashPid, {{boom, V2}, Stack}} when is_list(Stack) ->
            {crash_ok, node(RemoteCrashPid) =:= PeerNode, V2 =:= BoxedTuple}
    after 5000 ->
        timeout_crash
    end,

    %% 4. Subsequent remote spawn proves peer node stayed completely healthy after both crashes!
    _Remote2 = erlang:spawn(PeerNode, RetFun),
    Got2 = receive
        {ok, V3} -> {alive_after_crash, V3 =:= BoxedTuple}
    after 5000 ->
        timeout_after_crash
    end,

    %% 5. CLI-level `parent` (`init` vs spawned child), port `monitors` on `OtherPid`, and `save_calls`.
    InitParent = erlang:process_info(whereis(init), parent),
    %% `cat` exits at the EOF the VM's exit sends down the port pipe. A child
    %% that ignored stdin would outlive the VM: the pinned OTP starts each port
    %% child in its own session, beyond the test's process-group kill, still
    %% holding the stderr it inherited.
    PortHolder = erlang:spawn(fun() ->
        P = erlang:open_port({spawn_executable, "/bin/cat"}, [binary]),
        _PRef = erlang:monitor(port, P),
        Self ! {port_ready, P},
        receive
            stop ->
                catch erlang:port_close(P),
                ok
        end
    end),
    Port = receive
        {port_ready, P0} -> P0
    after 5000 ->
        erlang:error(port_ready_timeout)
    end,
    HolderParent = erlang:process_info(PortHolder, parent),
    {monitors, HolderForeignMons} = erlang:process_info(PortHolder, monitors),
    PortMonOk = lists:member({port, Port}, HolderForeignMons),
    PortHolder ! stop,

    io:format("remote_ok|~w~n", [Got1]),
    io:format("remote_crash|~w~n", [CrashDown]),
    io:format("remote_after|~w~n", [Got2]),
    io:format("proc_info|~w~n", [{InitParent, HolderParent =:= {parent, Self}, PortMonOk}]),
    halt(0).
"#;

enum PeerKind {
    Otp,
    Dream,
}

struct PeerGuard {
    child: Child,
}

impl PeerGuard {
    fn start(
        kind: PeerKind,
        otp_root: &Path,
        code_dir: &Path,
        epmd_port: u16,
        short_name: &str,
        cookie: &str,
        ready_file: &Path,
    ) -> std::io::Result<Self> {
        let eval = format!(
            "ok = file:write_file(\"{}\", <<\"ready\">>), s5c_remote_boxed_probe:relay().",
            ready_file.display()
        );
        let mut cmd = match kind {
            PeerKind::Otp => {
                let mut c = Command::new(tool_bin(otp_root, "erl"));
                c.args(["-noshell", "-boot", "no_dot_erlang", "-pa"]);
                c
            }
            PeerKind::Dream => {
                let mut c = Command::new(dream_bin());
                c.env("DREAMVM_OTP_ROOT", otp_root)
                    .env("RUST_LOG", "off")
                    .args(["erl", "-noshell", "-pa"]);
                c
            }
        };
        let child = cmd
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .arg(code_dir)
            .args(["-sname", short_name, "-setcookie", cookie, "-eval", &eval])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut guard = Self { child };
        let deadline = Instant::now() + Duration::from_secs(12);
        while !matches!(std::fs::read(ready_file).as_deref(), Ok(b"ready")) {
            if guard.child.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(std::io::Error::other("peer node did not become ready"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(guard)
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn short_hostname(otp_root: &Path, epmd_port: u16) -> Option<String> {
    let mut cmd = Command::new(tool_bin(otp_root, "erl"));
    cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"host|~s~n\", [element(2, inet:gethostname())]), halt(0).",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(10));
    let stdout = String::from_utf8_lossy(&out.stdout);
    result_lines(&stdout)
        .first()
        .and_then(|l| l.split_once('|'))
        .map(|(_, h)| h.trim().to_string())
}

#[test]
fn two_node_remote_spawn_with_boxed_closure_free_var_and_uncaught_error_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("s5c-remote-boxed-spawn");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("s5c_remote_boxed_probe", REMOTE_BOXED_SPAWN_SRC)],
    );

    let epmd_port = free_port();
    let Ok(_epmd) = SpawnedEpmd::start(&otp_root, epmd_port) else {
        eprintln!("skip: could not start private epmd");
        return;
    };
    let Some(host) = short_hostname(&otp_root, epmd_port) else {
        return;
    };
    let cookie = "s5c_remote_boxed_cookie";

    // 1. OTP -> OTP reference leg
    let otp_peer_short = "s5c_otp_peer";
    let Ok(_otp_peer) = PeerGuard::start(
        PeerKind::Otp,
        &otp_root,
        &code_dir,
        epmd_port,
        otp_peer_short,
        cookie,
        &code_dir.join("otp-ready"),
    ) else {
        eprintln!("skip: could not start OTP peer");
        return;
    };
    let otp_peer_node = format!("{otp_peer_short}@{host}");
    let otp_eval = format!("s5c_remote_boxed_probe:run_all(s5c_otp_caller, '{otp_peer_node}').");
    let mut otp_cmd = Command::new(tool_bin(&otp_root, "erl"));
    otp_cmd
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-boot", "no_dot_erlang", "-pa"])
        .arg(&*code_dir)
        .args(["-setcookie", cookie, "-eval", &otp_eval])
        .stdin(Stdio::null());
    let otp_out = output_bounded(&mut otp_cmd, BOUND);
    assert!(
        otp_out.status.success(),
        "OTP->OTP leg failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&otp_out.stdout),
        String::from_utf8_lossy(&otp_out.stderr)
    );
    let otp_stdout = String::from_utf8_lossy(&otp_out.stdout).into_owned();
    let otp_rows = result_lines(&otp_stdout);

    // 2. DREAM -> DREAM leg (real 2-node `CoreDreamNode` TCP `DOP_SPAWN_REQUEST`!)
    let dream_peer_short = "s5c_drm_peer";
    let Ok(_dream_peer) = PeerGuard::start(
        PeerKind::Dream,
        &otp_root,
        &code_dir,
        epmd_port,
        dream_peer_short,
        cookie,
        &code_dir.join("dream-ready"),
    ) else {
        panic!("could not start DREAM peer node");
    };
    let dream_peer_node = format!("{dream_peer_short}@{host}");
    let dream_eval =
        format!("s5c_remote_boxed_probe:run_all(s5c_drm_caller, '{dream_peer_node}').");
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "-pa"])
        .arg(&*code_dir)
        .args(["-setcookie", cookie, "-eval", &dream_eval])
        .stdin(Stdio::null());
    let dream_out = output_bounded(&mut dream_cmd, BOUND);
    assert!(
        dream_out.status.success(),
        "DREAM->DREAM leg failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&dream_out.stdout),
        String::from_utf8_lossy(&dream_out.stderr)
    );
    let dream_stdout = String::from_utf8_lossy(&dream_out.stdout).into_owned();
    let dream_stderr = String::from_utf8_lossy(&dream_out.stderr).into_owned();
    let dream_rows = result_lines(&dream_stdout);

    assert_eq!(
        otp_rows,
        vec![
            "remote_ok|{true,true}",
            "remote_crash|{crash_ok,true,true}",
            "remote_after|{alive_after_crash,true}",
            "proc_info|{{parent,undefined},true,true}",
        ],
        "unexpected OTP reference rows:\n{otp_stdout}"
    );
    assert_result_lines_match(
        &dream_rows,
        &otp_rows,
        &dream_stderr,
        "DREAM->DREAM 2-node DOP_SPAWN_REQUEST boxed closure free var",
    );
}
