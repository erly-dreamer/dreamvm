//! Two-node differential: `DOP_SPAWN_REQUEST` option handling, both
//! directions, against OTP-29.
//!
//! # What it proves
//!
//! OTP's spawn-request sender intercepts exactly `link` / `monitor` and the
//! four `{reply_tag,_}` / `{reply,_}` / `{monitor,_}` / `{link,_}` tuples and
//! forwards everything else to the target VERBATIM
//! (`erts_internal_dist_spawn_request_4`, `dist.c:5874-6062`). Its receiver
//! then validates the list against a CLOSED accepted set and answers `badopt`
//! for anything outside it, WITHOUT tearing the connection down
//! (`erts_parse_spawn_opts` at `erl_process.c:12222`, called from
//! `dist.c:2930`; the `if (opts_error > 1) goto invalid_message` guard beside
//! that call is dead code, because the parser never returns more than 1).
//!
//! Both halves are observable across the wire, and each is checked against a
//! live OTP node rather than against our own model:
//!
//! - SENDER. The node under test issues `spawn_request(Peer, ...)` with an
//!   option the peer does not accept. A real OTP receiver answers `badopt`, so
//!   `error/badopt` is proof the sender FORWARDED the option. DREAM used to
//!   rebuild the wire list from two booleans, which dropped the option and got
//!   a happily-spawned child instead.
//! - RECEIVER. The peer issues the mirror-image request AT the node under test.
//!   The reply is asserted, and then -- the field that actually matters -- the
//!   connection is checked to be still up WITHOUT sending anything that could
//!   re-establish it. `badopt` is a reply, not a framing fault.
//!
//! A valid-but-unmodelled option (`{priority, high}`) rides alongside in both
//! directions so the change cannot pass by rejecting everything.
//!
//! # Malformed option lists stop at the sender
//!
//! An improper-tail or non-list `Opts` never reaches the wire from a
//! conforming node. OTP's sender walks the list itself and ends with
//! `if (!is_nil(list)) goto badarg;` (`erts_internal_dist_spawn_request_4`,
//! `dist.c:5970`), so `spawn_request/5` raises `badarg` in the CALLER before a
//! `DOP_SPAWN_REQUEST` is built. The `SEND_IMPROPER` / `SEND_NONLIST` probes
//! pin that, and the liveness check after them pins the part that could
//! plausibly go wrong: a caller-side `badarg` must not disturb the connection.
//!
//! The consequence for the receiver is worth stating, because it bounds what
//! any test can reach: the receiver's improper-`Opts` arm
//! (`erts_parse_spawn_opts` returning `badopt`, mirrored by DREAM's
//! `parse_dist_spawn_opts`) is defence against a NON-conforming sender and
//! cannot be provoked by driving OTP or DREAM. Exercising it end-to-end would
//! need a hand-built distribution controller (`erlang:setnode/2` plus
//! `dist_ctrl_put_data`) emitting a frame no released VM produces; until then
//! it stays covered by the router's unit test.
//!
//! # Topology
//!
//! A single OTP peer node `P` (an `erl` relay loop on a private epmd) is the
//! constant peer in both runs. The node UNDER TEST -- OTP `erl` for the
//! reference, `dreamvm erl` for DREAM -- brings up distribution, connects to
//! `P`, and runs the four probes plus the liveness check. Keeping `P` constant
//! keeps the two runs apples-to-apples on the node under test.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// A plain OTP peer node (`erl -sname <node>`) on the private epmd.
///
/// It is the spawn TARGET for the sender-direction probes and the spawn
/// REQUESTER for the receiver-direction ones, driven by a registered `relay`
/// loop so the node under test can ask for a request to be aimed back at
/// itself.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-eval",
                "register(relay, self()), \
                 F = fun F() -> receive {spawn_req, From, Node, Opts} -> \
                     R = spawn_request(Node, erlang, node, [], Opts), \
                     Res = receive \
                             {spawn_reply, R, ok, _} -> ok; \
                             {spawn_reply, R, error, Rsn} -> Rsn \
                           after 5000 -> timeout end, \
                     From ! {spawn_res, Res}, F() end end, \
                 F().",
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

fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn tagged_line<'a>(out: &'a str, tag: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(tag))
}

/// Every probe line the node-under-test eval prints, in the order it prints
/// them. The receiver-direction liveness check sits between the two RECV
/// probes on purpose: it has to run BEFORE anything that could re-establish a
/// connection the `badopt` might have killed.
const PROBES: &[&str] = &[
    "SEND_UNKNOWN=",
    "SEND_PRIO=",
    "RECV_UNKNOWN=",
    "PEER_STILL_CONNECTED=",
    "RECV_PRIO=",
    "RECV_MAX_LT_MIN=",
    "RECV_VALID_HEAP=",
    "SEND_IMPROPER=",
    "SEND_NONLIST=",
    "PEER_STILL_CONNECTED_AFTER_MALFORMED=",
];

