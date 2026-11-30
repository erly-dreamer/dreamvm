//! Two-node differentials for the sequential-trace token on distribution
//! traffic: what an inbound tokenless send does to the receiver's token, and
//! which token the reverse link-death exit carries to a remote linker.
//!
//! Each test runs the same probe twice, once with pinned OTP `erl` and once
//! with `dreamvm erl` as the node under test. A plain OTP peer on a private
//! epmd is the constant other end in both runs, so the two runs differ only in
//! the node under test. Each run must exit cleanly and print exactly one
//! result row. The OTP row is checked against the expected value before
//! DREAM's row is compared with it, so a probe that stops proving anything
//! fails rather than passing on both engines.
//!
//! Without the pinned OTP the tests report the exclusion and return; once it
//! is found, every setup failure fails the test.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[allow(unused_imports)]
use crate::support;
use support::{TempDir, otp_root, tempdir, tool_bin};

/// The constant OTP peer, killed when the test ends.
struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// One private distribution setup: epmd, the peer running `relay`, and the
/// peer's full node name.
struct Cluster {
    otp: PathBuf,
    epmd_port: u16,
    peer_node: String,
    _peer: Peer,
    _epmd: SpawnedEpmd,
    _dir: TempDir,
}

const COOKIE: &str = "seq_trace_dist_cookie";

