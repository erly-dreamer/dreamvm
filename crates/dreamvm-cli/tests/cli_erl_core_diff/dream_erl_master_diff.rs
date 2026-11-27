//! End-to-end parity for OTP's `erl -master Node` launcher mode.
//!
//! A master child does not merely connect to `Node`. During kernel boot OTP's
//! `file_server` RPCs to the master's `file_server_2` and retains a monitored
//! remote pid behind its local relay; `user_sup` RPCs to the master's `user`
//! process and forwards child I/O through its local relay. These tests run the
//! pinned OTP and DREAM on both sides of that boundary and require all three
//! observable effects: boot completion, a remote file-server monitor, and a
//! child `io:format` line arriving on the master's stdout.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

#[allow(unused_imports)]
use crate::support;

fn local_hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|hostname| hostname.trim().to_owned())
        .filter(|hostname| !hostname.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_owned())
}

struct MasterGuard {
    child: Child,
    stdout: BufReader<ChildStdout>,
    prefix: String,
    stderr: Option<JoinHandle<String>>,
}

impl MasterGuard {
    fn start(command: &mut Command) -> std::io::Result<Self> {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped master stdout");
        let mut reader = BufReader::new(stdout);
        let stderr = child.stderr.take().expect("piped master stderr");
        let stderr = std::thread::spawn(move || {
            let mut stderr = stderr;
            let mut output = String::new();
            let _ = stderr.read_to_string(&mut output);
            output
        });

        let mut prefix = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            prefix.push_str(&line);
            if line.contains("MASTER_READY") {
                return Ok(Self {
                    child,
                    stdout: reader,
                    prefix,
                    stderr: Some(stderr),
                });
            }
        }

        let status = child.wait()?;
        let stderr = stderr.join().unwrap_or_default();
        panic!("master exited before readiness ({status})\nstdout:\n{prefix}\nstderr:\n{stderr}");
    }

    fn finish(mut self) -> (std::process::ExitStatus, String, String) {
        let mut stdout = std::mem::take(&mut self.prefix);
        self.stdout
            .read_to_string(&mut stdout)
            .expect("read master stdout");
        let status = self.child.wait().expect("wait for master");
        let stderr = self
            .stderr
            .take()
            .expect("master stderr reader")
            .join()
            .unwrap_or_default();
        (status, stdout, stderr)
    }
}

impl Drop for MasterGuard {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn master_eval() -> &'static str {
    "spawn(fun() -> timer:sleep(60000), halt(3) end), \
     register(master_probe, self()), \
     io:format(\"MASTER_READY~n\", []), \
     receive \
       {child_result, _Child, RemoteFile, CwdOk, UserLocal} -> \
         io:format(\"MASTER_RESULT=~p~n\", [{RemoteFile,CwdOk,UserLocal}]), \
         timer:sleep(1000), halt(0) \
     after 50000 -> io:format(\"MASTER_TIMEOUT~n\", []), halt(4) end."
}

fn child_eval(master: &str) -> String {
    format!(
        "F = whereis(file_server_2), \
         {{monitors, Monitors}} = process_info(F, monitors), \
         RemoteFile = lists:any(\
           fun({{process, P}}) -> node(P) =:= '{master}'; (_) -> false end, \
           Monitors), \
         CwdOk = case file:get_cwd() of {{ok, Cwd}} when is_list(Cwd) -> true; _ -> false end, \
         U = whereis(user), \
         UserLocal = is_pid(U) andalso node(U) =:= node(), \
         io:format(\"CHILD_RELAY=~p~n\", [node()]), \
         {{master_probe, '{master}'}} ! \
           {{child_result, node(), RemoteFile, CwdOk, UserLocal}}, \
         timer:sleep(200), halt(0)."
    )
}

fn assert_master_relay_result(direction: &str, child: std::process::Output, master: MasterGuard) {
    assert!(
        child.status.success(),
        "{direction}: child failed ({})\nstdout:\n{}\nstderr:\n{}",
        child.status,
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    let (status, stdout, stderr) = master.finish();
    assert!(
        status.success(),
        "{direction}: master failed ({status})\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("MASTER_RESULT={true,true,true}"),
        "{direction}: file relay must monitor a master pid and file:get_cwd/user relay must work\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("CHILD_RELAY="),
        "{direction}: child io must be forwarded through user_sup's master relay\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn erl_master_file_and_user_relays_work_in_both_otp_dream_directions() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");
    let host = local_hostname();
    let cookie = format!("dream_master_{}", std::process::id());

    // OTP master -> DREAM child. The child cannot reach its `-eval` unless its
    // kernel-mode file and user relays both complete during DREAM's boot.
    let otp_master_short = format!("otp_master_{}", std::process::id());
    let otp_master = format!("{otp_master_short}@{host}");
    let mut otp_master_cmd = Command::new(otp_root.join("bin/erl"));
    otp_master_cmd
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-sname",
            &otp_master_short,
            "-setcookie",
            &cookie,
            "-eval",
            master_eval(),
        ]);
    let otp_master_guard = MasterGuard::start(&mut otp_master_cmd).expect("start OTP master");
    let dream_child_short = format!("dream_child_{}", std::process::id());
    let dream_child = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-sname",
            &dream_child_short,
            "-setcookie",
            &cookie,
            "-master",
            &otp_master,
            "-eval",
            &child_eval(&otp_master),
        ])
        .output()
        .expect("run DREAM master child");
    assert_master_relay_result("OTP master -> DREAM child", dream_child, otp_master_guard);

    // DREAM master -> OTP child. This proves DREAM exposes real remote `user`
    // and `file_server_2` services to the pinned OTP child's stock relay code.
    let dream_master_short = format!("dream_master_{}", std::process::id());
    let dream_master = format!("{dream_master_short}@{host}");
    let mut dream_master_cmd = Command::new(support::dream_bin());
    dream_master_cmd
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-sname",
            &dream_master_short,
            "-setcookie",
            &cookie,
            "-eval",
            master_eval(),
        ]);
    let dream_master_guard = MasterGuard::start(&mut dream_master_cmd).expect("start DREAM master");
    let otp_child_short = format!("otp_child_{}", std::process::id());
    let otp_child = Command::new(otp_root.join("bin/erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-sname",
            &otp_child_short,
            "-setcookie",
            &cookie,
            "-master",
            &dream_master,
            "-eval",
            &child_eval(&dream_master),
        ])
        .output()
        .expect("run OTP master child");
    assert_master_relay_result("DREAM master -> OTP child", otp_child, dream_master_guard);
}

