//! Two-node differential: a dial resolves its peer through a custom
//! `epmd_module`, against the pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! OTP's `inet_tcp_dist` setup asks the `epmd_module` where a peer listens
//! (`fam_setup/4`): `address_please(Name, Host, Family)` answers an address and
//! port, or only an address whose port `port_please(Name, Ip)` then answers, and
//! any other answer leaves the node unreachable. That is how a node runs without
//! EPMD, for example in a container whose peers listen on known ports. The calls
//! come from a setup process, not from `net_kernel` itself.
//!
//! # Topology
//!
//! One OTP peer node (`erl -sname`, private epmd) listens on a fixed port. The
//! node under test, OTP `erl` for the reference and `dreamvm erl` for DREAM,
//! starts distribution with the `address_resolver_probe` registrar, which never
//! contacts EPMD, and pings the peer in each resolver mode.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// The OTP peer node, listening on `port`.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(
        otp_root: &Path,
        epmd_port: u16,
        node: &str,
        cookie: &str,
        port: u16,
    ) -> std::io::Result<Self> {
        let port = port.to_string();
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-kernel",
                "connect_all",
                "false",
                "inet_dist_listen_min",
                &port,
                "inet_dist_listen_max",
                &port,
                "-eval",
                "receive after infinity -> ok end.",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(1500));
        Ok(Self { peer })
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.peer.kill();
        let _ = self.peer.wait();
    }
}

fn checked_output(label: &str, cmd: &mut Command, wall: Duration) -> support::Run {
    let out = support::spawn_bounded(cmd).wait(wall);
    assert!(
        !out.timed_out && out.status.success(),
        "{label} timed_out={} exited with {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.timed_out,
        out.status,
        stdout = out.stdout,
        stderr = out.stderr,
    );
    out
}

fn er_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("ER="))
        .map(str::to_owned)
        .collect()
}

/// Each arm sets the resolver mode, pings the peer, and reports the ping result
/// and the resolution calls it saw, each caller's in the order it made them,
/// with each caller reduced to whether it is a process other than `net_kernel`
/// and each name printed as an atom. A successful OTP dial resolves twice: its
/// setup-check process asks `select/1`, then its setup process resolves the
/// address it connects to. The callers' reports reach the observer from
/// different processes, which OTP orders only per sender, so the per-caller
/// sequences are compared sorted.
fn probe_eval_src(uname: &str, peer_short: &str, host: &str, cookie: &str, port: u16) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"ER=~s|~w~n\",[K,V]) end, \
         ok=application:set_env(kernel,epmd_module,address_resolver_probe), \
         ok=application:set_env(kernel,resolver_observer,self()), \
         ok=application:set_env(kernel,resolver_peer_port,{port}), \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         true=erlang:set_cookie(node(), {cookie}), \
         P='{peer_short}@{host}', \
         Calls=fun C(Acc) -> receive \
                   {{address_please,Pid,Name,Host,Family}} -> \
                       C([{{address_please,Pid=/=whereis(net_kernel),list_to_atom(Name), \
                            list_to_atom(Host),Family}}|Acc]); \
                   {{port_please,Pid,Name,Ip}} -> \
                       C([{{port_please,Pid=/=whereis(net_kernel),list_to_atom(Name),Ip}}|Acc]) \
                 after 300 -> \
                     lists:foldl(fun(Call,Seen) -> \
                                     case lists:member(Call,Seen) of \
                                         true -> Seen; \
                                         false -> Seen ++ [Call] \
                                     end \
                                 end,[],lists:reverse(Acc)) end end, \
         Down=fun W(N) -> case lists:member(P,nodes()) of \
                  false -> ok; \
                  true when N > 0 -> receive after 10 -> W(N-1) end end end, \
         Arm=fun(Mode) -> ok=application:set_env(kernel,resolver_mode,Mode), \
                          R=net_adm:ping(P), Seen=Calls([]), \
                          erlang:disconnect_node(P), ok=Down(1000), {{R,Seen}} end, \
         Pr(\"full\", Arm(full)), \
         Pr(\"split\", Arm(split)), \
         Pr(\"refuse\", Arm(refuse)), \
         halt(0)."
    )
}