impl Cluster {
    /// Starts a private epmd and an OTP peer named `peer_short` that
    /// registers the process running `relay` (an Erlang fun expression of
    /// arity 0) as `relay`, and waits until the peer says it is ready.
    fn start(otp: PathBuf, peer_short: &str, relay: &str) -> Self {
        let dir = tempdir("seq-trace-dist");
        let epmd_port = free_port();
        let epmd = SpawnedEpmd::start(&otp, epmd_port).expect("start a private pinned epmd");
        let hostname = support::output_bounded(
            Command::new(tool_bin(&otp, "erl")).args([
                "-noshell",
                "-eval",
                "{ok,H}=inet:gethostname(),io:format(\"~s\",[H]),halt().",
            ]),
            Duration::from_secs(10),
        );
        assert!(hostname.status.success(), "hostname probe: {hostname:?}");
        let host = String::from_utf8(hostname.stdout).expect("hostname UTF-8");

        let ready = dir.join("peer-ready");
        let peer_errors = dir.join("peer-stderr");
        let mut peer = Peer(
            Command::new(tool_bin(&otp, "erl"))
                .env("ERL_EPMD_PORT", epmd_port.to_string())
                .args(["-noshell", "-sname", peer_short, "-setcookie", COOKIE])
                .arg("-eval")
                .arg(format!(
                    "register(relay, self()), \
                     ok=file:write_file(\"{}\",<<\"ready\">>), \
                     ({relay})().",
                    ready.display(),
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(std::fs::File::create(&peer_errors).expect("peer diagnostic file"))
                .spawn()
                .expect("start the OTP peer"),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while !matches!(std::fs::read(&ready).as_deref(), Ok(b"ready")) {
            assert!(
                peer.0.try_wait().expect("poll the OTP peer").is_none()
                    && Instant::now() < deadline,
                "the OTP peer did not finish startup: {}",
                std::fs::read_to_string(&peer_errors).unwrap_or_default(),
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            otp,
            epmd_port,
            peer_node: format!("{peer_short}@{host}"),
            _peer: peer,
            _epmd: epmd,
            _dir: dir,
        }
    }

    /// Runs `eval` on the node under test and returns its one `tag` row.
    fn run(&self, dream: bool, eval: &str, tag: &str) -> String {
        let (mut command, who, wall) = if dream {
            let mut command = Command::new(support::dream_bin());
            command
                .arg("erl")
                .env("DREAMVM_OTP_ROOT", &self.otp)
                .env("RUST_LOG", "off");
            (command, "DREAM", Duration::from_secs(60))
        } else {
            let command = Command::new(tool_bin(&self.otp, "erl"));
            (command, "pinned OTP", Duration::from_secs(30))
        };
        command
            .env("ERL_EPMD_PORT", self.epmd_port.to_string())
            .args(["-noshell", "-setcookie", COOKIE, "-eval", eval]);
        let output = support::output_bounded(&mut command, wall);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{who} exited {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status,
        );
        let rows: Vec<&str> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix(tag))
            .collect();
        let [row] = rows[..] else {
            panic!("{who} must print exactly one {tag} row\nstdout:\n{stdout}\nstderr:\n{stderr}");
        };
        row.to_owned()
    }
}

/// OTP queues a plain inbound `DOP_SEND` / `DOP_REG_SEND` with no token
/// (`dist.c`), so a receiver holding a token resets it to `[]` when it takes
/// the message.
///
/// `R` takes `label=55` and reports it; that report gives this process the
/// token, which it clears for itself alone before asking the peer's relay to
/// send `R` a plain message. The row is `{LabelBefore, LabelAfter}`: `55`
/// proves `R` held the token when the inbound send arrived, and `none` that
/// the send reset it.
#[test]
fn tokenless_inbound_dist_send_resets_receiver_matching_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("pinned OTP unavailable; inbound seq_trace reset excluded precisely");
        return;
    };
    let cluster = Cluster::start(
        otp,
        "dsrpeer",
        "fun F() -> receive {send_to, T} -> erlang:send(T, ping), F() end end",
    );
    let eval = |name: &str| {
        format!(
            "Lab=fun({{label,N}})->N;([])->none;(X)->X end, \
             {{ok,_}}=net_kernel:start([{name},shortnames]), \
             pong=net_adm:ping('{peer}'), \
             Self=self(), \
             R=spawn(fun() -> \
                 seq_trace:set_token(label,55), \
                 Self ! {{r_ready, seq_trace:get_token(label)}}, \
                 receive ping -> ok end, \
                 Self ! {{r_after, seq_trace:get_token(label)}} \
             end), \
             register(dist_reset_rcv, R), \
             Before=receive {{r_ready, B}} -> Lab(B) after 10000 -> timeout end, \
             seq_trace:set_token([]), \
             {{relay, '{peer}'}} ! {{send_to, {{dist_reset_rcv, node()}}}}, \
             After=receive {{r_after, A}} -> Lab(A) after 10000 -> timeout end, \
             io:format(\"RESET=~p~n\",[{{Before,After}}]), \
             halt(0).",
            peer = cluster.peer_node,
        )
    };

    let otp = cluster.run(false, &eval("dsrotp"), "RESET=");
    assert_eq!(
        otp, "{55,none}",
        "pinned OTP: the receiver holds label 55, and a tokenless inbound dist \
         send resets it"
    );
    let dream = cluster.run(true, &eval("dsrdrm"), "RESET=");
    assert_eq!(
        dream, otp,
        "a tokenless inbound dist send must reset the receiver's token as in OTP"
    );
}

/// Link death is the one exit family OTP threads a token through:
/// `erts_proc_exit_handle_link` (`erl_process.c`) passes the dying process's
/// token to `erts_dsig_send_exit_tt` (`dist.c`), which bumps its serial with
/// `seq_trace_update_serial` and sends `DOP_EXIT_TT` instead of `DOP_EXIT`.
/// A remote linker that traps exits ends up holding that token.
///
/// The peer's relay links a trap-exit linker `L` to `R` on the node under test.
/// `R` then takes `label=55` and reports back, and this process clears the
/// token that report gave it before killing `R`. The row is `{Label, Bumped,
/// Why}`: `Bumped` says whether the serial `L` received is above the one `R`
/// held just before it died, read through `process_info/2`. Absolute serials
/// are not compared: the observer's own scheduling moves them. A missing token
/// reads `none`, a missing bump `false`.
#[test]
fn reverse_link_exit_carries_the_dying_token_matching_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("pinned OTP unavailable; link-exit seq_trace token excluded precisely");
        return;
    };
    let cluster = Cluster::start(
        otp,
        "dlepeer",
        "fun F() -> receive {link_to, T, Rep} -> \
             spawn(fun() -> \
                 process_flag(trap_exit, true), \
                 link(T), \
                 Rep ! linked, \
                 receive {'EXIT', _, Why} -> \
                     Rep ! {tok, seq_trace:get_token(label), \
                            seq_trace:get_token(serial), Why} \
                 after 10000 -> Rep ! {tok, timeout, timeout, timeout} end \
             end), F() end end",
    );
    let eval = |name: &str| {
        format!(
            "Lab=fun({{label,N}})->N;([])->none;(X)->X end, \
             Cur=fun({{serial,{{_,C}}}})->C;([])->none;(X)->X end, \
             Bump=fun(C,Was) when is_integer(C), is_integer(Was) -> C > Was; \
                     (C,_) -> C end, \
             {{ok,_}}=net_kernel:start([{name},shortnames]), \
             pong=net_adm:ping('{peer}'), \
             Self=self(), \
             R=spawn(fun() -> \
                 receive go -> ok end, \
                 seq_trace:set_token(label,55), \
                 Self ! armed, \
                 receive never -> ok end \
             end), \
             {{relay, '{peer}'}} ! {{link_to, R, Self}}, \
             receive linked -> ok after 10000 -> halt(2) end, \
             R ! go, \
             receive armed -> ok after 10000 -> halt(3) end, \
             seq_trace:set_token([]), \
             Was=case erlang:process_info(R, sequential_trace_token) of \
                     {{_, {{_,_,RS,_,_}}}} -> RS; \
                     Other -> Other end, \
             exit(R, boom), \
             Row=receive {{tok,L,S,W}} -> {{Lab(L),Bump(Cur(S),Was),W}} \
                 after 10000 -> timeout end, \
             io:format(\"LINKEXIT=~p~n\",[Row]), \
             halt(0).",
            peer = cluster.peer_node,
        )
    };

    let otp = cluster.run(false, &eval("dleotp"), "LINKEXIT=");
    assert_eq!(
        otp, "{55,true,boom}",
        "pinned OTP: the remote linker receives the dying process's label, a \
         bumped serial, and the exit reason"
    );
    let dream = cluster.run(true, &eval("dledrm"), "LINKEXIT=");
    assert_eq!(
        dream, otp,
        "the reverse link-death exit must carry the dying process's token with \
         OTP's serial bump; `none` means no token rode, `false` no bump"
    );
}
