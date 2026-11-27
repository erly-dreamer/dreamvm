//! Two-node differential: `net_kernel:monitor_nodes/2` messages across a
//! dynamic distribution lifetime, against pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! - The `Info` element is a map when the options were a map and a list when
//!   they were a list (`dist.c:6740-6800`), including the empty map, and the
//!   list keeps OTP's `[connection_id, nodedown_reason, node_type]` order.
//! - A subscription made before `net_kernel:start/1` survives it, as OTP keeps
//!   subscriptions per process rather than per distribution.
//! - Starting distribution announces the node itself as `nodeup` with an
//!   undefined connection id (`dist.c:5039`), and `net_kernel:stop/0` reports
//!   the peer and then the node itself as `nodedown`, the latter with reason
//!   `net_kernel_terminated` (`set_node_not_alive`, `dist.c:864`).
//!
//! Connection ids and node names are VM-specific, so they are reduced to
//! `cid`, `undefined`, `self` and `peer`; maps are compared as sorted lists.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

struct PeerGuard(Child);

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The node-under-test program. `Pre` subscribes before distribution exists and
/// records four messages: its own node up, the peer up, the peer down and its own
/// node down. Each later subscriber records its first message.
fn program(name: &str, peer: &str) -> String {
    format!(
        "Me = list_to_atom(\"{name}@\" ++ element(2, inet:gethostname())), \
         Norm = fun Norm(X) when is_map(X) -> {{map, lists:sort([{{K, Norm(V)}} || {{K, V}} <- maps:to_list(X)])}}; \
                    Norm(X) when is_list(X) -> {{list, [Norm(E) || E <- X]}}; \
                    Norm(X) when is_tuple(X) -> list_to_tuple([Norm(E) || E <- tuple_to_list(X)]); \
                    Norm(X) when is_integer(X) -> cid; \
                    Norm(X) when X =:= Me -> self; \
                    Norm('{peer}') -> peer; \
                    Norm(X) -> X end, \
         Watch = fun(Opts, Count) -> \
             Parent = self(), \
             spawn(fun() -> \
                 ok = net_kernel:monitor_nodes(true, Opts), \
                 Parent ! subscribed, \
                 Got = [receive M -> M after 5000 -> none end || _ <- lists:seq(1, Count)], \
                 Parent ! {{watched, Opts, Got}} \
             end), \
             receive subscribed -> ok end \
         end, \
         Watch(#{{connection_id => true, node_type => all, nodedown_reason => true}}, 4), \
         {{ok, _}} = net_kernel:start([{name}, shortnames]), \
         Me = node(), \
         Later = [#{{}}, #{{node_type => all}}, #{{connection_id => true, node_type => all}}, \
                  [connection_id, {{node_type, all}}, nodedown_reason], [nodedown_reason]], \
         [Watch(O, 1) || O <- Later], \
         pong = net_adm:ping('{peer}'), \
         Firsts = [receive {{watched, O, G}} -> {{O, G}} after 8000 -> missing end || O <- Later], \
         ok = net_kernel:stop(), \
         Pre = receive {{watched, _, G}} -> G after 8000 -> missing end, \
         io:format(\"INFO=~w~n\", [Norm({{lists:sort(Firsts), Pre, node()}})]), \
         halt()."
    )
}

fn info_line(mut command: Command, who: &str) -> String {
    let output = command
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("run the {who} node: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("INFO="))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            panic!(
                "{who} produced no INFO= line ({}):\nstdout: {stdout}\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

#[test]
fn monitor_nodes_info_and_local_lifecycle_match_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
    let cookie = "monitor_nodes_info_cookie";
    let _peer = PeerGuard(
        Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-sname", "info_peer", "-setcookie", cookie])
            .args(["-eval", "receive stop -> halt() end."])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the OTP peer"),
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    let peer = loop {
        let probe = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,H}=inet:gethostname(), {ok,Ns}=net_adm:names(), \
                 [io:format(\"PEER=info_peer@~s~n\",[H]) || {\"info_peer\",_} <- Ns], halt().",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("query EPMD");
        let text = String::from_utf8_lossy(&probe.stdout).into_owned();
        if let Some(node) = text.lines().find_map(|l| l.strip_prefix("PEER=")) {
            break node.to_owned();
        }
        assert!(Instant::now() < deadline, "the OTP peer never registered");
        std::thread::sleep(Duration::from_millis(100));
    };

    let mut lines = Vec::new();
    for (who, name, binary, prefix) in [
        ("OTP", "info_otp", otp.join("bin/erl"), None),
        ("DREAM", "info_dream", support::dream_bin(), Some("erl")),
    ] {
        let mut command = Command::new(binary);
        command.args(prefix);
        command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .args(["-noshell", "-setcookie", cookie])
            .args(["-eval", &program(name, &peer)]);
        lines.push(info_line(command, who));
    }

    assert!(
        lines[0].contains("net_kernel_terminated"),
        "OTP sanity: the stop reports the node itself down: {}",
        lines[0]
    );
    assert_eq!(
        lines[1], lines[0],
        "DREAM's monitor_nodes messages must match OTP's"
    );
}
