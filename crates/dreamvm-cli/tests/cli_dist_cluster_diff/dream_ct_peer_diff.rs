//! Differentials on the `?CT_PEER()` peer node, against the pinned OTP:
//! that the child stays up and answering while its origin runs (eight
//! samples over two seconds), and that it is a real node rather than
//! an empty VM.
//!
//! Both tests start their peer through the engine under test and read it back
//! over `erpc`. Both control `PATH`, because `peer` finds the child's
//! executable there (see [`dream_path_env`]).
//!
//! # What the survival test proves
//!
//! `?CT_PEER()` is Common Test's documented way to get a second node
//! (`test_server:start_peer/3` -> `peer:start_link/1`), so it is the convention
//! every distributed suite reaches for. On a DREAM origin the child booted,
//! connected back, returned `{ok, Peer, Node}`, and then vanished from `nodes()`
//! and from EPMD roughly 100 ms later, which made the whole convention
//! unusable.
//!
//! The child was never at fault: the origin's `peer` gen_server calls
//! `erlang:monitor_node(Node, true)` when the child reports `{started, Node}`
//! (`peer.erl`'s `handle_info({started, Node}, _)`), and DREAM answered that
//! call with an immediate, fabricated `{nodedown, Node}`. `peer.erl`'s
//! `handle_info({nodedown, Node}, #peer_state{connection = undefined})` clause
//! then stopped the server, and `terminate/2` halted the child over `erpc`.
//! That is why instrumenting `peer.erl` on the *child* found no halt of its
//! own: the halt request came from the origin.
//!
//! # What this test observes
//!
//! The reproducer, not the mechanism: whether the child is still in `nodes()`
//! over a window that comfortably exceeds the ~100 ms failure, whether the
//! origin-side control process that used to stop is still running, and whether
//! the child can still answer work. Mechanism-level
//! coverage of the underlying `monitor_node` contract lives in
//! `dream_monitor_node_dist_diff`.
//!
//! `erpc` is the round trip, deliberately: `peer:call/4` needs an alternative
//! connection and raises `noconnection` on a default-distribution peer in
//! *both* engines, as `peer.erl`'s own documentation says.
//!
//! Both engines run the identical probe under a private epmd, and the child is
//! always started by the engine under test (that is the whole point -- the
//! origin is what differs). Only booleans and a count reach the output -- the
//! child's node name is randomly generated and its control process is a pid, so
//! neither is ever printed.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::process::{Command, Stdio};

#[allow(unused_imports)]
use crate::support;

/// A `PATH` whose first entry holds the `dreamvm` under test.
///
/// `peer` resolves the child's executable with
/// `os:find_executable(init:get_argument(progname))`
/// (`lib/stdlib/src/peer.erl::exec/1`). DREAM reports `erl` as its progname,
/// exactly as OTP does, and maps `erl` to itself on the VM's child `PATH`.
/// Keeping the build under test first on the ambient `PATH` as well means a
/// regression in that mapping cannot pass by finding some other installed
/// `dreamvm`.
fn dream_path_env() -> std::ffi::OsString {
    let mut parts = vec![
        support::dream_bin()
            .parent()
            .expect("bin has a parent")
            .to_path_buf(),
    ];
    parts.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(&parts).expect("join peer PATH")
}

fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn peer_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("PEER="))
        .map(str::to_owned)
        .collect()
}

/// Start a default-distribution peer the way `?CT_PEER()` does, then watch it
/// for two seconds.
///
/// The child is launched with the origin's own `-setcookie`: `peer` inherits
/// nothing but the `args` it is given, and this test's private cookie is not
/// the one in `~/.erlang.cookie`.
///
/// `alive_samples` counts how many of eight 250 ms samples still saw the child
/// in `nodes()`. The original defect lost the child within about 100 ms, so a
/// full eight is a real survival claim rather than a lucky first read.
/// `control_alive` reads the origin-side `peer` gen_server, which is what
/// actually stopped first and then halted the child, and `erpc_ok` proves the
/// surviving node can still do work rather than just appearing in a list.
fn probe_eval_src(uname: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"PEER=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         {{ok,Peer,Node}}=peer:start_link(#{{name => peer:random_name(\"ctp\"), \
                                             args => [\"-setcookie\",\"{cookie}\"]}}), \
         Pr(\"started_connected\", lists:member(Node,nodes())), \
         Alive=length([1 || _ <- lists:seq(1,8), \
                            begin timer:sleep(250), lists:member(Node,nodes()) end]), \
         Pr(\"alive_samples\", Alive), \
         Pr(\"control_alive\", is_process_alive(Peer)), \
         Pr(\"erpc_ok\", erpc:call(Node, erlang, node, [], 5000) =:= Node), \
         halt(0)."
    )
}

/// The shape both engines must produce.
const EXPECTED: &[&str] = &[
    "started_connected|true",
    "alive_samples|8",
    "control_alive|true",
    "erpc_ok|true",
];

