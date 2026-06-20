//! The `peer` module (OTP 25+, the modern `slave` / `ct_slave` replacement)
//! `standard_io` connection path, end-to-end through the `dream` binary.
//!
//! `peer:start(#{connection => standard_io})` spawns a CHILD Erlang node as a
//! separate OS process and talks to it over the child's stdin/stdout -- no
//! epmd, no distribution, no net_kernel. It is the simplest peer connection and
//! the one most likely to work on a non-distributed VM. The child is the same
//! emulator binary the parent resolves from `init:get_argument(progname)`; for
//! DREAM that is the DREAM binary itself (DREAM injects `-progname
//! <own-path>` at boot), so `peer:start` execs DREAM-spawns-DREAM via
//! `open_port({spawn_executable, <dream>}, {args, ["-sname", N, "-user",
//! "peer"]})`.
//!
//! ## What this pins
//!
//! **Blocker A (fixed): the self-spawn argv[0] routing.** When DREAM is execd
//! as its own progname with bare node flags (`-sname Name -user peer`), the
//! argv[0] basename is the DREAM binary's own name, not one of the `erl` shim
//! symlink names. Before the fix the child fell through to clap subcommand
//! parsing and died immediately with `error: unexpected argument '-s' found`
//! (exit 2); `peer:start` then surfaced `{boot_failed,{exit_status,2}}`. After
//! the fix (`main::is_peer_self_spawn`) the child routes its node flags through
//! the same `run_as_erl` path the `erl` shim uses and boots a node.
//!
//! **Blocker B (open, documented): `open_port({fd, In, Out}, ...)`.** The
//! booted peer child runs `peer:io_server/0`, which sets up its parent control
//! channel with `open_port({fd, 0, 1}, [eof, binary])` -- a port backed by the
//! running VM's *own* inherited stdin (fd 0) / stdout (fd 1), NOT a spawned
//! subprocess. DREAM's port layer only models `{spawn, Cmd}` and
//! `{spawn_executable, Path}`; `{fd, In, Out}` returns `{error, badarg}`
//! (`dreamvm-port/src/ops.rs::parse_port_name`). So the child never writes
//! `{started, node()}` back to the parent and `peer:start` ends in `timeout`
//! instead of `{ok, Pid, Node}`. Closing blocker B (wiring an inherited-fd port
//! into the reader-task / channel machinery) is the remaining work for a fully
//! working `standard_io` peer.
//!
//! These tests are `#[ignore]` because they spawn child OS processes (the peer
//! child node) and run a full DREAM boot per case; run them explicitly with
//! `cargo test -p dreamvm-cli --test dream_peer_standard_io -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// A `standard_io` peer probe: start a child, ask it to run two MFAs, stop it.
/// Prints stable `key=value` lines, or an `err=...` line if `peer:start` does
/// not return `{ok, Pid, Node}`.
const PEER_STDIO_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Name = peer:random_name(),
    case peer:start(#{name => Name, connection => standard_io}) of
        {ok, Pid, Node} ->
            io:format("started=true~n", []),
            io:format("call_node_is_atom=~p~n", [is_atom(peer:call(Pid, erlang, node, []))]),
            io:format("call_seq=~p~n", [peer:call(Pid, lists, seq, [1, 5])]),
            ok = peer:stop(Pid),
            io:format("stopped=true~n", []);
        Other ->
            %% Collapse pid/ref/timing to a stable shape: report only the outer
            %% reason tag so the assertion is on BEHAVIOUR, not a value.
            Tag = case Other of
                      {error, {Class, _}} -> Class;
                      {error, Class} -> Class;
                      _ -> other
                  end,
            io:format("start_failed=~p~n", [Tag])
    end.
"#;

/// `open_port({fd, 0, 1}, [eof, binary])` -- the child-side peer control
/// channel. Prints `fd_port=ok` on success, `fd_port={Class,Reason}` otherwise.
const FD_PORT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try erlang:open_port({fd, 0, 1}, [eof, binary]) of
            P when is_port(P) -> ok
        catch C:E -> {C, E}
        end,
    io:format("fd_port=~p~n", [R]).
"#;

/// Write `body` to a temp `.escript` and `chmod +x` it.
fn write_escript(name: &str, body: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("dream-peer-{name}-{nanos}.escript"));
    std::fs::write(&p, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Keep only the deterministic `key=value` probe lines, in order.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        if let Some((key, _)) = line.split_once('=')
            && !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Stdout of `dream escript <script>`, filtered to the probe lines.
fn run_dream(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    let mut all = String::from_utf8_lossy(&out.stdout).into_owned();
    all.push_str(&String::from_utf8_lossy(&out.stderr));
    all
}

/// Stdout of `OTP escript <script>`, filtered to the probe lines.
fn run_otp(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// On OTP 29 the full `standard_io` flow works: child boots, runs the MFAs,
/// stops cleanly. This pins the reference behaviour DREAM is measured against.
#[test]
#[ignore = "spawns a child Erlang node; run with --ignored"]
fn otp_peer_standard_io_full_roundtrip() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: mise OTP 29.0.1 not installed");
        return;
    };
    let script = write_escript("otp-roundtrip", PEER_STDIO_PROBE);
    let out = probe_lines(&run_otp(&otp_root, &script));
    let _ = std::fs::remove_file(&script);

    assert!(
        out.contains("started=true\n"),
        "OTP peer did not start: {out}"
    );
    assert!(
        out.contains("call_node_is_atom=true\n"),
        "OTP peer:call(erlang,node,[]) not an atom: {out}"
    );
    assert!(
        out.contains("call_seq=[1,2,3,4,5]\n"),
        "OTP peer:call(lists,seq,[1,5]) wrong: {out}"
    );
    assert!(
        out.contains("stopped=true\n"),
        "OTP peer did not stop: {out}"
    );
}

/// Blocker A is fixed: a DREAM `peer:start(standard_io)` child no longer dies in
/// clap on its `-sname` node flag. Before the fix the run surfaced
/// `{boot_failed,{exit_status,2}}` (the child's clap usage error); after it the
/// child boots and `peer:start` reaches its io_server stage. We assert the clap
/// usage error is GONE -- the precise regression the self-spawn routing closes.
///
/// We deliberately do NOT assert a full `{ok, Pid, Node}` here: blocker B
/// (`open_port({fd, In, Out}, ...)`) is still open, so the child cannot write
/// `{started, node()}` back over stdio and `peer:start` ends in `timeout`. That
/// gap is pinned by `dream_fd_port_unsupported_is_the_open_blocker` below.
#[test]
#[ignore = "spawns a child DREAM node; run with --ignored"]
fn dream_peer_self_spawn_clears_clap_usage_death() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: mise OTP 29.0.1 not installed");
        return;
    };
    let script = write_escript("dream-selfspawn", PEER_STDIO_PROBE);
    let out = run_dream(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    // The pre-fix failure: the spawned child argv[0] was not an `erl` shim name,
    // so it hit clap and died with this exact usage error, which `peer:start`
    // reported as `{exit_status,2}`.
    assert!(
        !out.contains("unexpected argument '-s' found"),
        "regression: peer child still dies in clap on -sname:\n{out}"
    );
    assert!(
        !out.contains("{exit_status,2}"),
        "regression: peer child still exits 2 (clap usage error):\n{out}"
    );
    // peer:random_name() runs before the child is spawned, so a healthy run
    // always gets at least this far.
    assert!(
        !out.is_empty(),
        "peer:start produced no output at all (escript itself failed to boot):\n{out}"
    );
}

