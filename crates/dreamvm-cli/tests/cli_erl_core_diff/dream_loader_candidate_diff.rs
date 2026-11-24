//! Pinned OTP differential for selected `erl_prim_loader:get_file/1` search
//! and uncommon-error reporting. The committed fixture invokes real BEAM
//! call_ext sites; both machines read the same two on-disk candidates.

#[allow(unused_imports)]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    let otp = support::canonical_otp().expect("pinned OTP installation");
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
    let otp = support::canonical_otp().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let scratch = tempfile::tempdir().expect("on-disk loader scratch");
    std::fs::write(
        scratch.path().join("compressed_loader.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("compressed_loader"),
    )
    .expect("write original compiler gzip bytes");
    let original = dreamvm_test_support::fixtures::fixture_bytes("compressed_loader");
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

// Mutate only chunk structure around committed compiler output. The original
// instruction stream and tables remain real BEAM input to both executors.
fn fixture_chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    assert_eq!(&bytes[..4], b"FOR1");
    let mut position = 12;
    let mut chunks = Vec::new();
    while position < bytes.len() {
        let id = bytes[position..position + 4]
            .try_into()
            .expect("fixture chunk id");
        let size = u32::from_be_bytes(
            bytes[position + 4..position + 8]
                .try_into()
                .expect("fixture size"),
        ) as usize;
        let payload = bytes[position + 8..position + 8 + size].to_vec();
        chunks.push((id, payload));
        position += 8 + size.next_multiple_of(4);
    }
    chunks
}

fn fixture_form(chunks: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut bytes = b"FOR1\0\0\0\0BEAM".to_vec();
    for (id, payload) in chunks {
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(
            &u32::try_from(payload.len())
                .expect("fixture payload size")
                .to_be_bytes(),
        );
        bytes.extend_from_slice(payload);
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
    }
    let size = u32::try_from(bytes.len() - 8).expect("fixture FORM size");
    bytes[4..8].copy_from_slice(&size.to_be_bytes());
    bytes
}