/// The node-under-test eval, parameterised by this node's short name and the
/// peer's full node name.
///
/// `erlang:node/0` is the spawned MFA in both directions: arity 0, present on
/// every node, and irrelevant to what is being measured -- the reply, not the
/// child, is the observable.
fn eval_src(uname: &str, peer_node: &str) -> String {
    format!(
        "{{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{peer_node}'), \
         Self=self(), \
         Ask=fun(Opts) -> \
             R=spawn_request('{peer_node}', erlang, node, [], Opts), \
             receive {{spawn_reply, R, ok, _}} -> ok; \
                     {{spawn_reply, R, error, Rsn}} -> Rsn \
             after 5000 -> timeout end \
         end, \
         Back=fun(Opts) -> \
             {{relay, '{peer_node}'}} ! {{spawn_req, Self, node(), Opts}}, \
             receive {{spawn_res, X}} -> X after 5000 -> timeout end \
         end, \
         io:format(\"SEND_UNKNOWN=~p~n\",[Ask([{{sideways,1}}])]), \
         io:format(\"SEND_PRIO=~p~n\",[Ask([{{priority,high}}])]), \
         io:format(\"RECV_UNKNOWN=~p~n\",[Back([{{sideways,1}}])]), \
         io:format(\"PEER_STILL_CONNECTED=~p~n\",[lists:member('{peer_node}', nodes())]), \
         io:format(\"RECV_PRIO=~p~n\",[Back([{{priority,high}}])]), \
         io:format(\"RECV_MAX_LT_MIN=~p~n\",[Back([{{min_heap_size,10000}},{{max_heap_size,1000}}])]), \
         io:format(\"RECV_VALID_HEAP=~p~n\",[Back([{{min_heap_size,1000}},{{max_heap_size,50000}}])]), \
         Try=fun(Opts) -> try Ask(Opts) catch C:E -> {{C,E}} end end, \
         io:format(\"SEND_IMPROPER=~p~n\",[Try([{{sideways,1}}|bad])]), \
         io:format(\"SEND_NONLIST=~p~n\",[Try(notalist)]), \
         io:format(\"PEER_STILL_CONNECTED_AFTER_MALFORMED=~p~n\",\
                   [lists:member('{peer_node}', nodes())]), \
         halt(0)."
    )
}

/// Read every probe line out of one run, failing loudly if any is missing.
fn probes_of(out: &str, who: &str) -> Vec<(String, String)> {
    PROBES
        .iter()
        .map(|tag| {
            let val = tagged_line(out, tag).unwrap_or_else(|| {
                panic!("{who} produced no {tag} line (dist bring-up failed?); got {out:?}")
            });
            ((*tag).to_owned(), val.trim().to_owned())
        })
        .collect()
}

/// A private epmd, the constant OTP peer, and the peer's full node name.
struct Topology {
    _epmd: SpawnedEpmd,
    _peer: PeerGuard,
    epmd_port: u16,
    peer_node: String,
}

/// Starts the two-node topology, or explains on stderr why the test skips.
fn topology(otp_root: &Path, cookie: &str, peer_short: &str) -> Option<Topology> {
    let epmd_port = free_port();
    let epmd = match SpawnedEpmd::start(otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return None;
        }
    };
    let peer = match PeerGuard::start(otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start the OTP peer node ({e})");
            return None;
        }
    };

    // Resolve the peer's full node name from an OTP probe, so both runs dial
    // the identical peer sysname.
    let host_probe = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let Some(host) = tagged_line(&host_probe, "HOST=").map(|s| s.trim().to_string()) else {
        eprintln!("skip: could not resolve the short hostname; got {host_probe:?}");
        return None;
    };
    Some(Topology {
        _epmd: epmd,
        _peer: peer,
        epmd_port,
        peer_node: format!("{peer_short}@{host}"),
    })
}

