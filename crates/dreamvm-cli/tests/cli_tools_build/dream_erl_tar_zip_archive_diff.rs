//! Differential sweep for the OTP archive modules `erl_tar` and `zip`, run
//! through `dreamvm escript` against OTP-29's own `escript`.
//!
//! ## What this guards
//!
//! `erl_tar` and `zip` are pure OTP stdlib bytecode. DREAM auto-loads their
//! `.beam` and serves them over its native `file:*` / `prim_file:*` handle
//! BIFs (`dreamvm-bif-io`), the streaming + one-shot `zlib:*` surface
//! (`dreamvm-bif-stdlib::zlib_mod`), `erlang:crc32/*` (`checksum.rs`), and the
//! binary BIFs. The archive FORMAT is therefore a function of how faithfully
//! those native surfaces reproduce C BEAM's behaviour:
//!
//! - **tar format**: the 512-byte header blocks, the GNU `././@LongLink`
//!   long-name/long-link extension, symlink + directory typeflags, octal
//!   mode/uid/gid/mtime fields, and the header checksum. A wrong byte breaks
//!   cross-tool extraction.
//! - **zip format**: the local file header, the central directory, the
//!   end-of-central-directory record, the per-entry CRC-32 (`erlang:crc32`),
//!   and the stored-vs-deflated method selection.
//!
//! The BEAM-compat-critical property is byte-for-byte archive compatibility:
//! an OTP-created archive must extract on DREAM and a DREAM-created archive
//! must extract on OTP, both producing the original bytes. These tests assert
//! that directly (the `cross_read_*` cases) on top of round-trip and
//! table-shape equivalence.
//!
//! These are differential, not golden: they assert DREAM and OTP agree on the
//! same script, tracking OTP behaviour if it shifts. Archive bytes that embed
//! a live `localtime()` (zip) or a real on-disk file mtime (tar of a path) are
//! NOT compared byte-for-byte across the two runs -- the cases that assert
//! byte-identity pin every timestamp via the incremental `erl_tar:add/4`
//! `{mtime,_}` option (tar) or `file:write_file_info/2` (zip), so the only
//! remaining input to the bytes is the archive logic itself.
//!
//! OTP sources: `lib/stdlib/src/erl_tar.erl`, `lib/stdlib/src/zip.erl`.

#[allow(unused_imports)]
use crate::support;

use support::{TempDir, otp_root};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("tarzip-{tag}"))
}

/// Run a command with a wall-clock timeout. Returns `(stdout, code, stderr)`; a
/// timed-out process is killed and reports stdout `<TIMEOUT>` and code `-2`, so a hang
/// is a loud, deterministic failure rather than a stalled test run.
fn run_with_timeout(cmd: Command, timeout: Duration) -> (String, i32, String) {
    let run = support::run_bounded(cmd, timeout);
    if run.timed_out {
        return ("<TIMEOUT>".to_string(), -2, run.stderr);
    }
    (run.stdout, run.status.code().unwrap_or(-1), run.stderr)
}

/// The stdout of a reader leg that exited zero and printed something, so equal
/// output cannot come from legs that all failed.
fn reader_stdout(leg: &str, run: (String, i32, String)) -> String {
    let (stdout, code, stderr) = run;
    assert_eq!(
        code, 0,
        "{leg} reader must exit zero\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.trim().is_empty(),
        "{leg} reader printed nothing\nstderr:\n{stderr}"
    );
    stdout
}

fn run_otp(otp_root: &Path, script: &Path, args: &[&str]) -> (String, i32, String) {
    run_otp_in(otp_root, script, args, None)
}

