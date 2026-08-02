//! Differential test (D5): `node()` value when `-sname`/`-name` is given.
//!
//! OTP semantics:
//!   - `-sname mynode`           -> `mynode@<shorthostname>`
//!   - `-sname mynode@host`      -> `mynode@host`   (explicit host used as-is)
//!   - no `-sname`/`-name`       -> `nonode@nohost`
//!
//! DREAM bug (D5): `-sname mynode` produced `mynode` (bare name, no `@host`).
//! Code that calls `string:split(atom_to_list(node()), "@")` then crashes on
//! DREAM because the split produces a one-element list, not two.
//!
//! The test drives three paths:
//!   1. `dreamvm erl -sname mynode -noshell -eval '...'` (erl mode)
//!   2. `dreamvm escript <script>` where the script has a `%%! -sname mynode` header
//!   3. `-sname mynode@explicithost` must pass the explicit host through unchanged
//!   4. no name flag -> `nonode@nohost` (control, must remain unchanged)
//!   5. mixed `-name`/`-sname` flags select the first `-sname` in either order
//!   6. `-args_file` preserves the selected short-name or long-name value
//!
//! Each case is compared structurally against OTP's output:
//!   - the `name@` prefix matches (same node-name part)
//!   - a non-empty host follows the `@`
//!   - the full string matches OTP
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// Run a command and return trimmed stdout. Ignores exit code.
fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The `-eval` expression that prints `node()` and halts.
const NODE_EVAL: &str = "io:format(\"~p~n\",[node()]),halt().";
const LONGNAMES_EVAL: &str = "io:format(\"~p~n\",[net_kernel:longnames()]),halt().";
const TICKTIME_EVAL: &str = "io:format(\"~p~n\",[{net_kernel:get_net_ticktime(),net_kernel:set_net_ticktime(20,0),net_kernel:get_net_ticktime()}]),halt().";

fn assert_longnames_matches_otp(otp_root: &Path, name_args: &[&str], expected: &str) {
    let mut otp = Command::new(otp_bin(otp_root, "erl"));
    otp.args(name_args)
        .args(["-noshell", "-eval", LONGNAMES_EVAL])
        .stderr(Stdio::null());
    let otp_out = stdout_of(&mut otp);

    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .args(name_args)
        .args(["-noshell", "-eval", LONGNAMES_EVAL])
        .env("DREAM_OTP_ROOT", otp_root)
        .stderr(Stdio::null());
    let dream_out = stdout_of(&mut dream);

    assert_eq!(otp_out, expected, "pinned OTP reference changed");
    assert_eq!(dream_out, otp_out, "net_kernel:longnames/0 parity gap");
}

#[test]
fn net_kernel_longnames_matches_otp_for_long_short_and_unnamed_nodes() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    assert_longnames_matches_otp(&otp_root, &["-name", "dreamlongnames@127.0.0.1"], "true");
    assert_longnames_matches_otp(&otp_root, &["-sname", "dreamshortnames"], "false");
    assert_longnames_matches_otp(&otp_root, &[], "ignored");
}