#[test]
fn custom_epmd_module_resolves_dials_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start a private epmd ({e})");
            return;
        }
    };

    let cookie = "resolver_diff_cookie";
    let peer_short = "resolverpeer";
    let peer_port = free_port();
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie, peer_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start the OTP peer node ({e})");
            return;
        }
    };

    let host_probe = checked_output(
        "OTP hostname probe",
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ]),
        Duration::from_secs(5),
    );
    let Some(host) = host_probe
        .stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("HOST="))
        .map(str::to_owned)
    else {
        eprintln!(
            "SKIP: could not resolve the short hostname; stdout={:?}, stderr={:?}",
            host_probe.stdout, host_probe.stderr
        );
        return;
    };

    let directory = support::tempdir("epmd-module-resolver");
    std::fs::write(
        directory.join("address_resolver_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("address_resolver_probe"),
    )
    .expect("write resolver probe");

    let address = format!("{{address_please,true,{peer_short},{host},inet}}");
    let expected: Vec<String> = [
        format!("full|{{pong,[{address}]}}"),
        format!("split|{{pong,[{address},{{port_please,true,{peer_short},{{127,0,0,1}}}}]}}"),
        format!("refuse|{{pang,[{address}]}}"),
    ]
    .into();

    let run = |label: &str, mut cmd: Command, uname: &str| {
        cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
            .current_dir(&directory)
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-pa",
                ".",
                "-kernel",
                "connect_all",
                "false",
                "-eval",
                &probe_eval_src(uname, peer_short, &host, cookie, peer_port),
            ]);
        let out = checked_output(label, &mut cmd, Duration::from_secs(45));
        (er_lines(&out.stdout), out.stderr)
    };

    let (otp, otp_err) = run(
        "OTP resolver probe",
        Command::new(otp_root.join("bin/erl")),
        "resolver_otp",
    );
    assert_eq!(
        otp, expected,
        "OTP sanity: the resolver table moved (or the oracle run was cut short).\n\
         --- OTP ---\n{otp:#?}\nstderr: {otp_err:?}",
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .arg("erl");
    let (dream, dream_err) = run("DREAM resolver probe", dream_cmd, "resolver_drm");
    assert_eq!(
        dream, otp,
        "DREAM's dials diverged from OTP-29 in how they resolve a peer through a \
         custom epmd_module.\n--- DREAM ---\n{dream:#?}\n--- OTP ---\n{otp:#?}\n\
         DREAM stderr: {dream_err:?}",
    );
}

/// `net_kernel` killed in the middle of its start, while the `epmd_module` is
/// registering the node, takes its half-started distribution with it: the start
/// fails, the VM is not alive, and a later `net_kernel:start/1` succeeds.
#[test]
fn net_kernel_killed_mid_start_releases_its_node_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let directory = support::tempdir("epmd-module-killed-start");
    std::fs::write(
        directory.join("address_resolver_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("address_resolver_probe"),
    )
    .expect("write resolver probe");
    let script = "Me=self(), \
         ok=application:set_env(kernel,epmd_module,address_resolver_probe), \
         ok=application:set_env(kernel,resolver_observer,Me), \
         ok=application:set_env(kernel,resolver_register,block), \
         spawn(fun() -> Me ! {first, net_kernel:start([stuck_probe,shortnames])} end), \
         K=receive {register_node,Pid} -> Pid after 10000 -> exit(no_register) end, \
         Registering=(K=:=whereis(net_kernel)), \
         exit(K,kill), \
         First=receive {first,R} -> element(1,R) after 10000 -> first_timeout end, \
         AliveAfterKill=is_alive(), \
         ok=application:unset_env(kernel,resolver_register), \
         Second=element(1,net_kernel:start([stuck_probe,shortnames])), \
         Named=(hd(string:split(atom_to_list(node()),\"@\"))=:=\"stuck_probe\"), \
         ok=net_kernel:stop(), \
         io:format(\"STUCK=~w~n\",[{Registering,First,AliveAfterKill,Second,Named,is_alive()}]), \
         halt().";
    let run = |label: &str, mut cmd: Command| {
        cmd.current_dir(&directory)
            .args(["-noshell", "-pa", ".", "-eval", script]);
        let out = checked_output(label, &mut cmd, Duration::from_secs(45));
        let line = out
            .stdout
            .lines()
            .find_map(|l| l.trim().strip_prefix("STUCK=").map(str::to_owned));
        (line, out.stderr)
    };
    let (otp, otp_err) = run("OTP killed start", Command::new(otp_root.join("bin/erl")));
    assert_eq!(
        otp.as_deref(),
        Some("{true,error,false,ok,true,false}"),
        "OTP sanity: a net_kernel killed mid-start no longer behaves as pinned.\nstderr: {otp_err:?}"
    );
    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .arg("erl");
    let (dream, dream_err) = run("DREAM killed start", dream_cmd);
    assert_eq!(
        dream, otp,
        "DREAM kept a half-started node after its net_kernel was killed mid-start.\n\
         DREAM stderr: {dream_err:?}"
    );
}