#[test]
fn executable_chunk_admission_matches_pinned_otp() {
    let otp = support::canonical_otp().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let scratch = tempfile::tempdir().expect("on-disk executable admission scratch");
    let original = fixture_chunks(dreamvm_test_support::fixtures::fixture_bytes("factorial"));
    let mut cases = Vec::new();
    for (name, payload) in [
        ("compile_atom", b"\x83\x77\x0eaudit_metadata".as_slice()),
        (
            "compile_nonstring_source",
            b"\x83\x6c\0\0\0\x01\x68\x02\x77\x06source\x61\x2a\x6a".as_slice(),
        ),
    ] {
        let mut chunks = original.clone();
        chunks
            .iter_mut()
            .find(|(id, _)| id == b"CInf")
            .expect("compiler CInf")
            .1 = payload.to_vec();
        cases.push((name.to_string(), chunks, true));
    }
    let mut chunks = original.clone();
    chunks.push((*b"CInf", b"\x83\x77\x0eaudit_metadata".to_vec()));
    cases.push(("final_compile".into(), chunks, true));
    for id in [*b"Code", *b"AtU8"] {
        let mut chunks = original.clone();
        let selected = chunks
            .iter_mut()
            .find(|(chunk, _)| *chunk == id)
            .expect("compiler sibling table");
        let last = std::mem::replace(&mut selected.1, vec![0]);
        chunks.push((id, last));
        cases.push((
            format!("final_{}", std::str::from_utf8(&id).expect("chunk name")),
            chunks,
            true,
        ));
    }
    let mut chunks = original.clone();
    // ERTS hashes only the selected modern atom table. The obsolete table is
    // ignored entirely when AtU8 exists, including for runtime module MD5.
    chunks.push((*b"Atom", b"ignored obsolete atom payload".to_vec()));
    cases.push(("modern_atoms_override_obsolete".into(), chunks, true));
    let mut chunks = original.clone();
    let code = &mut chunks
        .iter_mut()
        .find(|(id, _)| id == b"Code")
        .expect("compiler Code")
        .1;
    code[..4].copy_from_slice(&20_u32.to_be_bytes());
    code.splice(20..20, [0; 4]);
    cases.push(("extended_header".into(), chunks, true));
    let chunks = original
        .iter()
        .filter(|(id, _)| id != b"StrT")
        .cloned()
        .collect();
    cases.push(("unused_strings_absent".into(), chunks, true));
    for id in [
        *b"CInf", *b"Attr", *b"Line", *b"LocT", *b"FunT", *b"LitT", *b"Recs", *b"Type",
    ] {
        let mut chunks = original.clone();
        chunks.retain(|(chunk, _)| *chunk != id);
        chunks.push((id, Vec::new()));
        cases.push((
            format!("empty_{}", std::str::from_utf8(&id).expect("chunk name")),
            chunks,
            true,
        ));
    }
    for version in [2_u32, 5] {
        let mut chunks = original.clone();
        chunks.retain(|(id, _)| id != b"Type");
        chunks.push((*b"Type", version.to_be_bytes().to_vec()));
        cases.push((format!("ignored_type_{version}"), chunks, true));
    }
    for (name, id, payload) in [
        ("malformed_compile", *b"CInf", vec![131]),
        ("malformed_line", *b"Line", vec![0; 4]),
        ("short_header", *b"Code", vec![0; 12]),
    ] {
        let mut chunks = original.clone();
        chunks.retain(|(chunk, _)| *chunk != id);
        chunks.push((id, payload));
        cases.push((name.into(), chunks, false));
    }
    let names: Vec<_> = cases
        .iter()
        .map(|(name, chunks, _)| {
            std::fs::write(
                scratch.path().join(format!("{name}.beam")),
                fixture_form(chunks),
            )
            .expect("write real fixture mutation");
            format!("\"{name}\"")
        })
        .collect();
    let eval = format!(
        r#"
        lists:foreach(fun(Name) ->
            {{ok,B}}=file:read_file(Name++".beam"),
            Result=case code:load_binary(factorial,Name++".beam",B) of
                {{module,factorial}} ->
                    Location=try factorial:fact(-1) of _ -> unexpected
                        catch error:function_clause:Stack ->
                            {{factorial,fact,_,Info}}=hd(Stack),
                            proplists:get_value(file,Info)
                        end,
                    R={{factorial:fact(5),factorial:module_info(compile),factorial:module_info(md5),Location,code:module_md5(B)}},
                    code:purge(factorial), code:delete(factorial), R;
                {{error,badfile}} -> badfile
            end,
            io:format("CASE|~s|~s~n",[Name,binary:encode_hex(term_to_binary(Result))])
        end,[{}]),halt().
    "#,
        names.join(",")
    );
    let paths = [scratch.path().to_path_buf(), scratch.path().to_path_buf()];
    let expected = run(
        &otp.executable("erl").expect("pinned erl"),
        false,
        otp.root(),
        scratch.path(),
        scratch.path(),
        &paths,
        &eval,
    );
    let actual = run(
        &PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")),
        true,
        otp.root(),
        scratch.path(),
        scratch.path(),
        &paths,
        &eval,
    );
    for (name, _, succeeds) in &cases {
        let marker = format!("CASE|{name}|");
        let expected_case = etf_line(&expected, &marker);
        if *succeeds {
            assert!(
                matches!(&expected_case, erly_etf::Term::Tuple(fields) if matches!(fields.first(), Some(erly_etf::Term::SmallInteger(120)))),
                "OTP rejected {name}: {expected_case:?}"
            );
            let erly_etf::Term::Tuple(fields) = &expected_case else {
                unreachable!()
            };
            let location = fields.get(3).expect("runtime source location observation");
            assert_eq!(
                fields.get(2),
                fields.get(4),
                "loaded and queried OTP MD5 differ for {name}"
            );
            if name == "empty_Line" {
                assert!(
                    matches!(location, erly_etf::Term::Atom(atom) if atom.as_str() == "undefined")
                );
            } else {
                assert_eq!(
                    erly_etf::decode_string(location).expect("runtime default source file"),
                    "factorial.erl"
                );
            }
        } else {
            assert!(
                matches!(&expected_case, erly_etf::Term::Atom(atom) if atom.as_str() == "badfile"),
                "OTP admitted {name}: {expected_case:?}"
            );
        }
    }
    for (name, _, _) in cases {
        let marker = format!("CASE|{name}|");
        let expected_case = etf_line(&expected, &marker);
        assert_eq!(
            etf_line(&actual, &marker),
            expected_case,
            "executable admission differs for {name}\nDREAM:\n{actual}\nOTP:\n{expected}"
        );
    }
}

