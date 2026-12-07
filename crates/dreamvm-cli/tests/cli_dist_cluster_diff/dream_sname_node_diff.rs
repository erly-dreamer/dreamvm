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
//!   7. only the first flag of each spelling counts, and it needs one value
//!   8. a daemon's `--name` / `--sname` replaces the launch flags' name
//!
//! Each case is compared structurally against OTP's output:
//!   - the `name@` prefix matches (same node-name part)
//!   - a non-empty host follows the `@`
//!   - the full string matches OTP
//!
//! Skips when the mise-pinned OTP is not installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// Run a command and return trimmed stdout. Ignores exit code.
fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The `-eval` expression that prints `node()` and halts.
const NODE_EVAL: &str = "io:format(\"~p~n\",[node()]),halt().";
const LONGNAMES_EVAL: &str = "io:format(\"~p~n\",[net_kernel:longnames()]),halt().";
const TICKTIME_EVAL: &str = "Poll=fun Loop(0)->case net_kernel:get_net_ticktime() of 20->20; Other->erlang:error({ticktime_transition_timeout,Other}) end; Loop(N)->case net_kernel:get_net_ticktime() of 20->20; {ongoing_change_to,20}->receive after 10->Loop(N-1) end; Other->erlang:error({unexpected_ticktime,Other}) end end,io:format(\"~p~n\",[{net_kernel:get_net_ticktime(),net_kernel:set_net_ticktime(20,0),Poll(200)}]),halt().";

fn assert_longnames_matches_otp(otp_root: &Path, name_args: &[&str], expected: &str) {
    let mut otp = Command::new(support::tool_bin(otp_root, "erl"));
    otp.args(name_args)
        .args(["-noshell", "-eval", LONGNAMES_EVAL])
        .stderr(Stdio::null());
    let otp_out = stdout_of(&mut otp);

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("erl")
        .args(name_args)
        .args(["-noshell", "-eval", LONGNAMES_EVAL])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .stderr(Stdio::null());
    let dream_out = stdout_of(&mut dream);

    assert_eq!(otp_out, expected, "pinned OTP reference changed");
    assert_eq!(dream_out, otp_out, "net_kernel:longnames/0 parity gap");
}

#[test]
fn net_kernel_longnames_matches_otp_for_long_short_and_unnamed_nodes() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    assert_longnames_matches_otp(&otp_root, &["-name", "dreamlongnames@127.0.0.1"], "true");
    assert_longnames_matches_otp(&otp_root, &["-sname", "dreamshortnames"], "false");
    assert_longnames_matches_otp(&otp_root, &[], "ignored");
}

#[test]
fn net_kernel_live_ticktime_change_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let mut otp = Command::new(support::tool_bin(&otp_root, "erl"));
    otp.args(["-sname", "dreamtickotp", "-noshell", "-eval", TICKTIME_EVAL])
        .stderr(Stdio::null());
    let otp_out = stdout_of(&mut otp);

    let mut dream = Command::new(support::dream_bin());
    dream
        .args([
            "erl",
            "-sname",
            "dreamtickvm",
            "-noshell",
            "-eval",
            TICKTIME_EVAL,
        ])
        .env("DREAMVM_OTP_ROOT", &otp_root)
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    // --- OTP reference ---
    let otp_out = stdout_of(
        Command::new(support::tool_bin(&otp_root, "erl"))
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
        Command::new(support::dream_bin())
            .args([
                "erl",
                "-sname",
                "dreamnodetest",
                "-noshell",
                "-eval",
                NODE_EVAL,
            ])
            .env("DREAMVM_OTP_ROOT", &otp_root)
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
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
        Command::new(support::tool_bin(&otp_root, "escript"))
            .arg(&script)
            .stderr(Stdio::null()),
    );
    assert!(
        otp_out.starts_with("escriptnodetest@"),
        "OTP reference: expected escriptnodetest@<host>, got {otp_out:?}"
    );

    // --- DREAM under test ---
    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .arg("escript")
            .arg(&script)
            .env("DREAMVM_OTP_ROOT", &otp_root)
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    // OTP may exit non-zero (distribution failure) but prints node() first.
    let otp_out = stdout_of(
        Command::new(support::tool_bin(&otp_root, "erl"))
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
        Command::new(support::dream_bin())
            .args([
                "erl",
                "-sname",
                "testnodex@deliberatefakehost",
                "-noshell",
                "-eval",
                NODE_EVAL,
            ])
            .env("DREAMVM_OTP_ROOT", &otp_root)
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .args(["erl", "-noshell", "-eval", NODE_EVAL])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .stderr(Stdio::null()),
    );

    assert_eq!(
        dream_out, "nonode@nohost",
        "no -sname/-name: node() must be nonode@nohost; got {dream_out:?}"
    );
}

