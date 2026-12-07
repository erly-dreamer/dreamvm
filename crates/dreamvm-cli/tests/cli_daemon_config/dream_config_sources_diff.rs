//! Where a launch's configuration and code path come from, against pinned OTP:
//! `sys.config` files, `-configfd` descriptors, a Mix release's runtime
//! configuration, and `-pa` / `-path` / `-pz` in both code loading modes.

#[allow(unused_imports)]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const ENV: &str = "io:format(\"OUT=~0p~n\", [{application:get_env(kernel, x), \
                   application:get_env(kernel, y)}]), halt().";

/// Runs a shell `script`, which starts the launcher as `"$@"`. The shell gives
/// the launcher descriptors of any number.
fn shell(directory: &Path, script: &str, launcher: &[&str], args: &[&str]) -> Output {
    let otp_root = support::otp_root().expect("pinned OTP");
    let mut command = Command::new("bash");
    command
        .args(["-c", script, "bash"])
        .args(launcher)
        .args(args)
        .current_dir(directory)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .env_remove("ERL_LIBS");
    for variable in ["ERL_OTP29_FLAGS", "ERL_AFLAGS", "ERL_FLAGS", "ERL_ZFLAGS"] {
        command.env_remove(variable);
    }
    support::output_bounded(&mut command, Duration::from_secs(20))
}

/// Runs `script` with pinned OTP's `erl` and then with `dreamvm erl`.
fn both(directory: &Path, script: &str, args: &[&str]) -> [Output; 2] {
    let otp = support::tool_bin(&support::otp_root().expect("pinned OTP"), "erl");
    let otp = otp.to_str().expect("UTF-8 path to erl");
    let dream = support::dream_bin();
    let dream = dream.to_str().expect("UTF-8 path to dreamvm");
    [&[otp][..], &[dream, "erl"]].map(|launcher| shell(directory, script, launcher, args))
}

