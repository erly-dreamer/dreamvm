//! Differential test for `-noshell` standard_io latin1 down-coding of `~ts`.
//!
//! Under `-noshell`, OTP's standard_io defaults to `{encoding, latin1}` and the
//! io server down-codes `~ts` output: a codepoint `C =< 255` is emitted as the
//! raw latin1 byte `C`; `C > 255` is emitted as the literal ASCII escape
//! `\x{HHHH}` (uppercase hex, no leading zeros). C BEAM source:
//! `lib/stdlib/src/io.erl` converts `~ts` to a UTF-8 binary before the io
//! server, and the latin1 io server applies the down-code.
//!
//! The bug this guards: `dreamvm erl` hardcoded `args.shell = true`, which started
//! the interactive UTF-8 `user_drv` instead of the headless latin1
//! `dreamvm_user_io` server, so `~ts` printed UTF-8 (`[233]` -> `c3 a9`) where C
//! BEAM down-codes to latin1 (`e9`), and `[8364]` -> `e2 82 ac` where C BEAM
//! emits the 8-byte escape `\x{20AC}`.
//!
//! These tests capture RAW BYTES (not lossy UTF-8) and assert DREAM's stdout
//! bytes equal OTP-29's on the same `-noshell -eval` invocation. Skips when the
//! mise-pinned OTP is not installed (CI without `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `erl` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Raw stdout bytes of OTP `erl -noshell -eval <expr>`.
fn run_otp_noshell_eval(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .expect("spawn OTP erl");
    out.stdout
}

/// Raw stdout bytes of `dreamvm erl -noshell -eval <expr>`.
fn run_dream_noshell_eval(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(dream_bin())
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm erl");
    out.stdout
}

/// `~ts` with a latin1-range codepoint (233 = e-acute) down-codes to the bare
/// latin1 byte `0xE9` under `-noshell`, NOT the UTF-8 sequence `c3 a9`.
#[test]
fn dream_noshell_ts_latin1_range_downcodes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_noshell_ts_latin1_range_downcodes_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let expr = "io:format(\"~ts\",[[233]]), halt(0).";
    let otp_bytes = run_otp_noshell_eval(&otp_root, expr);
    assert_eq!(
        otp_bytes,
        vec![0xE9],
        "sanity: OTP -noshell ~ts down-codes 233 to latin1 byte e9"
    );
    let dream_bytes = run_dream_noshell_eval(&otp_root, expr);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM -noshell ~ts bytes diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (must down-code latin1-range codepoints to the bare latin1 byte, not UTF-8)"
    );
}

/// Raw stdout bytes of `OTP escript <script>` for a `%%! -noshell` script.
fn run_otp_escript(otp_root: &Path, script: &Path) -> Vec<u8> {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .expect("spawn OTP escript");
    out.stdout
}

/// Raw stdout bytes of `dreamvm escript <script>`.
fn run_dream_escript(otp_root: &Path, script: &Path) -> Vec<u8> {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    out.stdout
}

/// Write a `%%! -noshell` escript that runs `Body` and `chmod +x` it.
fn write_escript(body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-escript-enc-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(
        &p,
        format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) -> {body}\n"),
    )
    .expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// `dreamvm escript` must down-code `~ts` / `~p` latin1-range output to the bare