fn run_otp_in(
    otp_root: &Path,
    script: &Path,
    args: &[&str],
    cwd: Option<&Path>,
) -> (String, i32, String) {
    let mut cmd = Command::new(otp_root.join("bin").join("escript"));
    cmd.arg(script).args(args);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    run_with_timeout(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path, args: &[&str]) -> (String, i32, String) {
    run_dream_in(otp_root, script, args, None)
}

fn run_dream_in(
    otp_root: &Path,
    script: &Path,
    args: &[&str],
    cwd: Option<&Path>,
) -> (String, i32, String) {
    let mut cmd = Command::new(support::dream_bin());
    cmd.arg("escript")
        .arg(script)
        .args(args)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    run_with_timeout(cmd, Duration::from_secs(30))
}

/// Write `body` as an escript, then assert DREAM's stdout + exit code match
/// OTP-29's on the same script. Each run gets its own cwd so on-disk scratch
/// files never collide.
fn assert_escript_matches(otp_root: &Path, name: &str, body: &str) {
    let otp_dir = tempdir(&format!("{name}-otp"));
    let dream_dir = tempdir(&format!("{name}-dream"));
    let script_otp = otp_dir.join(name);
    let script_dream = dream_dir.join(name);
    let full = format!("#!/usr/bin/env escript\n{body}");
    std::fs::write(&script_otp, &full).expect("write otp escript");
    std::fs::write(&script_dream, &full).expect("write dreamvm escript");

    // Run each child with its own working directory (set on the spawned
    // process, never on the test runner's global cwd) so the relative scratch
    // paths in the script land in isolated directories and parallel tests do
    // not race on a shared cwd.
    let otp = run_otp_in(otp_root, &script_otp, &[], Some(&otp_dir));
    let dream = run_dream_in(otp_root, &script_dream, &[], Some(&dream_dir));

    let _ = std::fs::remove_dir_all(&otp_dir);
    let _ = std::fs::remove_dir_all(&dream_dir);

    assert_eq!(
        otp.1, 0,
        "[{name}] OTP oracle must exit zero\n stdout={:?}\n stderr={}",
        otp.0, otp.2
    );
    assert_eq!(
        dream.0, otp.0,
        "[{name}] stdout diverged:\n dream={:?}\n   otp={:?}\n dream status={} stderr={}\n   otp status={} stderr={}",
        dream.0, otp.0, dream.1, dream.2, otp.1, otp.2
    );
    assert_eq!(
        dream.1, otp.1,
        "[{name}] exit code diverged: dream={} otp={}\n dream stderr={}\n   otp stderr={}",
        dream.1, otp.1, dream.2, otp.2
    );
}

// ---------------------------------------------------------------------------
// erl_tar
// ---------------------------------------------------------------------------

/// Byte-exact tar create with pinned metadata: a file, a subdir file, and a
/// 168-char GNU long name (the `././@LongLink` extension). The compared
/// evidence is the whole-archive MD5 + byte length, the verbose table tuples
/// `{Name,Type,Size,MTime,Mode,Uid,Gid}`, and the extracted entry NAMES (the
/// in-memory extract is projected to names; its payloads are not compared).
#[test]
fn erl_tar_create_longname_byte_exact() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "tar_longname.escript",
        "main(_) ->\n\
         \x20\x20Long = lists:flatten(lists:duplicate(20, \"longdir/\")) ++ \"file.txt\",\n\
         \x20\x20Opts = [{mtime,1600000000},{uid,7},{gid,11},{mode,8#640}],\n\
         \x20\x20{ok,T} = erl_tar:open(\"t.tar\", [write]),\n\
         \x20\x20ok = erl_tar:add(T, <<\"alpha\\n\">>, \"a.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<\"deep\\n\">>, \"d/b.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<\"longcontents\\n\">>, Long, Opts),\n\
         \x20\x20ok = erl_tar:close(T),\n\
         \x20\x20{ok,Bin} = file:read_file(\"t.tar\"),\n\
         \x20\x20io:format(\"MD5 ~s~n\", [[io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= erlang:md5(Bin)]]),\n\
         \x20\x20io:format(\"LEN ~p~n\", [byte_size(Bin)]),\n\
         \x20\x20io:format(\"TABLE ~p~n\", [element(2, erl_tar:table(\"t.tar\", [verbose]))]),\n\
         \x20\x20io:format(\"EXTRACT ~p~n\", [lists:sort([N || {N,_} <- element(2, erl_tar:extract(\"t.tar\", [memory]))])]).\n",
    );
}