fn text(output: &Output) -> String {
    format!(
        "{}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The `OUT=` line of a run that succeeded.
fn line(output: &Output) -> String {
    assert!(output.status.success(), "{}", text(output));
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("OUT=").map(str::to_owned))
        .unwrap_or_else(|| panic!("no result: {}", text(output)))
}

fn assert_same(directory: &Path, script: &str, args: &[&str], expected: &str) {
    for (name, output) in ["otp", "dream"].iter().zip(both(directory, script, args)) {
        assert_eq!(line(&output), expected, "{name}: {script} {args:?}");
    }
}

fn write(directory: &Path, files: &[(&str, &str)]) {
    for (name, contents) in files {
        let path = directory.join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create directory");
        std::fs::write(path, contents).expect("write file");
    }
}

#[test]
fn configuration_files_are_accepted_and_refused_as_otp_does() {
    let directory = support::tempdir("config-sources");
    write(
        &directory,
        &[
            ("sys.config", "[{kernel, [{x, 1}]}, \"inc\"]."),
            ("custom.config", "[{kernel, [{x, 1}]}, \"inc\"]."),
            ("inc.config", "[{kernel, [{y, 2}]}]."),
            ("sample.runtime.config", "[{kernel, [{x, dotted}]}]."),
            (".config", "[{kernel, [{x, unnamed}]}]."),
            ("unclosed.config", "[unclosed hunter2"),
            (
                "shape.config",
                "[{kernel, [{x, 1}]}, {\"hunter2\", 471100815}].",
            ),
        ],
    );
    let eval = ["-noshell", "-eval", ENV];
    for (config, expected) in [
        ("sys", "{{ok,1},{ok,2}}"),
        ("sys.config", "{{ok,1},{ok,2}}"),
        ("sample.runtime", "{{ok,dotted},undefined}"),
    ] {
        let args = [&["-config", config][..], &eval].concat();
        assert_same(&directory, "exec \"$@\"", &args, expected);
    }
    // Without a name OTP reads `.config`, in its place among the others.
    for (flags, expected) in [
        (&["-config"][..], "{{ok,unnamed},undefined}"),
        (&["-config", "sys", "-config"], "{{ok,unnamed},{ok,2}}"),
        (&["-config", "-config", "sys"], "{{ok,1},{ok,2}}"),
    ] {
        let args = [flags, &eval].concat();
        assert_same(&directory, "exec \"$@\"", &args, expected);
    }
    // Only the level that wins has to be one.
    let winner = "io:format(\"OUT=~p~n\", [maps:get(level, logger:get_primary_config())]), halt().";
    let args = ["-noshell", "-kernel", "logger_level", "bogus"];
    let args = [
        &args[..],
        &["-kernel", "logger_level", "error", "-eval", winner],
    ]
    .concat();
    assert_same(&directory, "exec \"$@\"", &args, "error");
    // A module level names one module or a list of them.
    let logger = "[{module_level, debug, my_module}, {module_level, error, [m, n]}, \
                  {proxy, #{sync_mode_qlen => 7}}]";
    let accepted = "io:format(\"OUT=~0p~n\", [{lists:sort(logger:get_module_level()), \
                    maps:get(sync_mode_qlen, logger:get_proxy_config())}]), halt().";
    write(
        &directory,
        &[(
            "logger.config",
            &format!("[{{kernel, [{{logger, {logger}}}]}}]."),
        )],
    );
    assert_same(
        &directory,
        "exec \"$@\"",
        &["-config", "logger", "-noshell", "-eval", accepted],
        "{[{m,error},{my_module,debug},{n,error}],7}",
    );

    for refused in [
        &["-config", "custom"][..],
        &["-config", "missing"],
        &["-config", "unclosed"],
        &["-config", "shape"],
        &["-kernel", "logger_level", "bogus"],
        &["-kernel", "x", "[unclosed hunter2"],
    ] {
        let [otp, dream] = both(&directory, "exec \"$@\"", &[refused, &eval].concat());
        assert!(!otp.status.success(), "{refused:?}: {}", text(&otp));
        assert!(!dream.status.success(), "{refused:?}: {}", text(&dream));
        let shown = text(&dream);
        assert!(
            !shown.contains("hunter2") && !shown.contains("471100815"),
            "{refused:?}: {shown}"
        );
    }
}

/// OTP logs a refused logger setting and repeats it in the boot error.
#[test]
fn a_refused_setting_never_reaches_the_output() {
    let directory = support::tempdir("config-redaction");
    let dream = support::dream_bin();
    let dream = dream.to_str().expect("UTF-8 path to dreamvm");
    let refused = |source: &str, name: &str| {
        for launcher in [&[dream, "erl"][..], &[dream, "daemon", "--"]] {
            let args = ["-config", name, "-noshell", "-eval", ENV];
            let output = shell(&directory, "exec timeout 15 \"$@\"", launcher, &args);
            let shown = text(&output);
            let code = output.status.code();
            assert!(code != Some(0) && code != Some(124), "{source}: {shown}");
            assert!(!shown.contains("hunter2"), "{source}: {shown}");
        }
    };
    for secret in [
        "hunter2",
        "\"hunter2\"",
        "<<\"hunter2\">>",
        "{hunter2, \"hunter2\"}",
    ] {
        for setting in [
            format!("{{logger_level, {secret}}}"),
            format!("{{logger, {secret}}}"),
            format!("{{logger, [{{handler, default, logger_std_h, {secret}}}]}}"),
            format!("{{logger, [{{filters, log, [{secret}]}}]}}"),
            format!("{{logger, [{{proxy, #{{sync_mode_qlen => {secret}}}}}]}}"),
            format!("{{logger_metadata, {secret}}}"),
            format!("{{error_logger, {secret}}}"),
        ] {
            let source = format!("[{{kernel, [{setting}]}}].");
            write(&directory, &[("setting.config", &source)]);
            refused(&source, "setting");
        }
    }
    write(
        &directory,
        &[
            ("nested.config", "[\"hunter2\"]."),
            ("twice.config", "[{hunter2, []}, {hunter2, []}]."),
        ],
    );
    for source in [
        "[\"hunter2\"].",
        "[\"nested\"].",
        "[\"twice\"].",
        "[{kernel, [{hunter2, 1}, {hunter2, 2}]}].",
    ] {
        write(&directory, &[("sys.config", source)]);
        refused(source, "sys");
    }
}

#[test]
fn the_first_source_that_fails_is_the_one_reported() {
    let directory = support::tempdir("config-order");
    let dream = support::dream_bin();
    let launcher = [dream.to_str().expect("UTF-8 path to dreamvm"), "daemon"];
    let option = ["--check", "--sys-config", "absent_option.config", "--"];
    for (flags, first) in [
        (&["-config", "absent_flag"][..], "absent_flag"),
        (&["-config"], "cannot read .config"),
        (&["-configfd", "77"], "-configfd 77"),
        (
            &["-configfd", "99999999999", "-config", "absent_flag"],
            "99999999999",
        ),
        (&[], "absent_option"),
    ] {
        let args = [&option[..], flags].concat();
        let shown = text(&shell(&directory, "exec \"$@\"", &launcher, &args));
        assert!(shown.contains(first), "{flags:?}: {shown}");
        let other = first != "absent_option" && shown.contains("absent_option");
        assert!(!other, "{flags:?}: {shown}");
    }
}

#[test]
fn config_descriptors_are_read_once_from_their_position_in_order() {
    let directory = support::tempdir("configfd-order");
    let large = format!(
        "%{}\n[{{kernel, [{{x, large}}]}}].",
        "x".repeat(2 * 1024 * 1024)
    );
    write(
        &directory,
        &[
            ("a", "skipped line\n[{kernel, [{x, a}]}, \"inc\"]."),
            ("b", "[{kernel, [{x, b}, {y, b}]}]."),
            ("file.config", "[{kernel, [{x, file}]}]."),
            ("inc.config", "[{kernel, [{y, inc}]}]."),
            ("large", &large),
        ],
    );
    let eval = ["-noshell", "-eval", ENV];
    // Low numbers are the ones DREAM's own files would take.
    let files = "exec 3<a 4<b 11<b; read -r _ <&3; exec \"$@\"";
    for (flags, expected) in [
        (&["-configfd", "3"][..], "{{ok,a},{ok,inc}}"),
        (&["-configfd", "3", "4.config"], "{{ok,b},{ok,b}}"),
        (&["-configfd", "11", "-configfd", "3"], "{{ok,a},{ok,inc}}"),
        (
            &["-configfd", "3", "-config", "file"],
            "{{ok,file},{ok,inc}}",
        ),
        (
            &["-configfd", "3", "-configfd", "4", "-configfd", "3.config"],
            "{{ok,a},{ok,inc}}",
        ),
    ] {
        assert_same(&directory, files, &[flags, &eval].concat(), expected);
    }
    let stdin = [&["-noinput", "-configfd", "0"][..], &eval].concat();
    assert_same(&directory, "\"$@\" <b", &stdin, "{{ok,b},{ok,b}}");
    assert_same(
        &directory,
        "cat large | \"$@\"",
        &stdin,
        "{{ok,large},undefined}",
    );
    // A named pipe whose writer is gone, and nowhere to put a temporary file.
    let written = "mkfifo -m 600 named; cat b >named & exec 3<named; wait; \
                   TMPDIR=/nonexistent \"$@\"; status=$?; rm named; exit $status";
    let third = [&["-configfd", "3"][..], &eval].concat();
    assert_same(&directory, written, &third, "{{ok,b},{ok,b}}");
    // A descriptor that cannot be read.
    for output in both(
        &directory,
        "exec 3>unreadable; exec timeout 15 \"$@\"",
        &third,
    ) {
        let code = output.status.code();
        assert!(code != Some(0) && code != Some(124), "{}", text(&output));
    }
}

/// What an application controller that starts again in the same VM does. OTP's
/// descriptor is closed by then.
#[test]
fn a_config_descriptor_can_be_opened_again() {
    let directory = support::tempdir("configfd-reopen");
    write(&directory, &[("a", "[{kernel, [{x, a}]}].")]);
    let reopen = "Read = fun() -> {ok, F} = prim_file:file_desc_to_ref(3, [read, binary]), \
                  {ok, B} = prim_file:read(F, 100), ok = prim_file:close(F), B end, \
                  io:format(\"OUT=~0p~n\", [{Read(), Read()}]), halt().";
    let dream = support::dream_bin();
    let output = shell(
        &directory,
        "exec 3<a; exec \"$@\"",
        &[dream.to_str().expect("UTF-8 path"), "erl"],
        &["-noshell", "-configfd", "3", "-eval", reopen],
    );
    let bytes = "<<\"[{kernel, [{x, a}]}].\">>";
    assert_eq!(line(&output), format!("{{{bytes},{bytes}}}"));
}

/// Descriptor 3 is a pipe whose writer stays open, so reading it never ends.
const BLOCKED: &str = "mkfifo -m 600 pipe; exec 3<>pipe; ";

#[test]
fn a_failure_before_a_descriptor_leaves_it_unread() {
    let directory = support::tempdir("configfd-blocked");
    write(&directory, &[("bad.config", "[unclosed"), ("b", "[].")]);
    let script = format!("rm -f pipe; {BLOCKED} exec 4<b; exec timeout 15 \"$@\"");
    for earlier in [
        &["-config", "missing"][..],
        &["-config", "bad"],
        &["-configfd", "77"],
        &["-configfd", "4.other"],
    ] {
        let args = [&["-noshell"][..], earlier, &["-configfd", "3"]].concat();
        for output in both(&directory, &script, &args) {
            let code = output.status.code();
            assert!(
                !output.status.success() && code != Some(124),
                "{earlier:?}: {}",
                text(&output)
            );
        }
    }
}

#[test]
fn a_blocked_descriptor_can_be_cancelled_and_is_never_read_for_inspection() {
    let directory = support::tempdir("configfd-inspect");
    write(
        &directory,
        &[("bad", "[unclosed"), ("b", "[]."), ("dreamvm.toml", "")],
    );
    let dream = support::dream_bin();
    let dream = dream.to_str().expect("UTF-8 path to dreamvm");

    let script = format!("{BLOCKED} exec timeout 2 \"$@\"");
    let args = ["erl", "-noshell", "-configfd", "3"];
    let output = shell(&directory, &script, &[dream], &args);
    assert_eq!(output.status.code(), Some(124), "{}", text(&output));

    let script = format!("rm pipe; {BLOCKED} ERL_FLAGS='-configfd 3' exec timeout 15 \"$@\"");
    let output = shell(&directory, &script, &[dream], &["config", "effective"]);
    assert!(output.status.success(), "{}", text(&output));

    // A check reads and validates, and needs nowhere to keep the bytes.
    let check = ["daemon", "--check", "--", "-configfd", "3"];
    let script = "exec 3<b; TMPDIR=/nonexistent exec \"$@\"";
    let output = shell(&directory, script, &[dream], &check);
    assert!(output.status.success(), "{}", text(&output));
    let output = shell(&directory, "exec 3<bad; exec \"$@\"", &[dream], &check);
    assert!(!output.status.success(), "{}", text(&output));
}

/// A release tree whose `sys.config` Mix's launcher would copy before boot.
fn runtime_config_release(directory: &Path) -> PathBuf {
    let release = directory.join("rel");
    write(
        &release,
        &[
            ("releases/start_erl.data", "17.1.1 1.0.0\n"),
            ("releases/1.0.0/vm.args", ""),
            (
                "releases/1.0.0/sys.config",
                "%% RUNTIME_CONFIG=true\n\
                 [{probe, [{main, \"caf\u{e9}\"}]}, \"near\", \"./sub/below.config\", \
                 \"../../shared/far\", \"from_cwd\"].\n",
            ),
            ("releases/1.0.0/near.config", "[{probe, [{near, 1}]}]."),
            (
                "releases/1.0.0/sub/below.config",
                "[{probe, [{below, 2}]}].",
            ),
            ("shared/far.config", "[{probe, [{far, 3}]}]."),
            (
                "lib/probe-1/ebin/probe.app",
                "{application, probe, [{vsn, \"1\"}]}.",
            ),
        ],
    );
    write(directory, &[("from_cwd.config", "[{probe, [{cwd, 4}]}].")]);
    let boot = support::otp_root()
        .expect("pinned OTP")
        .join("bin/no_dot_erlang.boot");
    std::fs::copy(boot, release.join("releases/1.0.0/start.boot")).expect("copy boot script");
    release
}

#[test]
fn a_staged_runtime_config_keeps_every_include() {
    let directory = support::tempdir("runtime-config");
    let release = runtime_config_release(&directory);
    let source = release.join("releases/1.0.0/sys.config");
    let before = std::fs::read(&source).expect("read sys.config");
    let eval = "ok = application:load(probe), \
                Env = lists:sort(application:get_all_env(probe)), \
                {ok, [Config | _]} = init:get_argument(config), \
                Mode = fun(File) -> {ok, Info} = file:read_file_info(File), \
                element(8, Info) band 8#777 end, \
                Modes = [Mode(filename:dirname(Config)), Mode([Config, \".config\"])], \
                io:format(\"OUT=~w~nCONFIG=~ts~nRELEASE=~ts~nMODES=~.8B ~.8B~n\", \
                [Env, Config, os:getenv(\"RELEASE_SYS_CONFIG\", \"\") | Modes]), init:stop().";
    let args = ["-pa", "rel/lib/probe-1/ebin", "-noshell", "-eval", eval];

    let otp = support::tool_bin(&support::otp_root().expect("pinned OTP"), "erl");
    let launcher = [otp.to_str().expect("UTF-8 path to erl")];
    let direct = [&["-config", "rel/releases/1.0.0/sys"][..], &args].concat();
    let expected = line(&shell(&directory, "exec \"$@\"", &launcher, &direct));
    for key in ["{below,2}", "{cwd,4}", "{far,3}", "{near,1}"] {
        assert!(expected.contains(key), "{expected}");
    }

    let dream = support::dream_bin();
    let launcher = [dream.to_str().expect("UTF-8 path"), "daemon"];
    let args = [&["--release-root", "rel", "--"][..], &args].concat();
    let output = shell(&directory, "umask 022; exec \"$@\"", &launcher, &args);
    assert_eq!(line(&output), expected, "{}", text(&output));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = |name: &str| stdout.lines().find_map(|line| line.strip_prefix(name));
    let config = value("CONFIG=").expect("a -config argument");
    assert_eq!(value("RELEASE="), Some(config));
    assert_eq!(value("MODES="), Some("700 600"), "only the owner reads it");
    let staged = release.join("tmp");
    assert!(
        Path::new(config).starts_with(&staged) && config.ends_with("/sys"),
        "{config}"
    );
    assert_eq!(std::fs::read(&source).expect("read sys.config"), before);
    let left = std::fs::read_dir(&staged)
        .expect("read RELEASE_TMP")
        .count();
    assert_eq!(left, 0, "the staged directory is removed");

    // Naming the release's file again neither bypasses the copy nor adds one.
    let again = [&args[..], &["-config", "rel/releases/1.0.0/sys"]].concat();
    let output = shell(&directory, "exec \"$@\"", &launcher, &again);
    assert_eq!(line(&output), expected, "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let config = stdout.lines().find_map(|line| line.strip_prefix("CONFIG="));
    let config = Path::new(config.expect("a -config argument"));
    assert!(config.starts_with(&staged), "{}", config.display());

    // A check stages nothing, so it needs nowhere to do it.
    let check = ["--check", "--release-root", "rel"];
    let script = "RELEASE_TMP=/dev/null/tmp exec \"$@\"";
    let output = shell(&directory, script, &launcher, &check);
    assert!(output.status.success(), "{}", text(&output));
    let live = [&["--release-root", "rel", "--"][..], &["-noshell"]].concat();
    let output = shell(&directory, script, &launcher, &live);
    assert!(!output.status.success(), "{}", text(&output));
}

#[test]
fn every_other_source_overrides_the_release_configuration() {
    let directory = support::tempdir("release-default");
    let release = runtime_config_release(&directory);
    write(
        &release,
        &[
            (
                "releases/1.0.0/sys.config",
                "[{kernel, [{x, release}, {y, release}]}].",
            ),
            ("releases/1.0.0/vm.args", "-config vm\n"),
        ],
    );
    write(
        &directory,
        &[
            ("vm.config", "[{kernel, [{x, vm}]}]."),
            ("flag.config", "[{kernel, [{x, flag}]}]."),
            ("option.config", "[{kernel, [{x, option}]}]."),
            ("fd", "[{kernel, [{x, fd}]}]."),
            (
                "a.config.config",
                "%% RUNTIME_CONFIG=true\n[{kernel, [{y, staged}]}].",
            ),
        ],
    );
    let dream = support::dream_bin();
    let launcher = [
        dream.to_str().expect("UTF-8 path"),
        "daemon",
        "--release-root",
        "rel",
    ];
    let configs = "io:format(\"OUT=~0p~n\", [{application:get_env(kernel, x), \
                   application:get_env(kernel, y), length(element(2, \
                   init:get_argument(config)))}]), halt().";
    let option = ["--sys-config", "option.config"];
    let same = "rel/releases/1.0.0/sys";
    let args_file = "rel/releases/1.0.0/vm.args";
    for (variables, options, flags, expected) in [
        ("", &[][..], &[][..], "{{ok,vm},{ok,release},2}"),
        ("", &[], &["-config", "flag"], "{{ok,flag},{ok,release},3}"),
        ("", &[], &["-configfd", "3"], "{{ok,fd},{ok,release},2}"),
        (
            "",
            &option,
            &["-configfd", "3"],
            "{{ok,option},{ok,release},3}",
        ),
        // The release's files keep their place when the launch names them too.
        ("", &[], &["-config", same], "{{ok,vm},{ok,release},2}"),
        (
            "",
            &[],
            &["-config", same, "flag"],
            "{{ok,flag},{ok,release},3}",
        ),
        (
            "",
            &["--sys-config", "rel/releases/1.0.0/sys.config"],
            &[],
            "{{ok,vm},{ok,release},2}",
        ),
        (
            "",
            &[],
            &["-args_file", args_file],
            "{{ok,vm},{ok,release},2}",
        ),
        (
            "RELEASE_SYS_CONFIG=a.config.config",
            &[],
            &[],
            "{{ok,vm},{ok,staged},2}",
        ),
    ] {
        let args = [options, &["--"], flags, &["-noshell", "-eval", configs]].concat();
        let script = format!("exec 3<fd; {variables} exec \"$@\"");
        let output = shell(&directory, &script, &launcher, &args);
        assert_eq!(line(&output), expected, "{variables} {options:?} {flags:?}");
    }

    // What a generated launcher's `start` and `rpc` pass to `erl` is all it gets.
    let launcher = [launcher[0], "erl"];
    for (flags, expected) in [
        (
            &["-config", same, "-args_file", args_file][..],
            "{{ok,vm},{ok,release}}",
        ),
        (&["-args_file", "/dev/null"], "{undefined,undefined}"),
    ] {
        let args = [flags, &["-noshell", "-eval", ENV]].concat();
        let script = "DREAMVM_RELEASE_ROOT=rel exec \"$@\"";
        let output = shell(&directory, script, &launcher, &args);
        assert_eq!(line(&output), expected, "{flags:?}");
    }
}

#[test]
fn both_code_loading_modes_form_the_path_otp_does() {
    let directory = support::tempdir("code-path-modes");
    let otp_root = support::otp_root().expect("pinned OTP");
    let ebin = |app: &str| {
        let path = std::fs::read_dir(otp_root.join("lib"))
            .expect("list OTP's libraries")
            .map(|entry| entry.expect("directory entry").path())
            .find(|path| {
                let name = path.file_name().expect("a name").to_string_lossy();
                name.strip_prefix(app)
                    .is_some_and(|rest| rest.starts_with('-'))
            })
            .expect("the application");
        path.join("ebin").to_str().expect("UTF-8 path").to_owned()
    };
    let (kernel, stdlib) = (ebin("kernel"), ebin("stdlib"));
    for name in ["a", "b", "c", "t1", "t2", "z", "libs/extra-1/ebin"] {
        std::fs::create_dir_all(directory.join(name)).expect("create directory");
    }
    let path = "io:format(\"OUT=~0p~n\", [code:get_path()]), halt().";
    let explicit = ["-path", &kernel, &stdlib, "a", "z", "absent"];
    let dream = support::dream_bin();
    let dream = [dream.to_str().expect("UTF-8 path to dreamvm"), "erl"];
    let otp = support::tool_bin(&otp_root, "erl");
    let otp = [otp.to_str().expect("UTF-8 path to erl")];

    for mode in ["interactive", "embedded"] {
        for explicit in [&[][..], &explicit] {
            let flags = [
                &[
                    "-noshell", "-mode", mode, "-pa", "a", "b", "-pa", "c", "-pz", "z",
                ],
                explicit,
                &["-eval", path],
            ]
            .concat();
            // `[project] code_paths` are `-pa` directories below the command line's.
            let _ = std::fs::remove_file(directory.join("dreamvm.toml"));
            let root = directory.to_str().expect("UTF-8 path");
            let (t1, t2) = (format!("{root}/t1"), format!("{root}/t2"));
            let reference = [&["-pa", &t2, "-pa", &t1][..], &flags].concat();
            let script = "ERL_LIBS=libs exec \"$@\"";
            let expected = line(&shell(&directory, script, &otp, &reference));
            let toml = format!("[project]\ncode_paths = [\"{t1}\", \"{t2}\"]\n");
            write(&directory, &[("dreamvm.toml", &toml)]);
            let found = line(&shell(&directory, script, &dream, &flags));

            // The executable bundles Elixir, whose libraries follow `code_paths`.
            let elixir = dreamvm_core_code::EMBEDDED_ELIXIR_ROOT;
            let (bundled, found): (Vec<&str>, Vec<&str>) = found
                .trim_matches(['[', ']'])
                .split(',')
                .partition(|dir| dir.contains(elixir));
            let label = format!("{mode} {explicit:?}");
            assert_eq!(
                found.join(","),
                expected.trim_matches(['[', ']']),
                "{label}"
            );
            assert!(bundled.is_sorted(), "{label}: {bundled:?}");
        }
    }
}

/// Which code runs when one module is in several places. Only a module OTP
/// builds into its emulator is out of a search path's reach.
#[test]
fn the_module_otp_would_run_is_the_one_that_runs() {
    let directory = support::tempdir("code-path-collision");
    let otp_root = support::otp_root().expect("pinned OTP");
    let compile = |place: &str, module: &str| {
        let ebin = directory.join(place);
        let source = format!(
            "-module({module}).\n-export([id/0, new/2]).\nid() -> '{place}'.\n\
             new(_, _) -> '{place}'.\n"
        );
        write(&directory, &[(&format!("{module}.erl"), &source)]);
        std::fs::create_dir_all(&ebin).expect("create directory");
        let mut command = Command::new(support::tool_bin(&otp_root, "erlc"));
        command
            .current_dir(&directory)
            .arg("-o")
            .arg(&ebin)
            .arg(format!("{module}.erl"));
        let output = support::output_bounded(&mut command, Duration::from_secs(20));
        assert!(output.status.success(), "{}", text(&output));
    };
    for (place, modules) in [
        ("first", &["counters", "sofs"][..]),
        ("boot/ebin", &["counters", "sofs", "in_boot", "in_libs"]),
        ("boot/first", &["counters", "sofs", "in_boot"]),
        ("libs/extra-1/ebin", &["in_boot", "in_guest_libs"]),
        ("host/extra-1/ebin", &["in_guest_libs", "in_host_libs"]),
        ("last", &["counters", "in_boot", "in_guest_libs"]),
    ] {
        for module in modules {
            compile(place, module);
        }
    }
    // Boot scripts with a directory of their own, named through `-boot_var`. The
    // one in `first` hides the other when `-pa first` is given.
    let script = "{ok, B} = file:read_file(code:root_dir() ++ \"/bin/no_dot_erlang.boot\"), \
                  {script, Id, Steps} = binary_to_term(B), \
                  Make = fun(File, Dir) -> \
                  Add = fun({path, P}) -> {path, P ++ [Dir]}; (S) -> S end, \
                  New = term_to_binary({script, Id, lists:map(Add, Steps)}), \
                  ok = file:write_file(File, New) end, \
                  Make(\"custom.boot\", \"$PROBE/ebin\"), \
                  Make(\"first/custom.boot\", \"$PROBE/first\"), \
                  io:format(\"OUT=ok~n\"), halt().";
    let otp = support::tool_bin(&otp_root, "erl");
    let otp = [otp.to_str().expect("UTF-8 path to erl")];
    let made = shell(
        &directory,
        "exec \"$@\"",
        &otp,
        &["-noshell", "-eval", script],
    );
    assert_eq!(line(&made), "ok");

    // Embedded mode loads a module outside the boot script only when asked to.
    let run = "[code:load_file(M) || M <- [in_boot, in_guest_libs, in_host_libs]], \
               Id = fun(M) -> try M:id() catch error:undef -> undef end end, \
               io:format(\"OUT=~0p~n\", [[is_atom(counters:new(1, [])) | \
               [Id(M) || M <- [sofs, in_boot, in_guest_libs, in_host_libs]]]]), halt().";
    for (mode, libs) in [("interactive", "'libs/extra-1/ebin'"), ("embedded", "last")] {
        for (first, sofs, boot) in [
            (&["-pa", "first"][..], "first", "boot/first"),
            (&[], "undef", "boot/ebin"),
        ] {
            let flags = [
                &["-noshell", "-mode", mode, "-boot", "custom"][..],
                &["-boot_var", "PROBE", "boot", "-env", "ERL_LIBS", "libs"],
                first,
                &["-pz", "last", "-eval", run],
            ]
            .concat();
            let expected = format!("[false,{sofs},'{boot}',{libs},undef]");
            assert_same(&directory, "ERL_LIBS=host exec \"$@\"", &flags, &expected);
        }
    }

    // A descriptor's includes are found beside the script `-boot` names, not
    // beside the one the search found.
    std::fs::remove_file(directory.join("custom.boot")).expect("remove boot script");
    write(
        &directory,
        &[
            ("fd", "[{kernel, [{x, fd}]}, \"inc\"]."),
            ("inc.config", "[{kernel, [{y, named}]}]."),
            ("first/inc.config", "[{kernel, [{y, found}]}]."),
        ],
    );
    let flags = ["-noshell", "-pa", "first", "-boot", "custom", "-boot_var"];
    let flags = [
        &flags[..],
        &["PROBE", "boot", "-configfd", "3", "-eval", ENV],
    ]
    .concat();
    let script = "exec 3<fd; exec \"$@\"";
    assert_same(&directory, script, &flags, "{{ok,fd},{ok,named}}");
}