/// latin1 byte, exactly like OTP's `escript` -- which writes `0xE9` for
/// codepoint 233, NOT the UTF-8 `c3 a9`.
///
/// ## Root cause (traced 2026-06-19)
///
/// `dreamvm erl -noshell` already down-codes correctly (the two tests above): it
/// routes stdout through the headless latin1 `dreamvm_user_io` server. But
/// `dreamvm escript` boots OTP's *interactive* `user_drv` / `group` / `prim_tty`
/// output stack instead -- the escript's `group_leader()` is a `proc_lib`-spawned
/// `group` process whose writes reach `prim_tty:write_nif/2`. OTP's
/// `prim_tty:init/1` computes `UnicodeMode` from the host locale (true under a
/// `*.UTF-8` `LANG`), so the rendered codepoint 233 is UTF-8-encoded (`c3 a9`)
/// before the syscall. C BEAM's `-noshell` escript does NOT bring that stack up:
/// it uses the non-tty latin1 standard_io server, so it writes the single byte
/// `0xE9`.
///
/// This corrects the earlier backlog hypothesis ("escript output bypasses the
/// io_server via the `dreamvm-bif-erlang` BIF intercept"): the trace shows the
/// bytes flow through `prim_tty:write_nif/2` (the OTP `user_drv`/`prim_tty`
/// stack), not a BIF short-circuit. The fix is in the escript boot's io-server
/// selection (route `-noshell` escript output to the headless latin1 server,
/// matching `dreamvm erl -noshell`), which is a `dreamvm-cli` boot-stack change
/// outside the scan/parse/eval/pp/lint lane that surfaced it.
///
/// ## Fix (2026-06-19)
///
/// The boot follow-on landed in `dreamvm-interp`'s `init:get_arguments/0`
/// builder: the synthetic `{user, ["dreamvm_user_io"]}` entry is now appended
/// AFTER the operator's command-line flags. `user_sup:check_flags/3` is a
/// last-match-wins fold and `-noshell` maps to `{user_drv, start, [#{
/// initial_shell => noshell, ...}]}`; with the synthetic `user` entry coming
/// last, `dreamvm_user_io` (the headless latin1 standard_io server) wins the
/// fold over the shell-suppressor, so the `no_dot_erlang.boot` escript path
/// registers the same latin1 server `erl -noshell` already used. The
/// interactive shell (`InitArgs::interactive_shell`) still drops the synthetic
/// entry, keeping the unicode `user_drv`/`prim_tty` REPL.
#[test]
fn dream_escript_noshell_latin1_downcodes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_noshell_latin1_downcodes_like_otp requires mise OTP 29.0.1");
        return;
    };
    // `~ts` latin1-range and `~p` latin1-detected-string both exercise the path.
    for body in [
        "io:format(\"~ts\", [[233]]), halt(0).",
        "io:format(\"~p\", [[233]]), halt(0).",
    ] {
        let script = write_escript(body);
        let otp_bytes = run_otp_escript(&otp_root, &script);
        let dream_bytes = run_dream_escript(&otp_root, &script);
        // Sanity: OTP escript emits the single latin1 byte e9 (inside the ~p
        // quotes for the second body).
        assert!(
            otp_bytes.contains(&0xE9) && !otp_bytes.windows(2).any(|w| w == [0xC3, 0xA9]),
            "sanity: OTP escript {body:?} writes latin1 e9, not UTF-8: {otp_bytes:02x?}"
        );
        assert_eq!(
            dream_bytes, otp_bytes,
            "dreamvm escript {body:?} stdout diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
             (escript -noshell must down-code latin1-range output to the bare byte, not UTF-8)"
        );
        let _ = std::fs::remove_file(&script);
    }
}

/// Raw STDERR bytes of `OTP erl -noshell -eval <expr>`.
fn run_otp_noshell_eval_stderr(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .output()
        .expect("spawn OTP erl");
    out.stderr
}

/// Raw STDERR bytes of `dreamvm erl -noshell -eval <expr>`. Filters the daemon's
/// own boot/banner diagnostics (which OTP does not emit) so only the program's
/// `standard_error` writes remain for comparison.
fn run_dream_noshell_eval_stderr(otp_root: &Path, expr: &str) -> Vec<u8> {
    let out = Command::new(dream_bin())
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(expr)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm erl");
    // Drop DREAM's own boot/banner lines (each terminated by `\n`); keep the
    // remaining bytes exactly so a program that wrote no trailing newline is
    // compared byte-for-byte against OTP. Splitting on `\n` and re-joining
    // without re-adding a terminator preserves the final-line bytes verbatim.
    let text = String::from_utf8_lossy(&out.stderr);
    let mut kept: Vec<&str> = Vec::new();
    for line in text.split_inclusive('\n') {
        let trimmed = line.strip_suffix('\n').unwrap_or(line);
        let is_banner = trimmed.starts_with("dreamvm daemon:")
            || trimmed.starts_with("note:")
            || trimmed.starts_with("DREAM ")
            || trimmed.starts_with("BEAM-compatible VM");
        if !is_banner {
            kept.push(line);
        }
    }
    kept.concat().into_bytes()
}