#[test]
fn mixed_name_flags_select_sname_in_either_order_matching_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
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
            Command::new(support::tool_bin(&otp_root, "erl"))
                .args(flags)
                .args(["-noshell", "-eval", NODE_EVAL])
                .stderr(Stdio::null()),
        );
        let dream_out = stdout_of(
            Command::new(support::dream_bin())
                .arg("erl")
                .args(flags)
                .args(["-noshell", "-eval", NODE_EVAL])
                .env("DREAMVM_OTP_ROOT", &otp_root)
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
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
            Command::new(support::tool_bin(&otp_root, "erl"))
                .args(["-args_file", &args_file, "-noshell", "-eval", NODE_EVAL])
                .stderr(Stdio::null()),
        );
        let dream_out = stdout_of(
            Command::new(support::dream_bin())
                .args([
                    "erl",
                    "-args_file",
                    &args_file,
                    "-noshell",
                    "-eval",
                    NODE_EVAL,
                ])
                .env("DREAMVM_OTP_ROOT", &otp_root)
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

// ---------------------------------------------------------------------------
// A bare `-name` under `net_kernel:create_hostpart/2`'s long arm
// ---------------------------------------------------------------------------

/// The long arm of `create_hostpart/2` requires a resolver domain:
///
/// ```erlang
/// {_,longnames} ->
///     case {inet_db:gethostname(),inet_db:res_option(domain)} of
///         {H,D} when is_list(D), is_list(H), length(D)> 0, length(H)>0 ->
///             {ok,"@" ++ H ++ "." ++ D};
///         _ ->
///             {error,long}
///     end
/// ```
///
/// It never falls back to the bare hostname, so a box with no domain gets no
/// long node name at all -- `create_name/3` logs `Can't set long node name!`,
/// `net_sup` reports `{'EXIT', nodistribution}`, and `clean_halt => true` takes
/// the VM down having run no user code.
///
/// The domain comes from `resolv.conf`'s `domain` line and NOT from its
/// `search` line: `inet_parse:resolv/2` produces `{domain, D}` and
/// `{search, List}` from different clauses, and `inet_db:add_rc_list/1` routes
/// them to `{res_set, domain, D}` and `{listop, search, add, D}` respectively.
/// `create_hostpart/2` reads `res_option(domain)` alone.
///
/// DREAM qualified a bare long name from `/proc/sys/kernel/hostname` alone, so
/// on a host whose `resolv.conf` carries `search` but no `domain` it booted
/// a short host part such as `n@test-host` where OTP exits 1. The host part
/// was not qualified under the long domain. Both halves are asserted here.
///
/// `ERL_INET_ETC_DIR` is the hook `inet_config` itself reads ("The Etc variable
/// enables us to run tests with other configuration files than the normal
/// ones"), so both engines are driven off the same synthetic `resolv.conf`
/// rather than off whatever the build host happens to have. The launcher
/// honours it for the same reason `inet_db` does: one file, one answer.
#[test]
fn a_bare_long_name_follows_otp_on_whether_the_resolver_has_a_domain() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let scratch = scratch_dir("bare-long-name");
    let with_domain = scratch.join("with-domain");
    let search_only = scratch.join("search-only");
    for (dir, body) in [
        (&with_domain, "domain dream.example\nnameserver 127.0.0.1\n"),
        (&search_only, "search dream.example\nnameserver 127.0.0.1\n"),
    ] {
        std::fs::create_dir_all(dir).expect("scratch etc dir");
        std::fs::write(dir.join("resolv.conf"), body).expect("write resolv.conf");
    }

    // A `domain` line qualifies the bare name. Both engines must produce the
    // SAME node, which is the half that proves DREAM appends the resolver
    // domain rather than stopping at the kernel hostname.
    let name = format!("dream_bare_long_{}", std::process::id());
    let (otp_code, otp_node) = bare_name_outcome(&otp_root, &with_domain, &name, Engine::Otp);
    let (dream_code, dream_node) = bare_name_outcome(&otp_root, &with_domain, &name, Engine::Dream);
    assert_eq!(otp_code, Some(0), "pinned OTP reference changed");
    assert_eq!(
        otp_node.as_deref(),
        dream_node.as_deref(),
        "a bare -name must qualify to the same node on both engines"
    );
    let node = otp_node.expect("OTP printed a node name");
    assert!(
        node.ends_with(".dream.example'"),
        "the resolver domain must be appended, not just the hostname: {node}"
    );
    assert_eq!(dream_code, Some(0));

    // A `search` line supplies no domain, so OTP refuses. Assert PARITY rather
    // than a hardcoded refusal: on a host whose canonical name carries a domain
    // (`inet_config:init/0`'s Linux recovery, e.g. Debian's
    // `127.0.1.1 host.example.com host`) OTP finds one and boots, and DREAM
    // must then boot the same node. Either way the two engines agree.
    let name = format!("dream_bare_nodomain_{}", std::process::id());
    let (otp_code, otp_node) = bare_name_outcome(&otp_root, &search_only, &name, Engine::Otp);
    let (dream_code, dream_node) = bare_name_outcome(&otp_root, &search_only, &name, Engine::Dream);
    assert_eq!(
        otp_code, dream_code,
        "exit status must match with no resolver domain \
         (OTP {otp_code:?} / DREAM {dream_code:?}, node OTP {otp_node:?} / DREAM {dream_node:?})"
    );
    assert_eq!(
        otp_node, dream_node,
        "node name must match with no resolver domain"
    );
    if otp_code == Some(1) {
        assert_eq!(
            otp_node, None,
            "a refused node runs no user code, so nothing prints node()"
        );
    }
}

