//! Pinned OTP differential for selected `erl_prim_loader:get_file/1` search
//! and uncommon-error reporting. The committed fixture invokes real BEAM
//! call_ext sites; both machines read the same two on-disk candidates.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const FIXTURE: &str = "loader_candidate_oracle";
// OTP's internal flatmap atom-key order uses node-local atom indices
// (erts_cmp_flatmap_keys in erl_utils.h). Compare every logger metadata entry
// in name order, as the map-semantics differential does, while retaining the
// exact candidate, report, identity checks, error, and terminal results.
const EVAL: &str = "{File,{Error,{Label,Report,Pid,GL,Time,Meta}},Absent}=loader_candidate_oracle:run(),\
                   R={File,{Error,{Label,Report,Pid,GL,Time,lists:sort(maps:to_list(Meta))}},Absent},\
                   io:format(\"RESULT|~s~n\",[binary:encode_hex(term_to_binary(R))]),\
                   P=loader_candidate_oracle:port_logger(),\
                   io:format(\"PORT|~s~n\",[binary:encode_hex(term_to_binary(P))]),\
                   halt().";

fn run(
    binary: &Path,
    dream: bool,
    otp_root: &Path,
    fixture_dir: &Path,
    cwd: &Path,
    candidates: &[PathBuf; 2],
    eval: &str,
) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(&candidates[0])
        .arg("-pa")
        .arg(&candidates[1])
        .arg("-pz")
        .arg(fixture_dir)
        .args(["-eval", eval])
        .current_dir(cwd)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn loader oracle");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().expect("poll loader oracle") {
            let output = child.wait_with_output().expect("collect loader oracle");
            assert!(
                status.success(),
                "loader oracle failed: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return String::from_utf8(output.stdout).expect("loader oracle stdout is UTF-8");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .expect("reap timed-out loader oracle");
            panic!(
                "loader oracle exceeded 15 seconds: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn etf_line(output: &str, marker: &str) -> erly_etf::Term {
    let hex = output
        .lines()
        .find_map(|line| line.strip_prefix(marker))
        .unwrap_or_else(|| panic!("missing {marker} in {output}"));
    assert!(hex.len().is_multiple_of(2));
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("ETF hex byte"))
        .collect();
    erly_etf::decode_with_prefix(&bytes).expect("decode loader ETF")
}

fn fallback_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            *line == "{erl_prim_loader,file_error}" || line.starts_with("\"File operation error: ")
        })
        .collect()
}

#[test]
fn loader_candidate_and_logger_terminals_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");

    let fixture_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    assert!(fixture_dir.join(format!("{FIXTURE}.beam")).is_file());
    let target_scratch = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .expect("workspace test scratch must use on-disk TMPDIR");
    let scratch = tempfile::Builder::new()
        .prefix("dreamvm-loader-candidates-")
        .tempdir_in(target_scratch)
        .expect("create loader candidate directory");
    for (dir, payload) in [("candidate_a", b"A"), ("candidate_b", b"B")] {
        let path = scratch.path().join(dir);
        std::fs::create_dir(&path).expect("create loader path");
        std::fs::write(path.join("payload.bin"), payload).expect("write candidate payload");
    }

    let a = scratch.path().join("candidate_a");
    let b = scratch.path().join("candidate_b");
    let mut oracle_results = Vec::new();
    for candidates in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
        let expected = run(
            &otp.executable("erl").expect("pinned erl"),
            false,
            otp.root(),
            &fixture_dir,
            scratch.path(),
            &candidates,
            EVAL,
        );
        let actual = run(
            &PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")),
            true,
            otp.root(),
            &fixture_dir,
            scratch.path(),
            &candidates,
            EVAL,
        );
        for marker in ["RESULT|", "PORT|"] {
            assert_eq!(
                etf_line(&actual, marker),
                etf_line(&expected, marker),
                "{marker} diverged from OTP\nDREAM:\n{actual}\nOTP:\n{expected}"
            );
        }
        let port_result = etf_line(&expected, "PORT|");
        let erly_etf::Term::Tuple(port_parts) = &port_result else {
            panic!("OTP port logger oracle returned no tuple: {port_result:?}");
        };
        assert!(
            matches!(port_parts.as_slice(),
                [erly_etf::Term::Atom(result), erly_etf::Term::Atom(signal), erly_etf::Term::Atom(alive)]
                if result.as_str() == "error" && signal.as_str() == "badsig" && alive.as_str() == "true"),
            "OTP port logger contract changed: {port_result:?}"
        );
        let fallback = fallback_lines(&expected);
        assert_eq!(fallback.len(), 2, "OTP fallback shape changed: {expected}");
        assert_eq!(
            fallback_lines(&actual),
            fallback,
            "absent-logger display diverged\nDREAM:\n{actual}\nOTP:\n{expected}"
        );
        oracle_results.push(etf_line(&expected, "RESULT|"));
    }
    assert_ne!(
        oracle_results[0], oracle_results[1],
        "reversing the loader paths must change the first winner"
    );
}