/// A local pid rendered to `standard_error` via `io:format/3` `~p`/`~w` must
/// match C BEAM's three-field local form `<0.Id.Serial>`, never the two-field
/// `<Id.Serial>`.
///
/// ## Root cause (traced 2026-06-19)
///
/// `io:format(standard_io, ...)` and `io:format/1` short-circuit through
/// `dreamvm-bif-erlang`'s `Device::Stdout` BIF path, which renders pids
/// correctly. But `io:format(standard_error, ...)` / `io:format(user, ...)`
/// resolve (in `io.erl`) to a registered io-server pid, so the request routes
/// to the erly io-host, which rendered pids via `erly_io_lib::write` --
/// emitting only `<Id.Serial>` and dropping OTP's mandatory leading node-index
/// field (`0` for any local pid). Fixed in `erly-io-lib`'s pid render to emit
/// the full `<0.Id.Serial>` for local (creation-0) pids.
///
/// `c:pid(0,42,0)` is a deterministic, non-volatile pid, so the comparison is
/// exact -- no normalization needed.
#[test]
fn dream_noshell_pid_to_stderr_renders_three_fields_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_noshell_pid_to_stderr_renders_three_fields_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    for ctl in ["~p", "~w"] {
        let expr = format!("io:format(standard_error, \"{ctl}\", [c:pid(0,42,0)]), halt(0).");
        let otp_bytes = run_otp_noshell_eval_stderr(&otp_root, &expr);
        assert_eq!(
            otp_bytes,
            b"<0.42.0>".to_vec(),
            "sanity: OTP {ctl} renders c:pid(0,42,0) to stderr as <0.42.0>"
        );
        let dream_bytes = run_dream_noshell_eval_stderr(&otp_root, &expr);
        assert_eq!(
            dream_bytes,
            otp_bytes,
            "DREAM {ctl} pid->stderr diverged: dream={:?} otp={:?} \
             (local pid must render the three-field <0.Id.Serial> form, not <Id.Serial>)",
            String::from_utf8_lossy(&dream_bytes),
            String::from_utf8_lossy(&otp_bytes),
        );
    }
}

/// `~ts` with a codepoint above latin1 (8364 = euro sign) emits the literal
/// ASCII escape `\x{20AC}` (uppercase hex) under `-noshell`, NOT UTF-8.
#[test]
fn dream_noshell_ts_above_latin1_escapes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_noshell_ts_above_latin1_escapes_like_otp requires mise OTP 29.0.1");
        return;
    };
    let expr = "io:format(\"~ts\",[[8364]]), halt(0).";
    let otp_bytes = run_otp_noshell_eval(&otp_root, expr);
    assert_eq!(
        otp_bytes,
        b"\\x{20AC}".to_vec(),
        "sanity: OTP -noshell ~ts escapes 8364 as \\x{{20AC}}"
    );
    let dream_bytes = run_dream_noshell_eval(&otp_root, expr);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM -noshell ~ts bytes diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (codepoints > 255 must escape as \\x{{HHHH}} uppercase, not UTF-8)"
    );
}

/// `io:put_chars/3` must NOT be exported by DREAM -- OTP's `io` module exports
/// only `put_chars/1` and `put_chars/2`. The arity-3 form does not exist in
/// OTP 29 (`erlang:function_exported(io, put_chars, 3)` returns `false`); an
/// arity-3 BIF in DREAM was a silent export-surface divergence.
///
/// ## What would fail before the fix
///
/// DREAM previously registered `bif_io_put_chars_3` (module = "io", name =
/// "put_chars", arity = 3) in the BIF table via the `#[bif]` macro. The
/// `erlang:function_exported/3` BIF checks `is_builtin_by_idx`, which returns
/// `true` for any registered BIF MFA -- so `erlang:function_exported(io,
/// put_chars, 3)` returned `true` on DREAM where OTP returns `false`, and a
/// direct call `io:put_chars(standard_io, unicode, <<"hello">>)` returned `ok`
/// where OTP raises `undef`.
///
/// ## Fix (dreamvm-bif-erlang)
///
/// Remove the arity-3 BIF and its `ProcessBifEntry` registration. The
/// `io_format.rs` NOTE at the put_chars/2 body documents the intentional
/// absence. This test pins the corrected surface shape against OTP.
///
/// Differential oracle: both OTP and DREAM must print `false` for
/// `erlang:function_exported(io, put_chars, 3)`, and calling `io:put_chars/3`
/// must produce `{'EXIT',{undef,[...]}}` on both.
#[test]
fn dream_io_put_chars_3_not_exported_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_io_put_chars_3_not_exported_like_otp requires mise OTP 29.0.1");
        return;
    };
    // function_exported/3 must return false for the non-existent arity-3 form.
    let expr = "io:format(\"~p~n\", [erlang:function_exported(io, put_chars, 3)]), halt(0).";
    let otp_bytes = run_otp_noshell_eval(&otp_root, expr);
    assert_eq!(
        otp_bytes,
        b"false\n".to_vec(),
        "sanity: OTP erlang:function_exported(io, put_chars, 3) returns false"
    );
    let dream_bytes = run_dream_noshell_eval(&otp_root, expr);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM function_exported(io, put_chars, 3) diverged: dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (io:put_chars/3 must NOT be exported -- OTP exports only put_chars/1 and put_chars/2)"
    );
    // Calling io:put_chars/3 must produce undef on both. Single-line expression
    // (DREAM -eval splits on newlines; a multiline -eval is a separate bug).
    // Use catch and print the class to avoid stack-trace byte comparisons.
    let expr2 = r#"X = (catch io:put_chars(standard_io, unicode, <<"hello">>)), Class = case X of {'EXIT', {undef, _}} -> undef; _ -> unexpected end, io:format("~p~n", [Class]), halt(0)."#;
    let otp2 = run_otp_noshell_eval(&otp_root, expr2);
    assert_eq!(
        otp2,
        b"undef\n".to_vec(),
        "sanity: OTP io:put_chars/3 raises undef"
    );
    let dream2 = run_dream_noshell_eval(&otp_root, expr2);
    assert_eq!(
        dream2, otp2,
        "DREAM io:put_chars/3 did not raise undef: dream={dream2:02x?} otp={otp2:02x?} \
         (calling io:put_chars/3 must raise undef like OTP)"
    );
}