#[test]
fn peer_start_link_child_stays_up_while_its_origin_runs_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP (run `mise install`)");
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

    let cookie = "ctpeer_diff_cookie";

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &probe_eval_src("ctpeer_otp", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let otp = peer_lines(&otp_out);
    assert_eq!(
        otp, EXPECTED,
        "OTP sanity: a `peer:start_link/1` child must stay up and reachable \
         while its origin runs.\n--- OTP ---\n{otp:#?}\n(full: {otp_out:?})"
    );

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .env("PATH", dream_path_env())
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &probe_eval_src("ctpeer_drm", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let dream = peer_lines(&dream_out);
    assert_eq!(
        dream, otp,
        "A `peer:start_link/1` child under a DREAM origin diverged from OTP-29 \
         (`?CT_PEER()` is unusable when this fails).\n--- DREAM ---\n{dream:#?}\n\
         --- OTP ---\n{otp:#?}\n(full DREAM output: {dream_out:?})"
    );
}

/// Read the peer's own registered names, and the executable it actually runs.
///
/// The wait loop is on `user`, which is the LAST name to appear on a DREAM
/// peer: DREAM applies `peer:start/0` itself, deferred until the dist serve
/// loop is live, so `user` lands a beat after the node answers `erpc`. Every
/// other name is registered during boot. On OTP the loop returns on its first
/// read.
fn registered_probe_src(uname: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"PEERREG=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         {{ok,_Peer,Node}}=peer:start_link(#{{name => peer:random_name(\"ctr\"), \
                                              args => [\"-setcookie\",\"{cookie}\"]}}), \
         W=fun Wait(0) -> undefined; \
               Wait(N) -> case erpc:call(Node, erlang, whereis, [user], 5000) of \
                              P when is_pid(P) -> P; \
                              _ -> timer:sleep(200), Wait(N-1) \
                          end end, \
         _=W(50), \
         [Pr(\"name\", Nm) || Nm <- lists:sort(erpc:call(Node, erlang, registered, [], 5000))], \
         Pr(\"exe\", erpc:call(Node, file, read_link, [\"/proc/self/exe\"], 5000)), \
         halt(0)."
    )
}

fn probe_field(out: &str, key: &str) -> Vec<String> {
    out.lines()
        .filter_map(|line| line.trim().strip_prefix("PEERREG="))
        .filter_map(|line| line.split_once('|'))
        .filter(|(k, _)| *k == key)
        .map(|(_, v)| v.to_owned())
        .collect()
}

/// Differential: a `?CT_PEER()` child must be a real node, not an empty VM.
///
/// # What it proves
///
/// `peer:command_line/2` emits `NameArg ++ CmdOpts ++ ["-detached",
/// "-peer_detached", "-user", "peer", "-origin", Base64]` and never a scripting
/// flag, so nothing in a peer child's argv used to ask DREAM for a boot script.
/// The child came up with no `application_controller` and no `kernel_sup`, so
/// none of `kernel`'s workers existed: no `rex`, no `inet_db`, no `logger`, no
/// `global_group`. Every corpus suite that asks a peer for anything those own
/// was measuring the peer's boot rather than its own subject -- an `rpc`
/// `noproc` that was perfectly correct and told you nothing.
///
/// The assertion is derived from the pinned OTP at run time (ADR 0008): it
/// takes OTP's own answer for the same peer and requires DREAM's peer to carry
/// every name in it, with zero exclusions.
/// The original distribution subtree, including `net_sup`, `auth` and
/// `erl_epmd`, is required alongside the native `net_kernel` child.
///
/// Both engines start their own peer under a private epmd, because the peer is
/// the subject. Only names reach the output -- the child's node name is random
/// and its control process is a pid.
///
/// Skips (never fails the gate) when the pinned OTP is absent or the private
/// epmd cannot start.
#[test]
fn peer_registers_the_same_kernel_processes_as_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP (run `mise install`)");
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

    let cookie = "ctpeer_reg_cookie";

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &registered_probe_src("ctreg_otp", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let otp_names = probe_field(&otp_out, "name");
    assert!(
        otp_names.contains(&"kernel_sup".to_owned())
            && otp_names.contains(&"application_controller".to_owned())
            && otp_names.contains(&"rex".to_owned()),
        "OTP sanity: a `peer:start_link/1` child runs the whole kernel \
         application.\n--- OTP ---\n{otp_names:#?}\n(full: {otp_out:?})"
    );

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .env("PATH", dream_path_env())
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &registered_probe_src("ctreg_drm", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let dream_names = probe_field(&dream_out, "name");

    // The peer must be THIS build. `peer` finds its executable on PATH, so a
    // developer host with an installed `dreamvm` would otherwise hand every
    // assertion below to a different binary. Best-effort: the probe reads
    // `/proc/self/exe` on the peer itself, which only answers on Linux.
    // `file:read_link/1` renders as `{ok,"<path>"}` under `~p`, so the path is
    // whatever sits between the first and last double quote.
    if let Some(exe) = probe_field(&dream_out, "exe").first()
        && let (Some(start), Some(end)) = (exe.find('"'), exe.rfind('"'))
        && start < end
        && let (Ok(reported), Ok(expected)) = (
            std::fs::canonicalize(&exe[start + 1..end]),
            std::fs::canonicalize(support::dream_bin()),
        )
    {
        assert_eq!(
            reported, expected,
            "the peer child ran a different `dreamvm` than the one under test \
             (PATH resolution); every assertion in this test would be measuring \
             that other binary"
        );
    }

    let missing: Vec<&String> = otp_names
        .iter()
        .filter(|name| !dream_names.contains(name))
        .collect();
    assert!(
        missing.is_empty(),
        "A `peer:start_link/1` child under DREAM is missing registered names \
         that the pinned OTP-29 peer has: {missing:#?}\nA `?CT_PEER()` peer that \
         lacks these is not a node -- every distributed suite asking it for one \
         of them measures the peer's boot, not its own subject.\n--- DREAM \
         ---\n{dream_names:#?}\n--- OTP ---\n{otp_names:#?}\n(full DREAM output: \
         {dream_out:?})"
    );
}