#[test]
fn module_digest_query_matches_otp_structural_validation() {
    let otp = support::canonical_otp().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let scratch = tempfile::tempdir().expect("on-disk module digest scratch");
    let original = fixture_chunks(dreamvm_test_support::fixtures::fixture_bytes("factorial"));
    let replace = |id, payload| {
        let mut chunks = original.clone();
        chunks.retain(|(chunk, _)| *chunk != id);
        chunks.push((id, payload));
        fixture_form(&chunks)
    };
    let mut inputs = vec![("baseline", fixture_form(&original), true, true)];
    for (name, id) in [
        ("zero_import_atom", *b"ImpT"),
        ("zero_export_atom", *b"ExpT"),
    ] {
        let mut payload = original
            .iter()
            .find(|(chunk, _)| *chunk == id)
            .expect("compiler index table")
            .1
            .clone();
        payload[4..8].copy_from_slice(&0_u32.to_be_bytes());
        inputs.push((name, replace(id, payload), true, true));
    }
    for (name, id, offset) in [
        ("wide_import_arity", *b"ImpT", 12),
        ("wide_export_arity", *b"ExpT", 8),
    ] {
        let mut payload = original
            .iter()
            .find(|(chunk, _)| *chunk == id)
            .expect("compiler index table")
            .1
            .clone();
        payload[offset..offset + 4].copy_from_slice(&256_u32.to_be_bytes());
        inputs.push((name, replace(id, payload), false, false));
    }
    let mut lambda = 1_u32.to_be_bytes().to_vec();
    for value in [0_u32, 0, 1, 0, 0, 0] {
        lambda.extend_from_slice(&value.to_be_bytes());
    }
    inputs.push((
        "zero_lambda_atom",
        replace(*b"FunT", lambda.clone()),
        true,
        true,
    ));
    lambda[..4].copy_from_slice(&0_u32.to_be_bytes());
    inputs.push((
        "unused_complete_lambda_tail",
        replace(*b"FunT", lambda),
        true,
        true,
    ));
    for (name, label) in [
        ("zero_lambda_label", 0_u32),
        ("wide_lambda_label", 1_000_000),
    ] {
        let mut payload = 1_u32.to_be_bytes().to_vec();
        for value in [0_u32, 0, label, 0, 0, 0] {
            payload.extend_from_slice(&value.to_be_bytes());
        }
        inputs.push((name, replace(*b"FunT", payload), false, false));
    }
    // beamfile_read validates structural tables, but Code instructions and raw
    // metadata ETF are checked only by later executable-loading phases.
    inputs.push((
        "malformed_compile",
        replace(*b"CInf", vec![131]),
        true,
        true,
    ));
    let mut code = original
        .iter()
        .find(|(id, _)| id == b"Code")
        .expect("compiler Code")
        .1
        .clone();
    code[20] = 0;
    inputs.push(("unknown_instruction", replace(*b"Code", code), true, true));
    for (name, id) in [
        ("bad_imports", *b"ImpT"),
        ("bad_exports", *b"ExpT"),
        ("bad_literals", *b"LitT"),
        ("bad_lambdas", *b"FunT"),
        ("bad_records", *b"Recs"),
    ] {
        inputs.push((name, replace(id, vec![0; 3]), false, false));
    }
    inputs.push(("bad_line", replace(*b"Line", vec![0; 4]), false, false));
    inputs.push((
        "bad_type",
        replace(*b"Type", 4_u32.to_be_bytes().to_vec()),
        false,
        false,
    ));
    inputs.push((
        "ignored_type",
        replace(*b"Type", 5_u32.to_be_bytes().to_vec()),
        true,
        true,
    ));
    inputs.push((
        "short_code_header",
        replace(*b"Code", vec![0; 12]),
        false,
        false,
    ));
    let mut chunks = original.clone();
    chunks.retain(|(id, _)| id != b"StrT");
    inputs.push(("unused_strings_absent", fixture_form(&chunks), true, true));
    // This committed compiler output uses +beam_debug_info, whose DbgB is
    // structurally decoded by beamfile_read even for a digest-only query.
    let debug = fixture_chunks(dreamvm_test_support::fixtures::fixture_bytes(
        "debug_line_compiled",
    ));
    inputs.push(("compiler_debug", fixture_form(&debug), true, true));
    let debug_payload = debug
        .iter()
        .find(|(id, _)| id == b"DbgB")
        .expect("compiler DbgB")
        .1
        .clone();
    assert!(debug_payload.len() > 12);
    assert_eq!(&debug_payload[..4], &1_u32.to_be_bytes());
    let mut invalid_opcode = debug_payload;
    invalid_opcode[12] = 0;
    for (name, payload, succeeds) in [
        ("short_debug_version", vec![0; 3], false),
        ("short_debug_data", 1_u32.to_be_bytes().to_vec(), false),
        ("invalid_debug_opcode", invalid_opcode, false),
        (
            "unknown_debug_record",
            [1_u32, 1, 2]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .chain([4, 0, 0, 4, 0x30, 0x17, 0x20, 0x02, 0x10])
                .collect(),
            true,
        ),
        (
            "wide_debug_typed_register",
            [1_u32, 1, 2]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .chain([4, 0, 0, 4, 0x10, 0x17, 0x20, 0x11, 0x57, 0x8b, 0, 0])
                .collect(),
            true,
        ),
        (
            "empty_debug_data",
            [1_u32, 0, 0]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .collect(),
            true,
        ),
        ("ignored_debug_version", 2_u32.to_be_bytes().to_vec(), true),
    ] {
        let mut chunks = debug.clone();
        chunks.retain(|(id, _)| id != b"DbgB");
        chunks.push((*b"DbgB", payload));
        inputs.push((name, fixture_form(&chunks), succeeds, succeeds));
    }
    let compressed = dreamvm_test_support::fixtures::fixture_bytes("compressed_loader").to_vec();
    inputs.push(("compiler_gzip", compressed.clone(), true, false));
    let mut corrupt = compressed;
    let crc = corrupt.len() - 8;
    corrupt[crc] ^= 1;
    inputs.push(("corrupt_gzip", corrupt, false, false));
    let names: Vec<_> = inputs
        .iter()
        .map(|(name, bytes, _, _)| {
            std::fs::write(scratch.path().join(format!("{name}.beam")), bytes)
                .expect("write query fixture");
            format!("\"{name}\"")
        })
        .collect();
    let eval = format!(
        r#"
        lists:foreach(fun(Name) ->
            {{ok,B}}=file:read_file(Name++".beam"),
            R={{code:module_md5(B),erts_internal:beamfile_module_md5(B)}},
            io:format("MD5|~s|~s~n",[Name,binary:encode_hex(term_to_binary(R))])
        end,[{}]),
        {{ok,Debug}}=file:read_file("compiler_debug.beam"),
        {{module,debug_line_target}}=code:load_binary(debug_line_target,"compiler_debug.beam",Debug),
        {{even,4}}=debug_line_target:classify(4),
        DebugMd5=debug_line_target:module_info(md5),
        lists:foreach(fun(Name) ->
            {{ok,Bad}}=file:read_file(Name++".beam"),
            {{error,badfile}}=code:load_binary(debug_line_target,Name++".beam",Bad),
            {{even,4}}=debug_line_target:classify(4),
            DebugMd5=debug_line_target:module_info(md5)
        end,["short_debug_version","short_debug_data","invalid_debug_opcode"]),
        io:format("DEBUG|executed_and_rejected_preserves_module~n"),halt().
    "#,
        names.join(",")
    );
    let paths = [scratch.path().to_path_buf(), scratch.path().to_path_buf()];
    let expected = run(
        &otp.executable("erl").expect("pinned erl"),
        false,
        otp.root(),
        scratch.path(),
        scratch.path(),
        &paths,
        &eval,
    );
    let actual = run(
        &PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")),
        true,
        otp.root(),
        scratch.path(),
        scratch.path(),
        &paths,
        &eval,
    );
    for output in [&expected, &actual] {
        assert!(
            output
                .lines()
                .any(|line| line == "DEBUG|executed_and_rejected_preserves_module"),
            "{output}"
        );
    }
    for (name, _, wrapper, raw) in &inputs {
        let result = etf_line(&expected, &format!("MD5|{name}|"));
        let erly_etf::Term::Tuple(fields) = &result else {
            panic!("OTP query tuple")
        };
        for (value, succeeds) in fields.iter().zip([*wrapper, *raw]) {
            if succeeds {
                assert!(
                    matches!(value, erly_etf::Term::Binary(bytes) if bytes.len() == 16),
                    "OTP query refused {name}: {value:?}"
                );
            } else {
                assert!(
                    matches!(value, erly_etf::Term::Atom(atom) if atom.as_str() == "undefined"),
                    "OTP query admitted {name}: {value:?}"
                );
            }
        }
    }
    for (name, _, _, _) in inputs {
        let marker = format!("MD5|{name}|");
        assert_eq!(
            etf_line(&actual, &marker),
            etf_line(&expected, &marker),
            "module digest query differs for {name}\nDREAM:\n{actual}\nOTP:\n{expected}"
        );
    }
}