#[test]
fn net_kernel_live_ticktime_change_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let mut otp = Command::new(otp_bin(&otp_root, "erl"));
    otp.args(["-sname", "dreamtickotp", "-noshell", "-eval", TICKTIME_EVAL])
        .stderr(Stdio::null());
    let otp_out = stdout_of(&mut otp);

    let mut dream = Command::new(dream_bin());
    dream
        .args([
            "erl",
            "-sname",
            "dreamtickvm",
            "-noshell",
            "-eval",
            TICKTIME_EVAL,
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stderr(Stdio::null());
    let dream_out = stdout_of(&mut dream);

    assert_eq!(otp_out, "{60,change_initiated,20}");
    assert_eq!(dream_out, otp_out, "live net ticktime parity gap");
}

// ---------------------------------------------------------------------------
// Case 1: `dreamvm erl -sname mynode` -- bare name gets @host appended
// ---------------------------------------------------------------------------

#[test]
fn sname_bare_erl_appends_hostname_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    // --- OTP reference ---
    let otp_out = stdout_of(
        Command::new(otp_bin(&otp_root, "erl"))
            .args(["-sname", "dreamnodetest", "-noshell", "-eval", NODE_EVAL])
            .stderr(Stdio::null()),
    );
    // OTP must produce `dreamnodetest@<something>` or the test env is broken.
    assert!(
        otp_out.starts_with("dreamnodetest@"),
        "OTP reference: expected dreamnodetest@<host>, got {otp_out:?}"
    );
    let otp_host = otp_out
        .strip_prefix("dreamnodetest@")
        .expect("just verified the prefix");
    assert!(
        !otp_host.is_empty(),
        "OTP produced an empty host part: {otp_out:?}"
    );

    // --- DREAM under test ---
    let dream_out = stdout_of(
        Command::new(dream_bin())
            .args([
                "erl",
                "-sname",
                "dreamnodetest",
                "-noshell",
                "-eval",
                NODE_EVAL,
            ])
            .env("DREAM_OTP_ROOT", &otp_root)
            .stderr(Stdio::null()),
    );

    assert_eq!(
        dream_out, otp_out,
        "D5 regression: `dreamvm erl -sname dreamnodetest` node() must match OTP.\n\
         OTP:   {otp_out:?}\n\
         DREAM: {dream_out:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 2: `dreamvm escript` with `%%! -sname mynode` header
// ---------------------------------------------------------------------------

#[test]
fn sname_escript_header_appends_hostname_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    // Write a minimal escript that prints node() and exits.
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let script = tmp.path().join("sname_test.escript");
    std::fs::write(
        &script,
        b"#!/usr/bin/env escript\n%%! -sname escriptnodetest\n\nmain(_Args) ->\n    io:format(\"~p~n\", [node()]).\n",
    )
    .expect("write escript");

    // --- OTP reference ---
    let otp_out = stdout_of(
        Command::new(otp_bin(&otp_root, "escript"))
            .arg(&script)
            .stderr(Stdio::null()),
    );
    assert!(
        otp_out.starts_with("escriptnodetest@"),
        "OTP reference: expected escriptnodetest@<host>, got {otp_out:?}"
    );

    // --- DREAM under test ---
    let dream_out = stdout_of(
        Command::new(dream_bin())
            .arg("escript")
            .arg(&script)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .stderr(Stdio::null()),
    );

    assert_eq!(
        dream_out, otp_out,
        "D5 regression: escript with %%! -sname header -- node() must match OTP.\n\
         OTP:   {otp_out:?}\n\
         DREAM: {dream_out:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 3: `-sname mynode@explicithost` -- explicit host must pass through
// ---------------------------------------------------------------------------

/// When the user supplies a fully-qualified `name@host`, DREAM must leave it
/// as-is (no second `@host` appended). OTP behaviour on `-sname foo@bar` is
/// to use `foo@bar` directly (no DNS, just accept the literal). OTP may exit
/// non-zero on a host it cannot connect to, but it prints the node atom before
/// the distribution setup fails.
#[test]
fn sname_explicit_host_passes_through_unchanged() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    // OTP may exit non-zero (distribution failure) but prints node() first.
    let otp_out = stdout_of(
        Command::new(otp_bin(&otp_root, "erl"))
            .args([
                "-sname",
                "testnodex@deliberatefakehost",
                "-noshell",
                "-eval",
                NODE_EVAL,
            ])
            .stderr(Stdio::null()),
    );
    // If OTP printed something it must be the explicit `name@host` form.
    if !otp_out.is_empty() {
        assert_eq!(
            otp_out, "testnodex@deliberatefakehost",
            "OTP reference: explicit host must appear verbatim; got {otp_out:?}"
        );
    }

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .args([
                "erl",
                "-sname",
                "testnodex@deliberatefakehost",
                "-noshell",
                "-eval",
                NODE_EVAL,
            ])
            .env("DREAM_OTP_ROOT", &otp_root)
            .stderr(Stdio::null()),
    );

    if !otp_out.is_empty() {
        // OTP produced output; DREAM must match.
        assert_eq!(
            dream_out, otp_out,
            "D5: explicit host must pass through unchanged.\n\
             OTP:   {otp_out:?}\n\
             DREAM: {dream_out:?}"
        );
    } else {
        // OTP crashed before the eval. Just assert DREAM did not mangle the name.
        if !dream_out.is_empty() {
            assert_eq!(
                dream_out, "testnodex@deliberatefakehost",
                "D5: explicit host must not be mangled; got {dream_out:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Case 4: no -name/-sname -> nonode@nohost (control / must not regress)
// ---------------------------------------------------------------------------

#[test]
fn no_name_flag_stays_nonode_nohost() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .args(["erl", "-noshell", "-eval", NODE_EVAL])
            .env("DREAM_OTP_ROOT", &otp_root)
            .stderr(Stdio::null()),
    );

    assert_eq!(
        dream_out, "nonode@nohost",
        "no -sname/-name: node() must be nonode@nohost; got {dream_out:?}"
    );
}

#[test]
fn mixed_name_flags_select_sname_in_either_order_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    for flags in [
        [
            "-name",
            "dreammixedlong@127.0.0.1",
            "-sname",
            "dreammixedshort",
        ],
        [
            "-sname",
            "dreammixedshort",
            "-name",
            "dreammixedlong@127.0.0.1",
        ],
    ] {
        let otp_out = stdout_of(
            Command::new(otp_bin(&otp_root, "erl"))
                .args(flags)
                .args(["-noshell", "-eval", NODE_EVAL])
                .stderr(Stdio::null()),
        );
        let dream_out = stdout_of(
            Command::new(dream_bin())
                .arg("erl")
                .args(flags)
                .args(["-noshell", "-eval", NODE_EVAL])
                .env("DREAM_OTP_ROOT", &otp_root)
                .stderr(Stdio::null()),
        );

        assert!(otp_out.starts_with("dreammixedshort@"));
        assert_eq!(
            dream_out, otp_out,
            "mixed node flags diverged for {flags:?}"
        );
    }
}

#[test]
fn args_file_preserves_name_and_sname_values_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };
    let tmp = tempfile::TempDir::new().expect("create tempdir");

    for (filename, contents) in [
        ("long.args", "-name dreamargslong@127.0.0.1\n"),
        ("short.args", "-sname dreamargsshort\n"),
    ] {
        let args_file = tmp.path().join(filename);
        std::fs::write(&args_file, contents).expect("write args file");
        let args_file = args_file.to_string_lossy().into_owned();

        let otp_out = stdout_of(
            Command::new(otp_bin(&otp_root, "erl"))
                .args(["-args_file", &args_file, "-noshell", "-eval", NODE_EVAL])
                .stderr(Stdio::null()),
        );
        let dream_out = stdout_of(
            Command::new(dream_bin())
                .args([
                    "erl",
                    "-args_file",
                    &args_file,
                    "-noshell",
                    "-eval",
                    NODE_EVAL,
                ])
                .env("DREAM_OTP_ROOT", &otp_root)
                .stderr(Stdio::null()),
        );

        assert!(
            !otp_out.is_empty(),
            "OTP args-file reference produced no node"
        );
        assert_eq!(
            dream_out, otp_out,
            "args-file node mode diverged for {filename}"
        );
    }
}