/// Byte-exact tar with a symlink entry and a long (>100 char) symlink target
/// (the GNU long-link extension). Pinned mtime so the archive bytes are
/// deterministic. The compared evidence is the whole-archive MD5 and the
/// verbose table, so the symlink typeflag must survive into
/// `{Name,Type,Size,MTime,Mode,Uid,Gid}` on both engines; no extraction runs
/// in this case.
#[test]
fn erl_tar_symlink_and_long_link_byte_exact() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "tar_symlink.escript",
        "main(_) ->\n\
         \x20\x20Opts = [{mtime,1600000000},{uid,5},{gid,9}],\n\
         \x20\x20ok = filelib:ensure_dir(\"ts/\"),\n\
         \x20\x20_ = file:delete(\"ts/lnk\"),\n\
         \x20\x20LongTgt = lists:flatten(lists:duplicate(120, \"y\")),\n\
         \x20\x20ok = file:make_symlink(LongTgt, \"ts/lnk\"),\n\
         \x20\x20{ok,T} = erl_tar:open(\"s.tar\", [write]),\n\
         \x20\x20ok = erl_tar:add(T, <<\"real file\\n\">>, \"real.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, \"ts/lnk\", \"lnk\", Opts),\n\
         \x20\x20ok = erl_tar:close(T),\n\
         \x20\x20{ok,Bin} = file:read_file(\"s.tar\"),\n\
         \x20\x20io:format(\"MD5 ~s~n\", [[io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= erlang:md5(Bin)]]),\n\
         \x20\x20io:format(\"TABLE ~p~n\", [element(2, erl_tar:table(\"s.tar\", [verbose]))]).\n",
    );
}

/// `erl_tar` option surface: `format_error/1` strings, the `{files,_}` extract
/// filter, and `keep_old_files` (a second extract must not clobber a modified
/// file).
#[test]
fn erl_tar_options_and_format_error() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "tar_options.escript",
        "main(_) ->\n\
         \x20\x20io:format(\"FE_eof ~p~n\", [erl_tar:format_error(eof)]),\n\
         \x20\x20io:format(\"FE_bad ~p~n\", [erl_tar:format_error({bad_header,\"x\"})]),\n\
         \x20\x20Opts = [{mtime,1600000000},{uid,0},{gid,0}],\n\
         \x20\x20{ok,T} = erl_tar:open(\"f.tar\", [write]),\n\
         \x20\x20ok = erl_tar:add(T, <<\"one\\n\">>, \"one.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<\"two\\n\">>, \"two.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<\"three\\n\">>, \"three.txt\", Opts),\n\
         \x20\x20ok = erl_tar:close(T),\n\
         \x20\x20io:format(\"FILTER ~p~n\", [element(2, erl_tar:extract(\"f.tar\", [memory,{files,[\"two.txt\"]}]))]),\n\
         \x20\x20ok = filelib:ensure_dir(\"kof/\"),\n\
         \x20\x20ok = erl_tar:extract(\"f.tar\", [{cwd,\"kof\"}]),\n\
         \x20\x20ok = file:write_file(\"kof/one.txt\", <<\"MODIFIED\\n\">>),\n\
         \x20\x20ok = erl_tar:extract(\"f.tar\", [{cwd,\"kof\"},keep_old_files]),\n\
         \x20\x20io:format(\"KOF ~p~n\", [file:read_file(\"kof/one.txt\")]).\n",
    );
}

/// Compressed tar (`[compressed]` -> gzipped) round-trip, plus the
/// `dereference` option (a symlink is stored as a regular file holding the
/// target's content). Bytes are not byte-compared (gzip embeds an mtime). The
/// compared evidence: the gz table projected to entry NAMES, the gz extraction
/// contents, the dereference table projected to `{Type,Size}` per entry, and
/// the dereference extraction contents.
#[test]
fn erl_tar_compressed_and_dereference() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "tar_compressed.escript",
        "main(_) ->\n\
         \x20\x20ok = filelib:ensure_dir(\"dr/\"),\n\
         \x20\x20ok = file:write_file(\"dr/target.txt\", <<\"real target data\\n\">>),\n\
         \x20\x20_ = file:delete(\"dr/sl\"),\n\
         \x20\x20ok = file:make_symlink(\"target.txt\", \"dr/sl\"),\n\
         \x20\x20ok = erl_tar:create(\"c.tar.gz\", [\"dr/target.txt\"], [compressed]),\n\
         \x20\x20io:format(\"GZTAB ~p~n\", [[N || {N,_,_,_,_,_,_} <- element(2, erl_tar:table(\"c.tar.gz\", [compressed,verbose]))]]),\n\
         \x20\x20io:format(\"GZDATA ~p~n\", [lists:sort(element(2, erl_tar:extract(\"c.tar.gz\", [compressed,memory])))]),\n\
         \x20\x20ok = erl_tar:create(\"deref.tar\", [\"dr/sl\"], [dereference]),\n\
         \x20\x20io:format(\"DEREF ~p~n\", [[{Ty,Sz} || {_,Ty,Sz,_,_,_,_} <- element(2, erl_tar:table(\"deref.tar\", [verbose]))]]),\n\
         \x20\x20io:format(\"DEREFDATA ~p~n\", [element(2, erl_tar:extract(\"deref.tar\", [memory]))]).\n",
    );
}