/// Blocker B, pinned precisely: the peer child's control channel is
/// `open_port({fd, 0, 1}, [eof, binary])`, which DREAM does not support
/// (`{error, badarg}`) while OTP returns a live port. This is THE remaining gap
/// for a working `standard_io` peer; when DREAM grows an inherited-fd port this
/// test flips and the peer round-trip should complete.
#[test]
#[ignore = "boots a full DREAM VM; run with --ignored"]
fn dream_fd_port_unsupported_is_the_open_blocker() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: mise OTP 29.0.1 not installed");
        return;
    };
    let script = write_escript("fd-port", FD_PORT_PROBE);
    let dream_out = probe_lines(&run_dream(&otp_root, &script));
    let otp_out = probe_lines(&run_otp(&otp_root, &script));
    let _ = std::fs::remove_file(&script);

    // OTP: a live port. DREAM: badarg. The divergence is the documented gap.
    assert!(
        otp_out.contains("fd_port=ok\n"),
        "OTP {{fd,0,1}} port should open: {otp_out}"
    );
    assert!(
        dream_out.contains("fd_port={error,badarg}\n"),
        "expected DREAM {{fd,0,1}} to be the open blocker (badarg); got: {dream_out}\n\
         if this now succeeds, blocker B is closed -- update the peer standard_io \
         round-trip test to assert a full {{ok, Pid, Node}}"
    );
}
