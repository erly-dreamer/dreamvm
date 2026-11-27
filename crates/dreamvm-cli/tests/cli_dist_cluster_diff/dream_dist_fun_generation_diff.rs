//! Two-node differential: what a fun means to a VM that did not create it,
//! against OTP-29.
//!
//! This is the distribution control for the process contract
//! in `docs/reference/rust-sdk/process-homes.md` (same-pid Rust/BEAM convergence, ADR 0045). Its in-process sibling,
//! `dream_fun_generation_lifecycle_diff`, pins generation identity, reload and
//! purge on a single node. Three facts are only observable once a fun crosses
//! a wire, and each one is a process-contract requirement:
//!
//! - A received LOCAL fun resolves against the RECEIVER's copy of the
//!   generation that defined it. The wire form carries the defining module's
//!   MD5, so the receiver matches on that rather than on whatever generation
//!   it currently has.
//! - A received local fun whose generation the receiver has NEVER loaded is
//!   REFUSED, not silently re-resolved against the generation the receiver
//!   does hold. That is the cross-VM rejection case.
//! - `erlang:fun_info(Fun, pid)` is answered by the READER. Since OTP 27 a fun
//!   thing carries no creator, and `fun_info_2`'s `am_pid` arm is
//!   `is_local_fun(funp) ? erts_init_process_id : am_undefined`
//!   (`erts/emulator/beam/erl_bif_info.c:3944`), so the same fun names a
//!   different live init process on each node that reads it.
//!
//! An external `fun M:F/A` rides alongside as the control that the fun really
//! ran on the peer: it is invoked at the point where the two nodes' current
//! generations DISAGREE, so its result names the node that executed it.
//!
//! Both engines compare the complete original transcript, including the
//! receiving node's stable init identity. Module generation and callable
//! ownership remain independently qualified by the same wire consumer.
//!
//! # Topology
//!
//! A single OTP peer node `P` (an `erl` relay loop on a private epmd) is the
//! constant peer in both runs, and it loads generation 1 of
//! `convergence_fun_gen` and nothing else for the life of the run. The node
//! UNDER TEST -- OTP `erl` for the reference, `dreamvm erl` for DREAM --
//! connects to `P`, starts on generation 1, and then moves itself to
//! generation 2 so the two nodes disagree. Keeping `P` constant keeps the two
//! runs apples-to-apples on the node under test.
//!
//! Both generations declare `-module(convergence_fun_gen)` but are committed
//! as `convergence_fun_gen_v1.beam` / `convergence_fun_gen_v2.beam`, so there
//! is no `convergence_fun_gen.beam` for either VM to autoload and every
//! generation transition is an explicit `code:load_binary/3`.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures")
}

/// The constant OTP peer: `convergence_fun_dist:relay/1` on generation 1.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let fixtures = fixtures_dir();
        let peer = Command::new(tool_bin(otp_root, "erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(&fixtures)
            .args(["-sname", node, "-setcookie", cookie, "-eval"])
            .arg(format!(
                "convergence_fun_dist:relay(\"{}/convergence_fun_gen_v1.beam\").",
                fixtures.display()
            ))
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

struct Transcript {
    rows: Vec<String>,
    stdout: String,
    stderr: String,
    status: Option<i32>,
}

fn run(cmd: &mut Command) -> Transcript {
    let out = cmd.output().expect("spawn node under test");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    Transcript {
        rows: result_lines(&stdout),
        stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        status: out.status.code(),
    }
}

/// The node-under-test program, parameterised by this node's short name and
/// the peer's full node name.
fn eval_src(uname: &str, peer_node: &str) -> String {
    let fixtures = fixtures_dir();
    format!(
        "{{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{peer_node}'), \
         convergence_fun_dist:print_dist('{peer_node}', \
             \"{dir}/convergence_fun_gen_v1.beam\", \
             \"{dir}/convergence_fun_gen_v2.beam\"), \
         halt(0).",
        dir = fixtures.display()
    )
}

/// Read the short hostname from an OTP probe so both runs dial the identical
/// peer sysname.
fn short_hostname(otp_root: &Path, epmd_port: u16) -> Option<String> {
    let out = run(Command::new(tool_bin(otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"host|~s~n\",[element(2,inet:gethostname())]), halt().",
        ])
        .stderr(Stdio::null()));
    out.rows
        .first()
        .and_then(|l| l.split_once('|'))
        .map(|(_, host)| host.trim().to_string())
}

/// Drop the source-layout whitespace a wrapped string literal carries, so an
/// expectation can be written across lines and still compare against a single
/// transcript row. `~w` output contains no spaces of its own.
fn strip_layout(row: &str) -> String {
    row.split_whitespace().collect()
}

#[test]
fn received_fun_generation_and_creator_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let cookie = "dist_fun_generation_cookie";
    let peer_short = "dfgpeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start the OTP peer node ({e})");
            return;
        }
    };

    let Some(host) = short_hostname(&otp_root, epmd_port) else {
        eprintln!("skip: could not resolve the short hostname");
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    // --- OTP reference. ---
    let otp = run(Command::new(tool_bin(&otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixtures_dir())
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("dfgotp", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP dist-fun probe failed:\nstdout: {}\nstderr: {}",
        otp.stdout,
        otp.stderr
    );

    // Assert the OTP contract directly before comparing implementations, so a
    // silently-changed oracle cannot make this test vacuous.
    let expected: Vec<String> = [
        // The peer really is on generation 1 and stays there.
        "peer_generation|{value,1}",
        // A local fun resolves against the receiver's copy of ITS generation.
        "peer_invokes_same_generation|{value,{local_from_generation,1}}",
        // The control: the node under test is on generation 2 by now, so a `1`
        // is proof the external fun resolved against the PEER's current code.
        "peer_invokes_external|{value,1}",
        // The cross-VM rejection: the peer has never loaded generation 2 and
        // does not substitute the generation 1 it holds.
        "peer_invokes_unknown_generation|{error,{badfun,fun_term}}",
        // `fun_info(F, pid)` names the READING node's init process, alive.
        "creator_read_on_peer|{{is_reading_nodes_init,true},{alive,true}}",
        "creator_read_on_node_under_test|{{is_reading_nodes_init,true},{alive,true}}",
    ]
    .into_iter()
    .map(strip_layout)
    .collect();
    let otp_rows: Vec<String> = otp.rows.iter().map(|r| strip_layout(r)).collect();
    assert_eq!(
        otp_rows, expected,
        "pinned OTP 29.0.5 cross-node fun contract changed. This is the \
         reference ADR 0045's R5 package has to satisfy; re-derive it before \
         editing.\nstdout: {}",
        otp.stdout
    );

    // --- DREAM under test, same peer. ---
    let dream = run(Command::new(dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "-pz"])
        .arg(fixtures_dir())
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("dfgdrm", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM dist-fun probe failed:\nstdout: {}\nstderr: {}",
        dream.stdout,
        dream.stderr
    );

    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "cross-node fun generation and stable init identity",
    );
}