// ---------------------------------------------------------------------------
// zip
// ---------------------------------------------------------------------------

/// Byte-exact zip create with pinned per-entry mtimes (set on disk via
/// `file:write_file_info/2` so the embedded DOS time is deterministic). The
/// whole-archive MD5 must match OTP -- this exercises the local file header,
/// central directory, EOCD record, and the per-entry CRC-32.
#[test]
fn zip_create_byte_exact() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "zip_create.escript",
        "-include_lib(\"kernel/include/file.hrl\").\n\
         set_mtime(F, MT) ->\n\
         \x20\x20{ok, FI} = file:read_file_info(F),\n\
         \x20\x20ok = file:write_file_info(F, FI#file_info{mtime=MT, atime=MT}).\n\
         main(_) ->\n\
         \x20\x20MT = {{2021,1,1},{0,0,0}},\n\
         \x20\x20ok = filelib:ensure_dir(\"zd/d/\"),\n\
         \x20\x20ok = file:write_file(\"zd/a.txt\", <<\"alpha contents\\n\">>),\n\
         \x20\x20ok = file:write_file(\"zd/d/b.bin\", <<0,1,2,3,255,254>>),\n\
         \x20\x20set_mtime(\"zd/a.txt\", MT),\n\
         \x20\x20set_mtime(\"zd/d/b.bin\", MT),\n\
         \x20\x20{ok, {_, Zip}} = zip:create(\"p.zip\", [\"zd/a.txt\",\"zd/d/b.bin\"], [memory]),\n\
         \x20\x20io:format(\"MD5 ~s~n\", [[io_lib:format(\"~2.16.0b\",[X]) || <<X>> <= erlang:md5(Zip)]]),\n\
         \x20\x20io:format(\"LEN ~p~n\", [byte_size(Zip)]).\n",
    );
}

/// zip open-archive handle API: `zip_open`/`zip_get` (all + one)/`zip_close`,
/// `zip:foldl/3`, and `zip:table/1`. The compared evidence is the fold rows
/// `{Name,#file_info.size,BinSize}` and the table rows projected to
/// `{Name,Size,Offset,CompSize}` for file entries; the archive has no comment,
/// so `#zip_comment{}` shapes are covered by the dedicated
/// `zip_list_dir_and_zip_list_dir_shape_matches_otp` test. The live
/// `localtime()` mtime in the file_info varies and the script normalises it
/// away by reporting only the stable fields.
#[test]
fn zip_open_archive_api_and_foldl() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "zip_api.escript",
        "-include_lib(\"kernel/include/file.hrl\").\n\
         main(_) ->\n\
         \x20\x20Files = [{\"a.txt\", <<\"alpha\\n\">>}, {\"d/b.txt\", <<\"beta in dir\\n\">>}],\n\
         \x20\x20{ok, {_, Zip}} = zip:create(\"m.zip\", Files, [memory]),\n\
         \x20\x20{ok, H} = zip:zip_open(Zip, [memory]),\n\
         \x20\x20io:format(\"GETALL ~p~n\", [zip:zip_get(H)]),\n\
         \x20\x20io:format(\"GETONE ~p~n\", [zip:zip_get(\"a.txt\", H)]),\n\
         \x20\x20ok = zip:zip_close(H),\n\
         \x20\x20F = fun(Name, GetInfo, GetBin, Acc) ->\n\
         \x20\x20\x20\x20FI = GetInfo(), Bin = GetBin(),\n\
         \x20\x20\x20\x20[{Name, FI#file_info.size, byte_size(Bin)} | Acc]\n\
         \x20\x20end,\n\
         \x20\x20io:format(\"FOLDL ~p~n\", [lists:sort(element(2, zip:foldl(F, [], {\"m.zip\", Zip})))]),\n\
         \x20\x20%% table: report only the stable {Name,Size,Offset,CompSize} per entry\n\
         \x20\x20{ok, Tab} = zip:table(Zip),\n\
         \x20\x20Rows = [{N,Sz,Off,CS} || {zip_file,N,#file_info{size=Sz},_,Off,CS} <- Tab],\n\
         \x20\x20io:format(\"TABLE ~p~n\", [Rows]).\n",
    );
}