enum Engine {
    Otp,
    Dream,
}

/// Boot `-name <name>` under `etc_dir` and report `(exit code, node())`.
///
/// `node()` is read as the single `NODE ...` line rather than by comparing raw
/// stdout: OTP writes its `Can't set long node name!` info report and the
/// `net_sup` crash reports to stdout, while DREAM refuses on stderr before any
/// of that machinery exists. The observable under test is whether a node came
/// up and what it was called.
fn bare_name_outcome(
    otp_root: &Path,
    etc_dir: &Path,
    name: &str,
    engine: Engine,
) -> (Option<i32>, Option<String>) {
    let mut cmd = match engine {
        Engine::Otp => Command::new(support::tool_bin(otp_root, "erl")),
        Engine::Dream => {
            let mut cmd = Command::new(support::dream_bin());
            cmd.arg("erl");
            cmd
        }
    };
    cmd.args([
        "-name",
        name,
        "-noshell",
        "-eval",
        "io:format(\"NODE ~p~n\",[node()]),halt(0).",
    ])
    .env("ERL_INET_ETC_DIR", etc_dir)
    // A refused boot writes `erl_crash.dump` into the CWD; keep it out of the
    // worktree.
    .current_dir(etc_dir)
    .env("DREAMVM_OTP_ROOT", otp_root)
    .stderr(Stdio::null());
    let out = cmd.output().expect("spawn failed");
    let node = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("NODE ").map(str::to_owned));
    (out.status.code(), node)
}

/// A worktree- and process-unique scratch directory. Sibling agent worktrees
/// run this suite concurrently, so a shared fixed path would have one run
/// rewriting another's `resolv.conf` mid-boot.
fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dream-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// `erl_distribution` looks at the first `-sname`, then the first `-name`, and
/// skips one that does not have exactly one value without trying a later one.
#[test]
fn only_the_first_name_flag_of_each_spelling_counts() {
    let otp_root = support::otp_root().expect("pinned OTP");
    for flags in [
        &["-sname", "dreamfirst", "-sname", "dreamlater"][..],
        &["-sname", "dreamextra", "word", "-sname", "dreamlater"],
        &["-sname", "-sname", "dreamlater"],
        &[
            "-sname",
            "dreamextra",
            "word",
            "-name",
            "dreamlong@127.0.0.1",
        ],
    ] {
        let mut otp = Command::new(support::tool_bin(&otp_root, "erl"));
        let mut dream = Command::new(support::dream_bin());
        dream.arg("erl").env("DREAMVM_OTP_ROOT", &otp_root);
        let [otp, dream] = [&mut otp, &mut dream].map(|launcher| {
            let output = support::output_bounded(
                launcher
                    .args(flags)
                    .args(["-noshell", "-eval", NODE_EVAL])
                    .env("DREAMVM_LOG", "off"),
                Duration::from_secs(20),
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            let node = stdout.lines().rfind(|line| line.contains('@'));
            (output.status.code(), node.map(str::to_owned))
        });
        assert_eq!(otp.0, Some(0), "{flags:?}: pinned OTP");
        assert_eq!(dream, otp, "{flags:?}");
    }
}

#[test]
fn explicit_daemon_name_replaces_every_launch_name_flag() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let epmd_port = dreamvm_test::toolchain::free_port().to_string();
    let directory = support::tempdir("daemon-name-override");
    for (option, name) in [
        ("--name", "dreamchosen@127.0.0.1"),
        ("--sname", "dreamchosen@localhost"),
    ] {
        for flags in [
            &["-sname", "dreamflag"][..],
            &["-name", "dreamflag@127.0.0.1", "-sname", "dreamother"],
            &["-sname", "dreamflag", "word", "-sname", "dreamother"],
            // The first group already selects the same node.
            &[
                &option[1..],
                name,
                "-name",
                "dreamother@127.0.0.1",
                "-sname",
                "dreamother",
            ],
        ] {
            let output = support::output_bounded(
                Command::new(support::dream_bin())
                    .args(["daemon", option, name, "--"])
                    .args(flags)
                    .args([
                        "-eval",
                        "io:format(\"NODE=~s ~0p~n\",[node(), \
                           [init:get_argument(F) || F <- [name, sname]]]),halt().",
                    ])
                    .env("ERL_EPMD_PORT", &epmd_port)
                    .env("DREAMVM_OTP_ROOT", &otp_root)
                    .env("DREAMVM_LOG", "off")
                    .current_dir(&directory),
                Duration::from_secs(20),
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            let groups = format!("{{ok,[[\"{name}\"]]}}");
            let groups = if option == "--name" {
                format!("[{groups},error]")
            } else {
                format!("[error,{groups}]")
            };
            assert!(
                stdout
                    .lines()
                    .any(|line| line == format!("NODE={name} {groups}")),
                "{option} {flags:?}: {:?}\nstdout={stdout}\nstderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