#[test]
fn local_native_record_creation_requires_its_definition_before_loading() {
    let otp = support::canonical_otp().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let scratch = tempfile::tempdir().expect("on-disk record loader scratch");
    let original = dreamvm_test_support::fixtures::fixture_bytes("native_records");
    let parsed = erly_beam_format::ParsedBeam::parse(original).expect("valid BEAM container");
    let atoms = dreamvm_core_word::AtomTable::with_bootstrap();
    let module = dreamvm_core_code::beam_loader::load_beam_module(original, &atoms)
        .expect("valid record definitions");
    let first_name = atoms
        .resolve(module.record_defs[0].name_atom)
        .expect("first record name");
    let mod_name = atoms.resolve(module.name_atom).expect("module name");
    let atom_operand = |name: &str| {
        let index = parsed
            .atoms()
            .iter()
            .position(|atom| atom.as_str() == name)
            .unwrap()
            + 1;
        assert!(index < 2048);
        if index < 16 {
            vec![((index as u8) << 4) | 2]
        } else {
            vec![(((index >> 8) as u8) << 5) | 10, index as u8]
        }
    };
    let old_name = atom_operand(&first_name);
    let new_name = atom_operand(&mod_name);
    let chunks = fixture_chunks(original);
    std::fs::write(scratch.path().join("original.beam"), original).unwrap();
    for name in ["missing", "empty", "unrelated"] {
        let mut changed = chunks.clone();
        if name == "missing" {
            changed.retain(|(id, _)| id != b"Recs");
        } else {
            let data = &mut changed.iter_mut().find(|(id, _)| id == b"Recs").unwrap().1;
            if name == "empty" {
                data.clear();
            } else {
                // The real Recs payload starts with its header and call_last
                // opcode. Replace only the first definition's name operand.
                assert_eq!(data[12], 5);
                assert!(data[13..].starts_with(&old_name));
                data.splice(13..13 + old_name.len(), new_name.iter().copied());
            }
        }
        std::fs::write(
            scratch.path().join(format!("{name}.beam")),
            fixture_form(&changed),
        )
        .unwrap();
    }
    let eval = r#"
        {ok,Good}=file:read_file("original.beam"),
        {module,native_records}=code:load_binary(native_records,"original.beam",Good),
        {3,4}=native_records:mk_get(3,4), Old=native_records:module_info(md5),
        lists:foreach(fun(Name) ->
            {ok,Bad}=file:read_file(Name++".beam"),
            true=is_binary(code:module_md5(Bad)),
            {error,badfile}=code:load_binary(native_records,Name++".beam",Bad),
            {3,4}=native_records:mk_get(3,4), Old=native_records:module_info(md5)
        end,["missing","empty","unrelated"]),
        io:format("RECS|refused_preserves_module~n"),halt().
    "#;
    let paths = [scratch.path().to_path_buf(), scratch.path().to_path_buf()];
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
                .any(|line| line == "RECS|refused_preserves_module"),
            "{output}"
        );
    }
}