/// zip mixed compression: `{compress, [Ext]}` selects deflate per extension
/// (the rest are stored). Each emitted row reports, per entry, the
/// compressed-smaller-than-raw and stored-equals-raw size relations plus the
/// raw size, followed by a round-trip extraction-equality boolean; the probe
/// asserts the round trip recovered the originals. The differential pins the
/// same rows on both engines.
#[test]
fn zip_mixed_compression() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "zip_mixed.escript",
        "main(_) ->\n\
         \x20\x20Files = [{\"keep.txt\", <<\"this is compressible compressible compressible\\n\">>},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20 {\"raw.bin\", <<1,2,3,4,5,6,7,8,9,10>>},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20 {\"skip.png\", <<\"PNGDATA-uncompressed\">>}],\n\
         \x20\x20{ok, {_, Z}} = zip:create(\"m.zip\", Files, [memory, {compress, [\".txt\"]}]),\n\
         \x20\x20{ok, T} = zip:table(Z),\n\
         \x20\x20io:format(\"ROWS ~p~n\", [[{N, CS > 0 andalso CS < element(2, Info), CS =:= element(2, Info), element(2, Info)} || {zip_file,N,Info,_,_Off,CS} <- T]]),\n\
         \x20\x20true = lists:sort(element(2, zip:unzip(Z, [memory]))) =:= lists:sort(Files),\n\
         \x20\x20io:format(\"OK ~p~n\", [true]).\n",
    );
}

// ---------------------------------------------------------------------------
// Cross-read: the BEAM-compat-critical property
// ---------------------------------------------------------------------------

/// A tar created by ONE engine must extract on the OTHER, byte-exact. The
/// producer is named on `argv` so the same script writes `out.tar` once on each
/// VM; the harness then reads each archive on the opposite VM and on the same
/// VM and asserts all four extractions agree.
///
/// This is the heart of BEAM-compat: a single wrong header byte would make the
/// foreign reader reject or mis-extract the archive.
#[test]
fn cross_read_tar_otp_dream() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("xtar");
    let make = dir.join("make.escript");
    let read = dir.join("read.escript");
    std::fs::write(
        &make,
        "#!/usr/bin/env escript\n\
         main([Out]) ->\n\
         \x20\x20Opts = [{mtime,1600000000},{uid,0},{gid,0}],\n\
         \x20\x20{ok,T} = erl_tar:open(Out, [write]),\n\
         \x20\x20ok = erl_tar:add(T, <<\"alpha\\n\">>, \"a.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<0,1,2,3,255,254,200,100>>, \"d/b.bin\", Opts),\n\
         \x20\x20ok = erl_tar:close(T).\n",
    )
    .expect("write make.escript");
    std::fs::write(
        &read,
        "#!/usr/bin/env escript\n\
         main([In]) ->\n\
         \x20\x20{ok,Got} = erl_tar:extract(In, [memory]),\n\
         \x20\x20io:format(\"~p~n\", [lists:sort(Got)]).\n",
    )
    .expect("write read.escript");

    let otp_tar = dir.join("otp.tar");
    let dream_tar = dir.join("dream.tar");
    run_otp(&otp_root, &make, &[otp_tar.to_str().unwrap()]);
    run_dream(&otp_root, &make, &[dream_tar.to_str().unwrap()]);

    // Same producer, same pinned mtime -> the two tars must be byte-identical.
    let otp_bytes = std::fs::read(&otp_tar).expect("read otp.tar");
    let dream_bytes = std::fs::read(&dream_tar).expect("read dream.tar");
    assert_eq!(
        otp_bytes, dream_bytes,
        "tar bytes diverged between OTP and DREAM producers"
    );

    let expect = reader_stdout(
        "OTP reading OTP",
        run_otp(&otp_root, &read, &[otp_tar.to_str().unwrap()]),
    );
    let dream_reads_otp = reader_stdout(
        "DREAM reading OTP",
        run_dream(&otp_root, &read, &[otp_tar.to_str().unwrap()]),
    );
    let otp_reads_dream = reader_stdout(
        "OTP reading DREAM",
        run_otp(&otp_root, &read, &[dream_tar.to_str().unwrap()]),
    );
    let dream_reads_dream = reader_stdout(
        "DREAM reading DREAM",
        run_dream(&otp_root, &read, &[dream_tar.to_str().unwrap()]),
    );

    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(dream_reads_otp, expect, "DREAM mis-read an OTP-made tar");
    assert_eq!(otp_reads_dream, expect, "OTP mis-read a DREAM-made tar");
    assert_eq!(dream_reads_dream, expect, "DREAM mis-read its own tar");
}

