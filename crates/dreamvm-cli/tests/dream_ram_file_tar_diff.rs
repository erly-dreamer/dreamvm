//! Differential test for the in-VM `ram_file_drv` driver via `erl_tar` and
//! `ram_file`, run through `dream escript` against OTP-29's own `escript`.
//!
//! ## What this guards
//!
//! `file:open(Bin, [ram, ...])` and `erl_tar:extract({binary, _}, ...)` open
//! OTP's `ram_file_drv` linked-in driver
//! (`erlang:open_port({spawn, "ram_file_drv"}, Opts)`,
//! `lib/kernel/src/ram_file.erl` `ll_open`). DREAM has no loadable `.so`
//! drivers, so before this driver existed the `{spawn, "ram_file_drv"}` open
//! fell through to the OS-spawn path (`ram_file_drv: command not found`) and the
//! caller hung forever waiting for the protocol reply -- a hard hang on the
//! release-extraction path used by `rebar3`/`mix` and `erl_tar:extract` of an
//! in-memory tarball.
//!
//! The driver is now an in-VM port (`dreamvm-port::ram_file`). These tests run
//! the real `erl_tar`/`ram_file` Erlang code on DREAM's VM and assert the output
//! byte-matches OTP-29. Without the driver they fail (DREAM times out and prints
//! nothing where OTP prints the result).
//!
//! These are differential, not golden: they assert DREAM and OTP agree on the
//! same script, tracking OTP behaviour if it shifts. OTP source for the wire
//! protocol: `erts/emulator/beam/drivers/common/ram_file_drv.c`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-ramfile-test-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run a command with a wall-clock timeout. Returns `(stdout, code)`; a
/// timed-out process is killed and reported as `("<TIMEOUT>", -2)` so a hang
/// (the pre-fix behaviour) is a loud, deterministic failure rather than a
/// stalled test run.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> (String, i32) {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().expect("spawn child");
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            let mut out = String::new();
            if let Some(mut so) = child.stdout.take() {
                use std::io::Read;
                let _ = so.read_to_string(&mut out);
            }
            return (out, status.code().unwrap_or(-1));
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return ("<TIMEOUT>".to_string(), -2);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run_otp(otp_root: &Path, script: &Path) -> (String, i32) {
    let mut cmd = Command::new(otp_root.join("bin").join("escript"));
    cmd.arg(script);
    run_with_timeout(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path) -> (String, i32) {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_with_timeout(cmd, Duration::from_secs(30))
}

/// Write `body` as an escript, then assert DREAM's stdout + exit code match
/// OTP-29's on the same script.
fn assert_escript_matches(otp_root: &Path, dir: &Path, name: &str, body: &str) {
    let script = dir.join(name);
    std::fs::write(&script, format!("#!/usr/bin/env escript\n{body}")).expect("write escript");
    let otp = run_otp(otp_root, &script);
    let dream = run_dream(otp_root, &script);
    assert_eq!(
        dream.0, otp.0,
        "[{name}] stdout diverged: dream={:?} otp={:?}",
        dream.0, otp.0
    );
    assert_eq!(
        dream.1, otp.1,
        "[{name}] exit code diverged: dream={} otp={}",
        dream.1, otp.1
    );
}

/// `ram_file:open/2` read path -- the minimal reproducer for the original hang.
/// `file:open(Bin, [ram, binary, read])` returns a `ram_file` descriptor; read,
/// position, and read-back must match OTP byte-for-byte.
#[test]
fn ram_file_read_path_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ram_file_read_path_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    assert_escript_matches(
        &otp_root,
        &dir,
        "ram_read.escript",
        "main(_) ->\n\
         \x20\x20{ok,Fd} = file:open(<<\"hello ram file\">>, [ram,binary,read]),\n\
         \x20\x20io:format(\"READ ~p~n\", [file:read(Fd,5)]),\n\
         \x20\x20io:format(\"POS ~p~n\", [file:position(Fd,{cur,0})]),\n\
         \x20\x20io:format(\"REST ~p~n\", [file:read(Fd,100)]),\n\
         \x20\x20io:format(\"EOF ~p~n\", [file:read(Fd,1)]),\n\
         \x20\x20file:close(Fd).\n",
    );
}

/// `ram_file` read/write/pread/truncate/get_file round-trip.
#[test]
fn ram_file_write_path_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ram_file_write_path_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    assert_escript_matches(
        &otp_root,
        &dir,
        "ram_write.escript",
        "main(_) ->\n\
         \x20\x20{ok,Fd} = ram_file:open(<<\"initial\">>, [read,write,binary]),\n\
         \x20\x20{ok,7} = file:position(Fd,{eof,0}),\n\
         \x20\x20ok = file:write(Fd,<<\" appended\">>),\n\
         \x20\x20io:format(\"GET ~p~n\", [ram_file:get_file(Fd)]),\n\
         \x20\x20io:format(\"SIZE ~p~n\", [ram_file:get_size(Fd)]),\n\
         \x20\x20{ok,0} = file:position(Fd,{bof,0}),\n\
         \x20\x20io:format(\"READ ~p~n\", [file:read(Fd,7)]),\n\
         \x20\x20io:format(\"PREAD ~p~n\", [file:pread(Fd,8,8)]),\n\
         \x20\x20{ok,7} = file:position(Fd,{bof,7}),\n\
         \x20\x20ok = file:truncate(Fd),\n\
         \x20\x20io:format(\"TRUNC ~p~n\", [ram_file:get_file(Fd)]),\n\
         \x20\x20file:close(Fd).\n",
    );
}

/// `erl_tar:extract({binary, _}, [memory])` -- the release-extraction path that
/// hung before the driver existed. The tarball is built on disk with pinned
/// metadata, then read back from an in-memory binary (the `ram_file` read path).
#[test]
fn erl_tar_extract_from_binary_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: erl_tar_extract_from_binary_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    let tar = dir.join("t.tar");
    let tar_str = tar.display().to_string().replace('\\', "\\\\");
    assert_escript_matches(
        &otp_root,
        &dir,
        "tar_binary.escript",
        &format!(
            "main(_) ->\n\
             \x20\x20Opts = [{{mtime,1600000000}},{{uid,0}},{{gid,0}},{{mode,8#644}}],\n\
             \x20\x20{{ok,T}} = erl_tar:open(\"{tar}\", [write]),\n\
             \x20\x20ok = erl_tar:add(T, <<\"alpha contents\\n\">>, \"a.txt\", Opts),\n\
             \x20\x20ok = erl_tar:add(T, <<0,1,2,3,255,254>>, \"d/b.bin\", Opts),\n\
             \x20\x20ok = erl_tar:close(T),\n\
             \x20\x20{{ok,Bin}} = file:read_file(\"{tar}\"),\n\
             \x20\x20{{ok,Got}} = erl_tar:extract({{binary,Bin}}, [memory]),\n\
             \x20\x20io:format(\"EXTRACT ~p~n\", [lists:sort(Got)]),\n\
             \x20\x20io:format(\"TABLE ~p~n\", [erl_tar:table({{binary,Bin}})]),\n\
             \x20\x20%% error shape on a corrupt in-memory archive\n\
             \x20\x20io:format(\"BAD ~p~n\", [erl_tar:extract({{binary,<<\"not a tar archive\">>}}, [memory])]).\n",
            tar = tar_str
        ),
    );
}