/// `dreamvm escript` `-noshell` must down-code a UTF-8 binary via `~ts` and
/// `~tp` to latin1 bytes, byte-exact with OTP.
///
/// ## The corpus
///
/// `<<99,97,102,195,169>>` is the UTF-8 binary for "caf\xe9" (cafe with an
/// e-acute, U+00E9). Under a latin1 io_server:
/// - `~ts` decodes the UTF-8 sequence to the codepoint U+00E9 (<=255) and
///   emits it as the raw latin1 byte `0xe9`.
/// - `~tp` renders the binary term itself: `<<"caf\xe9"/utf8>>` where the é
///   inside the string literal is also the latin1 byte `0xe9`.
/// - `~p` renders the raw bytes of the binary, which on a latin1 device emits
///   the non-printable bytes as raw latin1: `<<"caf", 195, 169>>` form, with
///   195 and 169 as non-printable.
///
/// ## What would fail before the fix
///
/// `dreamvm escript` previously booted OTP's interactive `user_drv`/`group`/
/// `prim_tty` stack. `prim_tty:init/1` detects the host locale (UTF-8 in most
/// modern environments), initialises the tty in unicode mode, and writes output
/// as raw UTF-8 -- so `0xc3 0xa9` appeared on stdout instead of `0xe9`. The
/// fix routes `-noshell` escript to the headless latin1 `dreamvm_user_io`
/// server (same as `dreamvm erl -noshell`).
#[test]
fn dream_escript_noshell_utf8_binary_downcodes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_noshell_utf8_binary_downcodes_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    // <<99,97,102,195,169>> = UTF-8 encoding of "cafe" with e-acute (U+00E9).
    let body = r#"io:format("~ts~n", [<<99,97,102,195,169>>]),
    io:format("~tp~n", [<<99,97,102,195,169>>]),
    halt(0)."#;
    let script = write_escript(body);
    let otp_bytes = run_otp_escript(&otp_root, &script);
    // Sanity: OTP emits latin1 byte 0xe9 for the e-acute in both lines,
    // not the UTF-8 sequence 0xc3 0xa9.
    assert!(
        otp_bytes.contains(&0xe9) && !otp_bytes.windows(2).any(|w| w == [0xc3, 0xa9]),
        "sanity: OTP escript ~ts/~tp utf8-binary writes latin1 e9, not UTF-8: {otp_bytes:02x?}"
    );
    let dream_bytes = run_dream_escript(&otp_root, &script);
    assert_eq!(
        dream_bytes, otp_bytes,
        "DREAM escript ~ts/~tp utf8-binary stdout diverged: \
         dream={dream_bytes:02x?} otp={otp_bytes:02x?} \
         (escript -noshell must down-code U+00E9 to latin1 byte 0xe9, not emit raw UTF-8)"
    );
    let _ = std::fs::remove_file(&script);
}