/// A zip created by ONE engine must extract on the OTHER. zip embeds a DOS
/// mtime so the two producers' bytes are NOT compared; the extracted contents
/// and the table names are.
#[test]
fn cross_read_zip_otp_dream() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("xzip");
    let make = dir.join("make.escript");
    let read = dir.join("read.escript");
    std::fs::write(
        &make,
        "#!/usr/bin/env escript\n\
         main([Out]) ->\n\
         \x20\x20Files = [{\"a.txt\", <<\"alpha\\n\">>}, {\"d/b.bin\", <<0,1,2,3,255,254,200,100>>}],\n\
         \x20\x20{ok, _} = zip:create(Out, Files).\n",
    )
    .expect("write make.escript");
    std::fs::write(
        &read,
        "#!/usr/bin/env escript\n\
         main([In]) ->\n\
         \x20\x20{ok, Got} = zip:unzip(In, [memory]),\n\
         \x20\x20Names = [N || {zip_file,N,_,_,_,_} <- element(2, zip:table(In))],\n\
         \x20\x20io:format(\"~p ~p~n\", [lists:sort(Got), Names]).\n",
    )
    .expect("write read.escript");

    let otp_zip = dir.join("otp.zip");
    let dream_zip = dir.join("dream.zip");
    run_otp(&otp_root, &make, &[otp_zip.to_str().unwrap()]);
    run_dream(&otp_root, &make, &[dream_zip.to_str().unwrap()]);

    let expect = reader_stdout(
        "OTP reading OTP",
        run_otp(&otp_root, &read, &[otp_zip.to_str().unwrap()]),
    );
    let dream_reads_otp = reader_stdout(
        "DREAM reading OTP",
        run_dream(&otp_root, &read, &[otp_zip.to_str().unwrap()]),
    );
    let otp_reads_dream = reader_stdout(
        "OTP reading DREAM",
        run_otp(&otp_root, &read, &[dream_zip.to_str().unwrap()]),
    );
    let dream_reads_dream = reader_stdout(
        "DREAM reading DREAM",
        run_dream(&otp_root, &read, &[dream_zip.to_str().unwrap()]),
    );

    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(dream_reads_otp, expect, "DREAM mis-read an OTP-made zip");
    assert_eq!(otp_reads_dream, expect, "OTP mis-read a DREAM-made zip");
    assert_eq!(dream_reads_dream, expect, "DREAM mis-read its own zip");
}

// ---------------------------------------------------------------------------
// erl_tar:init/3 -- callback-based open handle
// ---------------------------------------------------------------------------

/// `erl_tar:init/3` read mode using a `ram_file` fd as the stateful handle.
///
/// The OTP SFTP client (`ssh_sftp:open_tar/3`) uses this API to layer tar
/// over arbitrary I/O backends. The callback protocol is:
///   `Fun(read2, {Fd, Len}) -> {ok, Bin} | eof`
///   `Fun(position, {Fd, Pos}) -> {ok, AbsPos}`
///   `Fun(close, Fd) -> ok`
/// The probe drives `erl_tar:init/3` with those callbacks over a `ram_file`
/// fd and pins the plain and verbose tables both engines read back; internal
/// handle threading and copy behavior are not observable from this script.
#[test]
fn erl_tar_init3_read_mode_via_ram_file() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "tar_init3_read.escript",
        "main(_) ->\n\
         \x20\x20Opts = [{mtime,1600000000},{uid,3},{gid,7}],\n\
         \x20\x20{ok,T} = erl_tar:open(\"t3_src.tar\", [write]),\n\
         \x20\x20ok = erl_tar:add(T, <<\"alpha\\n\">>, \"a.txt\", Opts),\n\
         \x20\x20ok = erl_tar:add(T, <<\"beta\\n\">>, \"sub/b.txt\", Opts),\n\
         \x20\x20ok = erl_tar:close(T),\n\
         \x20\x20{ok, Bin} = file:read_file(\"t3_src.tar\"),\n\
         \x20\x20{ok, Fd} = file:open(Bin, [ram, binary, read]),\n\
         \x20\x20TarFun = fun\n\
         \x20\x20\x20\x20(read2, {FD, Len}) -> file:read(FD, Len);\n\
         \x20\x20\x20\x20(position, {FD, Pos}) -> file:position(FD, Pos);\n\
         \x20\x20\x20\x20(close, FD) -> file:close(FD)\n\
         \x20\x20end,\n\
         \x20\x20{ok, TH} = erl_tar:init(Fd, read, TarFun),\n\
         \x20\x20{ok, Table} = erl_tar:table(TH),\n\
         \x20\x20io:format(\"TABLE ~p~n\", [lists:sort(Table)]),\n\
         \x20\x20%% table/2 with verbose -- {Name,Type,Size,MTime,Mode,Uid,Gid}\n\
         \x20\x20{ok, Fd2} = file:open(Bin, [ram, binary, read]),\n\
         \x20\x20{ok, TH2} = erl_tar:init(Fd2, read, TarFun),\n\
         \x20\x20{ok, VTable} = erl_tar:table(TH2, [verbose]),\n\
         \x20\x20io:format(\"VTABLE ~p~n\", [[{element(1,E),element(2,E),element(3,E),element(4,E)} || E <- VTable]]).\n",
    );
}