/// The same-engine cell the mixed matrix above omits, and the only one real
/// `slave` traffic takes: `slave:mk_cmd/5` builds `Prog -detached -noinput
/// -master <MasterNode> ...` from `init:get_argument(progname)`
/// (`lib/stdlib/src/slave.erl`), and DREAM prepends its own runtime shim
/// directory to a port child's PATH, so the `erl` a DREAM master spawns is
/// DREAM.
///
/// The child's kernel start is what makes this a liveness test rather than a
/// connectivity one: `file_server:do_start/1` and `user_sup:start_relay/1` both
/// `rpc:call/4` the master while `kernel` is starting, and `rpc:call/4` is
/// `call/5` with `infinity` (`lib/kernel/src/rpc.erl`), so neither has a
/// deadline of its own. A child that stops servicing its distribution socket
/// while the boot driver drives the boot script leaves both replies unread until
/// the connection ages out on tick timeout.
#[test]
fn erl_master_relays_work_for_the_dream_to_dream_pair() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");
    let host = local_hostname();
    let cookie = format!("dream_pair_{}", std::process::id());

    let master_short = format!("dd_master_{}", std::process::id());
    let master = format!("{master_short}@{host}");
    let mut master_cmd = Command::new(support::dream_bin());
    master_cmd
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-sname",
            &master_short,
            "-setcookie",
            &cookie,
            "-eval",
            master_eval(),
        ]);
    let master_guard = MasterGuard::start(&mut master_cmd).expect("start DREAM master");
    let child_short = format!("dd_child_{}", std::process::id());
    let child = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-sname",
            &child_short,
            "-setcookie",
            &cookie,
            "-master",
            &master,
            "-eval",
            &child_eval(&master),
        ])
        .output()
        .expect("run DREAM master child");
    assert_master_relay_result("DREAM master -> DREAM child", child, master_guard);
}

/// A master child whose `-epmd_module` never contacts EPMD still relays its
/// file server and `user` through the master, because kernel starts `net_sup`
/// (and with it the registrar and `net_kernel`) before `file_server` and
/// `user_sup` call the master. The registrar resolves the master from the
/// kernel environment, so the child reaches it on a known port.
#[test]
fn erl_master_relays_work_through_a_custom_epmd_module_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");
    let host = local_hostname();
    let cookie = format!("dream_master_epmd_{}", std::process::id());
    let directory = support::tempdir("master-custom-epmd");
    std::fs::write(
        directory.join("address_resolver_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("address_resolver_probe"),
    )
    .expect("write resolver probe");

    for (direction, child_bin, prefix) in [
        (
            "OTP master -> OTP custom-epmd child",
            otp_root.join("bin/erl"),
            &[][..],
        ),
        (
            "OTP master -> DREAM custom-epmd child",
            support::dream_bin(),
            &["erl"][..],
        ),
    ] {
        let master_port = free_port().to_string();
        let master_short = format!("epmd_master_{}_{}", std::process::id(), prefix.len());
        let master = format!("{master_short}@{host}");
        let mut master_cmd = Command::new(otp_root.join("bin/erl"));
        master_cmd
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                &master_short,
                "-setcookie",
                &cookie,
                "-kernel",
                "inet_dist_listen_min",
                &master_port,
                "inet_dist_listen_max",
                &master_port,
                "-eval",
                master_eval(),
            ]);
        let master_guard = MasterGuard::start(&mut master_cmd).expect("start OTP master");
        let child_short = format!("epmd_child_{}_{}", std::process::id(), prefix.len());
        let child = Command::new(child_bin)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .current_dir(&directory)
            .args(prefix)
            .args([
                "-noshell",
                "-sname",
                &child_short,
                "-setcookie",
                &cookie,
                "-pa",
                ".",
                "-epmd_module",
                "address_resolver_probe",
                "-kernel",
                "resolver_mode",
                "full",
                "resolver_peer_port",
                &master_port,
                "-master",
                &master,
                "-eval",
                &child_eval(&master),
            ])
            .output()
            .expect("run custom-epmd master child");
        assert_master_relay_result(direction, child, master_guard);
    }
}
