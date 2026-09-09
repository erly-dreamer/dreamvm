//! Differentials on the `?CT_PEER()` peer node, against the pinned OTP 29.0.5:
//! that the child survives its origin, and that it is a real node rather than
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

use dreamvm_test_toolchain::{SpawnedEpmd, free_port};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

/// A `PATH` whose first entry holds the `dreamvm` under test.
///
/// `peer` resolves the child's executable with
/// `os:find_executable(init:get_argument(progname))`
/// (`lib/stdlib/src/peer.erl::exec/1`), and DREAM reports a bare `dreamvm` as
/// its progname -- exactly as OTP reports a bare `erl`. So the peer child is
/// whichever `dreamvm` the ambient `PATH` finds FIRST, which on a developer
/// host is an installed one, not the build under test. Every peer assertion
/// here would then be measuring some other binary, and would keep passing
/// across a regression.
fn dream_path_env() -> std::ffi::OsString {
    let mut path = std::ffi::OsString::from(dream_bin().parent().expect("bin has a parent"));
    if let Some(existing) = std::env::var_os("PATH") {
        path.push(":");
        path.push(existing);
    }
    path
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
fn peer_start_link_child_survives_its_origin_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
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
        "OTP sanity: a `peer:start_link/1` child must stay up and reachable for \
         its origin's lifetime.\n--- OTP ---\n{otp:#?}\n(full: {otp_out:?})"
    );

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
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

/// Names OTP's peer registers that a DREAM peer does not, each because DREAM
/// owns that facility somewhere other than an OTP-registered process.
///
/// This list is the difference the test tolerates; everything else OTP's peer
/// registers, DREAM's peer must register too. Each entry is a boundary DREAM
/// has already decided, not a deferral:
///
/// - `erl_prim_loader`, `erts_code_purger` -- ERTS-preloaded processes. DREAM
///   loads and purges through its own code server and never starts them; the
///   loader config `erl_prim_loader` would own is seeded directly
///   (`dreamvm_sched::ensure_prim_loader_config`).
/// - `net_sup`, `auth`, `erl_epmd` -- `erl_distribution`'s subtree
///   (`lib/kernel/src/kernel.erl::start_distribution/0`). DREAM owns
///   distribution natively and withholds `-name`/`-sname` from OTP, so that
///   subtree starts nothing; `net_kernel` is DREAM's own registration and IS
///   required below.
/// - `inet_gethost_native`, `inet_gethost_native_sup` -- the `inet_gethost`
///   port program's supervision pair. DREAM resolves names natively.
/// - `standard_error_sup`, `standard_error_writer` -- OTP's `standard_error` is
///   a `supervisor_bridge` over a separate writer process. DREAM registers one
///   native `standard_error` io server, which IS required below.
const DREAM_PEER_ABSENT: &[&str] = &[
    "erl_prim_loader",
    "erts_code_purger",
    "net_sup",
    "auth",
    "erl_epmd",
    "inet_gethost_native",
    "inet_gethost_native_sup",
    "standard_error_sup",
    "standard_error_writer",
];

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
/// every name in it, minus the documented [`DREAM_PEER_ABSENT`] boundaries.
/// Nothing here is a frozen DREAM number, so the day DREAM grows `auth` the
/// only edit is deleting a line from that list.
///
/// Both engines start their own peer under a private epmd, because the peer is
/// the subject. Only names reach the output -- the child's node name is random
/// and its control process is a pid.
///
/// Skips (never fails the gate) when the pinned OTP is absent or the private
/// epmd cannot start.
#[test]
fn peer_registers_the_same_kernel_processes_as_otp() {
    let Some(otp_root) = mise_otp_root() else {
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
    // An exclusion for a name OTP no longer registers is dead weight that hides
    // the next regression, so hold the list to OTP's own answer. The
    // `inet_gethost_native` pair is exempt from this check alone: it is started
    // on demand by the first native host lookup rather than by a supervisor, so
    // its absence from a given OTP run is not evidence about the list.
    for name in DREAM_PEER_ABSENT
        .iter()
        .filter(|name| !name.starts_with("inet_gethost_native"))
    {
        assert!(
            otp_names.contains(&(*name).to_owned()),
            "`{name}` is in DREAM_PEER_ABSENT but the pinned OTP's peer does not \
             register it -- the exclusion has gone stale and must be \
             deleted.\n--- OTP ---\n{otp_names:#?}"
        );
    }

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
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
            std::fs::canonicalize(dream_bin()),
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
        .filter(|name| !DREAM_PEER_ABSENT.contains(&name.as_str()))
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