// ---------------------------------------------------------------------------
// escript:create/extract -- archive section round-trip
// ---------------------------------------------------------------------------

/// `escript:create/2` + `escript:extract/2` archive section round-trip.
///
/// An escript with an embedded ZIP archive (`{archive, Files, []}`) must
/// round-trip through `escript:extract/2`: the extracted `archive` section
/// must be a binary that `zip:extract/2` decodes to the original files.
/// This is the mechanism `erl_prim_loader:set_primary_archive/4` uses for
/// escript archive execution.
#[test]
fn escript_create_extract_archive_section_round_trips() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "escript_arch.escript",
        "main(_) ->\n\
         \x20\x20BeamFake = <<\"fake beam bytes\">>,\n\
         \x20\x20Archive = [{\"mod.beam\", BeamFake}, {\"lib/helper.beam\", <<\"helper\">>}],\n\
         \x20\x20ok = escript:create(\"arch_rt.escript\",\n\
         \x20\x20\x20\x20[shebang, {archive, Archive, []}]),\n\
         \x20\x20{ok, Secs} = escript:extract(\"arch_rt.escript\", []),\n\
         \x20\x20io:format(\"sections: ~p~n\", [[element(1,S) || S <- Secs]]),\n\
         \x20\x20{archive, ArchBin} = lists:keyfind(archive, 1, Secs),\n\
         \x20\x20{ok, Files} = zip:extract(ArchBin, [memory]),\n\
         \x20\x20io:format(\"files: ~p~n\", [lists:sort(Files)]),\n\
         \x20\x20%% source section round-trip too\n\
         \x20\x20Body = <<\"main(_) -> ok.\\n\">>,\n\
         \x20\x20ok = escript:create(\"src_rt.escript\",\n\
         \x20\x20\x20\x20[shebang, {source, Body}]),\n\
         \x20\x20{ok, Secs2} = escript:extract(\"src_rt.escript\", []),\n\
         \x20\x20{source, SrcBin} = lists:keyfind(source, 1, Secs2),\n\
         \x20\x20io:format(\"source_match: ~p~n\", [SrcBin =:= Body]).\n",
    );
}

// ---------------------------------------------------------------------------
// zlib:set_controlling_process/2
// ---------------------------------------------------------------------------

