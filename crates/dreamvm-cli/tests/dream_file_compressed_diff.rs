//! Differential test for transparent gzip read/write via
//! `file:open(F, [compressed])`, run through `dreamvm escript` against OTP-29's
//! own `escript`.
//!
//! ## What this guards
//!
//! OTP's `compressed` open mode wraps a `prim_file` handle in a streaming zlib
//! layer: `file:open(F, [raw, read, compressed_one])` (the shape `erl_tar`
//! uses for a gzipped tar filename) routes through `raw_file_io:open/2` ->
//! `raw_file_io_compressed` -> `raw_file_io_inflate`, which reads raw bytes
//! from the underlying handle and feeds them through `zlib:inflate/2` on a
//! `zlib:open()` stream (`inflateInit(Z, 16+15, cut|reset)`). The write side
//! mirrors this through `raw_file_io_deflate` and `zlib:deflate/3`.
//!
//! DREAM has no efile driver: the transparent gzip is NOT a DREAM-native
//! intercept. It works because DREAM auto-loads OTP's own `raw_file_io_*`
//! bytecode and serves it with two native surfaces -- the `prim_file:*` handle
//! BIFs (the raw, uncompressed device in `dreamvm-bif-file`) and the streaming
//! `zlib:*` port API (`open/0`, `inflateInit/1,2,3`, `inflate/2,3`,
//! `inflateReset/1`, `safeInflate/2`, `deflateInit/1,2,6`, `deflate/2,3`,
//! `deflateEnd/1` in `dreamvm-bif-erlang::zlib_mod`). Before the streaming
//! zlib surface landed, `file:open([compressed])` accepted-and-ignored the
//! mode and `erl_tar:table(F, [compressed])` returned `{error, eio}`; these
//! tests lock the transparent-gzip behaviour in against silent regression.
//!
//! These are differential, not golden: they assert DREAM and OTP agree on the
//! same script, tracking OTP behaviour if it shifts. OTP source for the layer:
//! `lib/kernel/src/raw_file_io_inflate.erl` / `raw_file_io_deflate.erl`.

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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-comp-test-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run a command with a wall-clock timeout. Returns `(stdout, code)`; a
/// timed-out process is killed and reported as `("<TIMEOUT>", -2)` so a hang
/// (e.g. an unsupported zlib op deadlocking the io-server) is a loud,
/// deterministic failure rather than a stalled test run.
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
    run_with_timeout(cmd, Duration::from_secs(40))
}

fn run_dream(otp_root: &Path, script: &Path) -> (String, i32) {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_with_timeout(cmd, Duration::from_secs(40))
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

/// `file:open(F, [write, compressed])` write then `[read, compressed]` read
/// round-trip. The on-disk bytes must be real gzip (magic `31,139`) and the
/// readback must transparently gunzip back to the written payload -- matching
/// OTP byte-for-byte. This is the minimal reproducer for the original
/// accepted-and-ignored `compressed` mode (which yielded raw gzip bytes on
/// read, or `{error, eio}` through `erl_tar`).
#[test]
fn file_open_compressed_round_trip_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: file_open_compressed_round_trip_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    let gz = dir.join("rt.gz");
    let gz_str = gz.display().to_string().replace('\\', "\\\\");
    assert_escript_matches(
        &otp_root,
        &dir,
        "compressed_round_trip.escript",
        &format!(
            "main(_) ->\n\
             \x20\x20F = \"{gz}\",\n\
             \x20\x20{{ok,Wd}} = file:open(F, [write, compressed]),\n\
             \x20\x20ok = file:write(Wd, <<\"hello compressed world\\n\">>),\n\
             \x20\x20ok = file:write(Wd, <<\"second line\\n\">>),\n\
             \x20\x20ok = file:close(Wd),\n\
             \x20\x20{{ok,Raw}} = file:read_file(F),\n\
             \x20\x20io:format(\"MAGIC ~p~n\", [binary:part(Raw, 0, 2)]),\n\
             \x20\x20{{ok,Rd}} = file:open(F, [read, compressed]),\n\
             \x20\x20io:format(\"READ ~p~n\", [file:read(Rd, 100)]),\n\
             \x20\x20io:format(\"EOF ~p~n\", [file:read(Rd, 1)]),\n\
             \x20\x20ok = file:close(Rd),\n\
             \x20\x20io:format(\"GUNZIP ~p~n\", [zlib:gunzip(Raw)]).\n",
            gz = gz_str
        ),
    );
}

/// `erl_tar:table(F, [compressed])` + `erl_tar:extract(F, [compressed, memory])`
/// over an `erl_tar`-written `.tar.gz` (the `make_tar` output shape). This is
/// the exact symptom the sasl lane reported: before the streaming zlib surface,
/// the `[raw, read, compressed_one]` open `erl_tar` issues for a gzipped tar
/// filename returned `{error, eio}`. The whole table + extract must match OTP.
#[test]
fn erl_tar_compressed_table_and_extract_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: erl_tar_compressed_table_and_extract_matches_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let tgz = dir.join("out.tar.gz");
    let tgz_str = tgz.display().to_string().replace('\\', "\\\\");
    assert_escript_matches(
        &otp_root,
        &dir,
        "compressed_tar.escript",
        &format!(
            "main(_) ->\n\
             \x20\x20Opts = [{{mtime,1600000000}},{{uid,0}},{{gid,0}},{{mode,8#644}}],\n\
             \x20\x20{{ok,T}} = erl_tar:open(\"{tgz}\", [write, compressed]),\n\
             \x20\x20ok = erl_tar:add(T, <<\"alpha contents\\n\">>, \"a.txt\", Opts),\n\
             \x20\x20ok = erl_tar:add(T, <<0,1,2,3,255,254>>, \"d/b.bin\", Opts),\n\
             \x20\x20ok = erl_tar:close(T),\n\
             \x20\x20{{ok,Raw}} = file:read_file(\"{tgz}\"),\n\
             \x20\x20io:format(\"MAGIC ~p~n\", [binary:part(Raw, 0, 2)]),\n\
             \x20\x20io:format(\"TABLE ~p~n\", [erl_tar:table(\"{tgz}\", [compressed])]),\n\
             \x20\x20io:format(\"EXTRACT ~p~n\", [erl_tar:extract(\"{tgz}\", [compressed, memory])]).\n",
            tgz = tgz_str
        ),
    );
}

