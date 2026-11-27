//! Differential: when an external fun's export stub exists, against OTP-29.
//!
//! `binary_to_term(Bin, [safe])` decodes `fun M:F/A` only when `M:F/A` has an
//! active export entry (`erts_active_export_entry`). An `M:F/A` nothing
//! exports gets an entry only as a stub (`erts_export_get_or_make_stub` in
//! `export.c`), which OTP places in the staging export table, so it becomes
//! active only when code next changes. Two producers of such stubs are pinned
//! here:
//!
//! - `erlang:make_fun/3` (`make_fun_3` in `bif.c`).
//! - A distribution message carrying the fun: the receiving VM's `dec_term`
//!   makes the stub for the `EXPORT_EXT` it decodes.
//!
//! Each producer gets a fresh `M:F/A`, so the rows read: no entry before, a
//! staged stub that `safe` still rejects, and an active one after a module
//! load. The OTP peer that sends the fun is constant across both runs.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

/// The OTP peer: answers `{From, M, F}` with `{dist_fun, fun M:F/1}`.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let peer = Command::new(tool_bin(otp_root, "erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-boot", "no_dot_erlang"])
            .args(["-sname", node, "-setcookie", cookie, "-eval"])
            .arg(
                "register(stubpeer, self()), \
                 Loop = fun L() -> receive {From, M, F} -> \
                     From ! {dist_fun, erlang:make_fun(M, F, 1)}, L() end end, \
                 Loop().",
            )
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

/// The node-under-test program. Atoms are built at run time so neither fresh
/// `M:F/A` appears in any import table before its row.
fn eval_src(uname: &str, peer_node: &str) -> String {
    format!(
        "{{ok,_}} = net_kernel:start([{uname}, shortnames]), \
         pong = net_adm:ping('{peer_node}'), \
         Bin = fun(M, F) -> <<131,113,119,(byte_size(M)),M/binary,119,(byte_size(F)),F/binary,97,1>> end, \
         Safe = fun(B) -> try is_function(binary_to_term(B, [safe])) catch error:R -> {{error, R}} end end, \
         Load = fun(Name) -> \
             {{ok, Name, Beam}} = compile:forms([{{attribute, 1, module, Name}}], [binary]), \
             {{module, Name}} = code:load_binary(Name, atom_to_list(Name) ++ \".erl\", Beam) end, \
         Row = fun(Tag, V) -> io:format(\"~s|~p~n\", [Tag, V]) end, \
         FF = <<\"f\">>, Fm = binary_to_atom(FF), \
         MF = <<\"dream_stub_make_fun_mod\">>, Mm = binary_to_atom(MF), \
         Row(make_fun_fresh, Safe(Bin(MF, FF))), \
         _ = erlang:make_fun(Mm, Fm, 1), \
         Row(make_fun_staged, Safe(Bin(MF, FF))), \
         Load(dream_stub_load_a), \
         Row(make_fun_active, Safe(Bin(MF, FF))), \
         MD = <<\"dream_stub_dist_mod\">>, Md = binary_to_atom(MD), \
         Row(dist_fresh, Safe(Bin(MD, FF))), \
         {{stubpeer, '{peer_node}'}} ! {{self(), Md, Fm}}, \
         Received = receive {{dist_fun, DF}} -> is_function(DF, 1) after 10000 -> timeout end, \
         Row(dist_received, Received), \
         Row(dist_staged, Safe(Bin(MD, FF))), \
         Load(dream_stub_load_b), \
         Row(dist_active, Safe(Bin(MD, FF))), \
         halt(0)."
    )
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

#[test]
fn make_fun_and_distribution_stage_export_stubs_like_pinned_otp() {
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
    let cookie = "export_stub_lifecycle_cookie";
    let peer_short = "esipeer";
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

    let otp = run(Command::new(tool_bin(&otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-boot", "no_dot_erlang"])
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("esiotp", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP export-stub probe failed:\nstdout: {}\nstderr: {}",
        otp.stdout,
        otp.stderr
    );
    let expected = [
        "make_fun_fresh|{error,badarg}",
        "make_fun_staged|{error,badarg}",
        "make_fun_active|true",
        "dist_fresh|{error,badarg}",
        "dist_received|true",
        "dist_staged|{error,badarg}",
        "dist_active|true",
    ];
    assert_eq!(
        otp.rows, expected,
        "pinned OTP 29.0.5 export-stub lifecycle changed:\nstdout: {}",
        otp.stdout
    );

    let dream = run(Command::new(dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell"])
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("esidrm", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM export-stub probe failed:\nstdout: {}\nstderr: {}",
        dream.stdout,
        dream.stderr
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "export stubs from make_fun/3 and distribution",
    );
}