/// `zlib:set_controlling_process/2` returns `ok` for a valid zlib stream + pid,
/// and raises `error:badarg` for a non-pid second argument.
///
/// The preloaded BEAM wrapper calls the selected private
/// `zlib:set_controller_nif/2` leaf. The second leg checks transfer between
/// live processes and argument validation before the owner check.
#[test]
fn zlib_set_controlling_process_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "zlib_set_ctrl.escript",
        "main(_) ->\n\
         \x20\x20Z = zlib:open(),\n\
         \x20\x20ok = zlib:deflateInit(Z),\n\
         \x20\x20ok = zlib:set_controlling_process(Z, self()),\n\
         \x20\x20io:format(\"set_ctrl_open: ok~n\"),\n\
         \x20\x20try zlib:set_controlling_process(Z, not_a_pid) of\n\
         \x20\x20\x20\x20_ -> io:format(\"bad_arg: WRONG~n\")\n\
         \x20\x20catch\n\
         \x20\x20\x20\x20error:badarg -> io:format(\"bad_arg: ok~n\")\n\
         \x20\x20end,\n\
         \x20\x20ok = zlib:deflateEnd(Z),\n\
         \x20\x20ok = zlib:close(Z),\n\
         \x20\x20ok = zlib:set_controlling_process(Z, self()),\n\
         \x20\x20io:format(\"set_ctrl_closed: ok~n\").\n",
    );
    assert_escript_matches(
        &otp_root,
        "zlib_ctrl_transfer.escript",
        r#"main(_) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z),
    Parent = self(),
    Result = fun(F) ->
        try F() of Value -> Value catch error:Reason -> {error, Reason} end
    end,
    Child = spawn(fun() ->
        Nonowner = Result(fun() -> zlib:deflate(Z, <<"x">>, finish) end),
        NonownerTransfer = Result(fun() -> zlib:set_controlling_process(Z, self()) end),
        BadPid = Result(fun() -> zlib:set_controlling_process(Z, bad_pid) end),
        Parent ! {before, Nonowner, NonownerTransfer, BadPid},
        receive
            transferred ->
                Output = zlib:deflate(Z, <<"x">>, finish),
                End = zlib:deflateEnd(Z),
                Close = zlib:close(Z),
                Parent ! {after_transfer, is_list(Output), End, Close}
        end
    end),
    receive
        {before, A, B, C} -> io:format("before: ~p~n", [{A, B, C}])
    after 2000 -> exit(timeout_before)
    end,
    ok = zlib:set_controlling_process(Z, Child),
    OldOwner = Result(fun() -> zlib:deflateEnd(Z) end),
    io:format("old_owner: ~p~n", [OldOwner]),
    Child ! transferred,
    receive
        {after_transfer, D, E, F} ->
            io:format("new_owner: ~p~n", [{D, E, F}])
    after 2000 -> exit(timeout_after)
    end.
"#,
    );
}

// ---------------------------------------------------------------------------
// zip:list_dir/1,2 and zip:zip_list_dir/1 -- complete the zip API coverage
// ---------------------------------------------------------------------------

/// `zip:list_dir/1,2` and `zip:zip_list_dir/1` (the handle-based alias)
/// return a `[zip_comment | zip_file]` list. The record shapes must match OTP:
/// `{zip_file, Name, #file_info{...}, Comment, Offset, CompSize}` and
/// `{zip_comment, Comment}`. This test normalises away the live mtime field
/// (set to DOS time of the local clock) and asserts stable fields only.
#[test]
fn zip_list_dir_and_zip_list_dir_shape_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "zip_listdir.escript",
        "-include_lib(\"kernel/include/file.hrl\").\n\
         main(_) ->\n\
         \x20\x20Files = [{\"a.txt\", <<\"hello\">>}, {\"d/b.bin\", <<0,1,2>>}],\n\
         \x20\x20{ok, {_, Zip}} = zip:create(\"l.zip\", Files, [memory]),\n\
         \x20\x20{ok, L1} = zip:list_dir(Zip),\n\
         \x20\x20Norm = fun(E) ->\n\
         \x20\x20\x20\x20case E of\n\
         \x20\x20\x20\x20\x20\x20{zip_comment, C} -> {zip_comment, C};\n\
         \x20\x20\x20\x20\x20\x20{zip_file, N, FI, Cmt, Off, CS} ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{zip_file, N, FI#file_info.size, Cmt, Off, CS}\n\
         \x20\x20\x20\x20end\n\
         \x20\x20end,\n\
         \x20\x20io:format(\"list_dir_1: ~p~n\", [[Norm(E) || E <- L1]]),\n\
         \x20\x20{ok, L2} = zip:list_dir(Zip, []),\n\
         \x20\x20io:format(\"list_dir_2: ~p~n\", [[Norm(E) || E <- L2]]),\n\
         \x20\x20{ok, H} = zip:zip_open(Zip, [memory]),\n\
         \x20\x20{ok, L3} = zip:zip_list_dir(H),\n\
         \x20\x20io:format(\"zip_list_dir_1: ~p~n\", [[Norm(E) || E <- L3]]),\n\
         \x20\x20ok = zip:zip_close(H).\n",
    );
}