#[test]
fn compiler_compressed_binary_and_file_execute_on_both_runtimes() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let scratch = tempfile::tempdir().expect("on-disk loader scratch");
    std::fs::write(
        scratch.path().join("compressed_loader.beam"),
        dreamvm_test_fixtures::fixture_bytes("compressed_loader"),
    )
    .expect("write original compiler gzip bytes");
    let original = dreamvm_test_fixtures::fixture_bytes("compressed_loader");
    let mut bad_crc = original.to_vec();
    bad_crc[original.len() - 8] ^= 1;
    let mut bad_later_member = original.to_vec();
    bad_later_member.extend_from_slice(&bad_crc);
    let mut raw_suffix = original.to_vec();
    raw_suffix.extend_from_slice(b"not gzip");
    for (name, bytes) in [
        ("bad_crc", bad_crc),
        ("truncated_trailer", original[..original.len() - 1].to_vec()),
        ("bad_later_member", bad_later_member),
        ("raw_suffix", raw_suffix),
    ] {
        let directory = scratch.path().join(name);
        std::fs::create_dir(&directory).expect("create rejected gzip candidate directory");
        std::fs::write(directory.join("compressed_loader.beam"), bytes)
            .expect("write rejected gzip candidate");
    }
    let paths = [scratch.path().to_path_buf(), scratch.path().to_path_buf()];
    let eval = r#"
        {ok,B}=file:read_file("compressed_loader.beam"),
        {module,compressed_loader}=code:load_binary(compressed_loader,"compressed_loader.beam",B),
        120=compressed_loader:run(),
        code:purge(compressed_loader), code:delete(compressed_loader),
        {module,compressed_loader}=code:load_abs("compressed_loader"),
        120=compressed_loader:run(),
        Old=compressed_loader:module_info(md5),
        lists:foreach(fun(Name) ->
            File=Name++"/compressed_loader.beam", {ok,Bad}=file:read_file(File),
            {error,badfile}=code:load_binary(compressed_loader,File,Bad),
            120=compressed_loader:run(), Old=compressed_loader:module_info(md5),
            {error,badfile}=code:load_abs(Name++"/compressed_loader"),
            120=compressed_loader:run(), Old=compressed_loader:module_info(md5)
        end,["bad_crc","truncated_trailer","bad_later_member","raw_suffix"]),
        io:format("COMPRESSED|120,120,rejected_preserves_module~n"),halt().
    "#;
    for (binary, dream) in [
        (otp.executable("erl").expect("pinned erl"), false),
        (PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")), true),
    ] {
        let output = run(
            &binary,
            dream,
            otp.root(),
            scratch.path(),
            scratch.path(),
            &paths,
            eval,
        );
        assert!(
            output
                .lines()
                .any(|line| line == "COMPRESSED|120,120,rejected_preserves_module"),
            "{output}"
        );
    }
}