/// `safeInflate/2` reports one bounded output chunk at a time. The codec keeps
/// compressed bytes that it accepted but could not process before filling that
/// chunk, and an empty follow-up call must continue draining those bytes.
///
/// Hex uses this exact loop to enforce an unpacked-size limit before reading a
/// package tar. DREAM previously opened gzip mode as a zlib-framed stream. Its
/// pending-input accounting could also discard a buffered gzip tail after the
/// first call. The resulting tar failed later with an invalid header checksum.
#[test]
fn safe_inflate_drains_buffered_input_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: safe_inflate_drains_buffered_input_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    assert_escript_matches(
        &otp_root,
        &dir,
        "safe_inflate_buffered.escript",
        "main(_) ->\n\
         \x20\x20Data = binary:copy(<<\"DREAM-safe-inflate-boundary-\">>, 1024),\n\
         \x20\x20Compressed = zlib:gzip(Data),\n\
         \x20\x20Z = zlib:open(),\n\
         \x20\x20ok = zlib:inflateInit(Z, 31, cut),\n\
         \x20\x20Result = drain(Z, zlib:safeInflate(Z, Compressed), [], 64),\n\
         \x20\x20ok = zlib:close(Z),\n\
         \x20\x20io:format(\"~p~n\", [{byte_size(Data), byte_size(Compressed), Result}]).\n\
         drain(_Z, {finished, Chunk}, Acc, _Remaining) ->\n\
         \x20\x20Out = iolist_to_binary(lists:reverse(Acc, Chunk)),\n\
         \x20\x20{finished, byte_size(Out), erlang:md5(Out)};\n\
         drain(_Z, {continue, Chunk}, Acc, 0) ->\n\
         \x20\x20{stalled, iolist_size([Chunk | Acc])};\n\
         drain(Z, {continue, Chunk}, Acc, Remaining) ->\n\
         \x20\x20drain(Z, zlib:safeInflate(Z, <<>>), [Chunk | Acc], Remaining - 1).\n",
    );
}

/// Auto-detect mode must wait for a complete wrapper header, keep accepting
/// empty drain calls while it waits, and choose the wrapper again after reset.
/// This exercises both formats accepted by zlib's `window_bits + 32` mode on
/// the same stream instead of assuming that auto-detect means zlib framing.
#[test]
fn inflate_auto_detect_streaming_and_reset_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: inflate_auto_detect_streaming_and_reset_matches_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    assert_escript_matches(
        &otp_root,
        &dir,
        "inflate_auto_detect.escript",
        "main(_) ->\n\
         \x20\x20Data = binary:copy(<<\"auto-detect-wrapper-\">>, 1024),\n\
         \x20\x20Gzip = zlib:gzip(Data),\n\
         \x20\x20Zlib = zlib:compress(Data),\n\
         \x20\x20Z = zlib:open(),\n\
         \x20\x20ok = zlib:inflateInit(Z, 47, cut),\n\
         \x20\x20GzipResult = fragmented(Z, Gzip),\n\
         \x20\x20ok = zlib:inflateReset(Z),\n\
         \x20\x20ZlibResult = fragmented(Z, Zlib),\n\
         \x20\x20ok = zlib:inflateReset(Z),\n\
         \x20\x20GzipAgain = fragmented(Z, Gzip),\n\
         \x20\x20ok = zlib:close(Z),\n\
         \x20\x20io:format(\"~p~n\", [{GzipResult, ZlibResult, GzipAgain}]).\n\
         fragmented(Z, <<HeaderByte, Rest/binary>>) ->\n\
         \x20\x20{finished, []} = zlib:safeInflate(Z, <<HeaderByte>>),\n\
         \x20\x20{finished, []} = zlib:safeInflate(Z, <<>>),\n\
         \x20\x20drain(Z, zlib:safeInflate(Z, Rest), [], 64).\n\
         drain(_Z, {finished, Chunk}, Acc, _Remaining) ->\n\
         \x20\x20Out = iolist_to_binary(lists:reverse(Acc, Chunk)),\n\
         \x20\x20{finished, byte_size(Out), erlang:md5(Out)};\n\
         drain(_Z, {continue, Chunk}, Acc, 0) ->\n\
         \x20\x20{stalled, iolist_size([Chunk | Acc])};\n\
         drain(Z, {continue, Chunk}, Acc, Remaining) ->\n\
         \x20\x20drain(Z, zlib:safeInflate(Z, <<>>), [Chunk | Acc], Remaining - 1).\n",
    );
}