#[test]
fn dist_spawn_request_option_handling_matches_otp_in_both_directions() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let cookie = "spawn_opts_dist_cookie";
    let Some(topology) = topology(&otp_root, cookie, "sopeer") else {
        return;
    };
    let (epmd_port, peer_node) = (topology.epmd_port, topology.peer_node.clone());

    // --- OTP reference. ---
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &eval_src("sootp", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let otp = probes_of(&otp_out, "OTP reference");

    // Sanity on the reference itself: if these do not hold, the probe is not
    // measuring what the comment claims and DREAM matching it means nothing.
    let otp_map: std::collections::HashMap<&str, &str> =
        otp.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(
        otp_map["SEND_UNKNOWN="], "badopt",
        "OTP sanity: an unintercepted option is forwarded and the receiver \
         refuses it\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["RECV_UNKNOWN="], "badopt",
        "OTP sanity: the receiver refuses an option outside its accepted set\
         \n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["PEER_STILL_CONNECTED="], "true",
        "OTP sanity: badopt is a reply, not a framing fault -- the connection \
         survives it\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["SEND_PRIO="], "ok",
        "OTP sanity: {{priority, high}} is inside the accepted set\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["RECV_PRIO="], "ok",
        "OTP sanity: {{priority, high}} is inside the accepted set\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["RECV_MAX_LT_MIN="], "badopt",
        "OTP sanity: max_heap_size < min_heap_size for distinct sizes is badopt\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["RECV_VALID_HEAP="], "ok",
        "OTP sanity: min_heap_size <= max_heap_size for distinct sizes is ok\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["SEND_IMPROPER="], "{error,badarg}",
        "OTP sanity: the sender walks the option list itself and refuses an \
         improper tail before anything reaches the wire\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["SEND_NONLIST="], "{error,badarg}",
        "OTP sanity: a non-list Opts is refused by the sender\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["PEER_STILL_CONNECTED_AFTER_MALFORMED="], "true",
        "OTP sanity: a locally-refused option list is a caller error, not a \
         connection fault\n(full: {otp_out:?})"
    );

    // --- DREAM under test, same peer. ---
    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &eval_src("sodrm", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let dream = probes_of(&dream_out, "DREAM");

    assert_eq!(
        dream, otp,
        "DREAM's DOP_SPAWN_REQUEST option handling must match OTP on every \
         probe.\n  DREAM: {dream:?}\n  OTP:   {otp:?}\n  (DREAM full: {dream_out:?})"
    );
}

impl PeerGuard {
    fn start_placement(
        otp_root: &Path,
        epmd_port: u16,
        node: &str,
        cookie: &str,
        fixtures: &Path,
    ) -> std::io::Result<Self> {
        let ready = fixtures.join("peer-ready");
        let errors = fixtures.join("peer-stderr");
        let eval = format!(
            "register(relay,self()), ok=file:write_file(\"{}\",<<\"ready\">>), dist_spawn_placement_probe:relay().",
            ready.display(),
        );
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "+S",
                "1:1",
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-pa",
            ])
            .arg(fixtures)
            .args(["-eval", &eval])
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&errors)?)
            .spawn()?;
        let mut guard = Self { peer };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !matches!(std::fs::read(&ready).as_deref(), Ok(b"ready")) {
            if guard.peer.try_wait()?.is_some() || std::time::Instant::now() >= deadline {
                return Err(std::io::Error::other(format!(
                    "placement peer did not become ready: {}",
                    std::fs::read_to_string(&errors).unwrap_or_default(),
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(guard)
    }
}

fn placement_output(mut command: Command, who: &str) -> String {
    let stdout = tempfile::tempfile().expect("placement stdout");
    let stderr = tempfile::tempfile().expect("placement stderr");
    let mut child = command
        .stdout(stdout.try_clone().unwrap())
        .stderr(stderr.try_clone().unwrap())
        .spawn()
        .expect("spawn placement probe");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll placement probe") {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().expect("kill stalled placement probe");
            break child.wait().expect("reap stalled placement probe");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    use std::io::{Read, Seek};
    let read = |mut file: std::fs::File| {
        file.rewind().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        text
    };
    let output = read(stdout);
    let errors = read(stderr);
    assert!(
        status.success(),
        "{who} placement failed: {status}\n{output}\n{errors}"
    );
    assert_eq!(
        tagged_line(&output, "PLACEMENT="),
        Some("true"),
        "{who}: {output}\n{errors}"
    );
    output
}

#[test]
fn inbound_spawn_scheduler_placement_and_offline_reply_match_otp() {
    let otp = support::otp_root().expect("requires pinned OTP 29.0.5");
    let fixtures = tempfile::tempdir().expect("placement fixture directory");
    std::fs::write(
        fixtures.path().join("dist_spawn_placement_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dist_spawn_placement_probe"),
    )
    .unwrap();
    let port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, port).expect("private placement epmd");
    let cookie = "placement_cookie";
    let _peer = PeerGuard::start_placement(&otp, port, "placementpeer", cookie, fixtures.path())
        .expect("start actual one-scheduler requester");
    let host = stdout_of(Command::new(otp.join("bin/erl")).args([
        "+S",
        "1:1",
        "-noshell",
        "-eval",
        "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]),halt().",
    ]));
    let peer = format!(
        "placementpeer@{}",
        tagged_line(&host, "HOST=").expect("host").trim()
    );
    for (who, name, binary) in [
        ("OTP", "placementotp", otp.join("bin/erl")),
        ("DREAM", "placementdream", support::dream_bin()),
    ] {
        let eval = format!(
            "Result=try {{ok,_}}=net_kernel:start([{name},shortnames]), pong=net_adm:ping('{peer}'), dist_spawn_placement_probe:run('{peer}') catch C:R:S -> {{C,R,S}} end, io:format(\"PLACEMENT=~p~n\",[Result]),case Result of true -> halt(0); _ -> halt(1) end."
        );
        let mut command = Command::new(binary);
        if who == "DREAM" {
            command.arg("erl");
        } else {
            command.args(["+S", "2:2"]);
        }
        command
            .env("ERL_EPMD_PORT", port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("DREAMVM_SCHEDULERS", "2")
            .env("RUST_LOG", "off")
            .args(["-noshell", "-setcookie", cookie, "-pa"])
            .arg(fixtures.path())
            .args(["-eval", &eval]);
        placement_output(command, who);
    }
}

/// Probe lines of the process-limit run, in print order.
const LIMIT_PROBES: &[&str] = &[
    "PROCESS_LIMIT=",
    "RECV_AT_LIMIT=",
    "RECV_AT_LIMIT_MONITOR=",
    "PEER_STILL_CONNECTED=",
    "RECV_AFTER_RELEASE=",
];

/// The node under test fills its own process table, then asks the peer to aim a
/// `DOP_SPAWN_REQUEST` back at it. `dist.c` answers a request that
/// `erl_create_process` cannot admit with `{spawn_reply, Ref, error, system_limit}`
/// and keeps the connection.
fn limit_eval_src(uname: &str, peer_node: &str) -> String {
    format!(
        "{{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{peer_node}'), \
         Self=self(), \
         Park=fun() -> receive stop -> ok end end, \
         Fill=fun F(Acc) -> try spawn(Park) of P -> F([P|Acc]) \
                            catch error:system_limit -> Acc end end, \
         Back=fun(Opts) -> \
             {{relay, '{peer_node}'}} ! {{spawn_req, Self, node(), Opts}}, \
             receive {{spawn_res, X}} -> X after 5000 -> timeout end \
         end, \
         Settle=fun G(0) -> stuck; G(N) -> \
             case erlang:system_info(process_count) < erlang:system_info(process_limit) of \
                 true -> ok; false -> timer:sleep(10), G(N-1) end end, \
         io:format(\"PROCESS_LIMIT=~p~n\",[erlang:system_info(process_limit)]), \
         Parked=Fill([]), \
         io:format(\"RECV_AT_LIMIT=~p~n\",[Back([])]), \
         io:format(\"RECV_AT_LIMIT_MONITOR=~p~n\",[Back([monitor, link])]), \
         io:format(\"PEER_STILL_CONNECTED=~p~n\",[lists:member('{peer_node}', nodes())]), \
         [P ! stop || P <- Parked], \
         ok=Settle(500), \
         io:format(\"RECV_AFTER_RELEASE=~p~n\",[Back([])]), \
         halt(0)."
    )
}

#[test]
fn dist_spawn_request_at_the_process_limit_replies_system_limit_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let cookie = "spawn_limit_dist_cookie";
    let Some(topology) = topology(&otp_root, cookie, "slpeer") else {
        return;
    };
    let run = |mut command: Command, who: &str, uname: &str| {
        let out = stdout_of(
            command
                .env("ERL_EPMD_PORT", topology.epmd_port.to_string())
                .args([
                    "+P",
                    "1024",
                    "-noshell",
                    "-setcookie",
                    cookie,
                    "-eval",
                    &limit_eval_src(uname, &topology.peer_node),
                ])
                .stderr(Stdio::null()),
        );
        LIMIT_PROBES
            .iter()
            .map(|tag| {
                let val = tagged_line(&out, tag)
                    .unwrap_or_else(|| panic!("{who} produced no {tag} line; got {out:?}"));
                ((*tag).to_owned(), val.trim().to_owned())
            })
            .collect::<Vec<_>>()
    };

    let otp = run(
        Command::new(otp_root.join("bin/erl")),
        "OTP reference",
        "slotp",
    );
    let expected = [
        ("PROCESS_LIMIT=", "1024"),
        ("RECV_AT_LIMIT=", "system_limit"),
        ("RECV_AT_LIMIT_MONITOR=", "system_limit"),
        ("PEER_STILL_CONNECTED=", "true"),
        ("RECV_AFTER_RELEASE=", "ok"),
    ]
    .map(|(tag, val)| (tag.to_owned(), val.to_owned()));
    assert_eq!(otp, expected, "OTP reference drifted");

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("erl")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run(dream, "DREAM", "sldrm");
    assert_eq!(
        dream, otp,
        "a DOP_SPAWN_REQUEST past the process limit must get OTP's system_limit reply"
    );
}
