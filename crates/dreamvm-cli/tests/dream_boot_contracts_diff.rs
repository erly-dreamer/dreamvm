//! Launch flags, installation root, and custom-user startup use one boot state.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::{Command, Output};

use support::{dream_bin, otp_root, tempdir};

fn run(command: &mut Command) -> Output {
    let output = command.output().expect("run bounded boot control");
    assert!(
        output.status.success(),
        "boot control failed: {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn launcher(otp: &Path, dream: bool) -> Command {
    let mut command = Command::new("timeout");
    command.arg("30s");
    if dream {
        command.arg(dream_bin()).arg("erl");
    } else {
        command.arg(otp.join("bin/erl"));
    }
    command.args(["+S", "1"]);
    command
        .env_remove("DREAM_ROOT")
        .env_remove("DREAM_OTP_ROOT");
    command
}

#[test]
fn named_boot_keeps_public_flags_and_resolver_domain() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("boot-name-domain");
    let etc = scratch.join("etc");
    std::fs::create_dir(&etc).unwrap();
    std::fs::write(etc.join("resolv.conf"), "domain dream.example\n").unwrap();
    let name = format!("dream_boot_flags_{}", std::process::id());
    let expression = "erlang:display({boot,init:get_argument(name),init:get_argument(sname),inet_db:res_option(domain)}),halt().";
    let mut outputs = Vec::new();
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-name",
                &name,
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("ERL_INET_ETC_DIR", &etc)
            .env("DREAM_OTP_ROOT", &otp));
        outputs.push(String::from_utf8(output.stdout).unwrap());
    }
    assert_eq!(
        outputs[0].trim(),
        format!("{{boot,{{ok,[[\"{name}\"]]}},error,\"dream.example\"}}")
    );
    assert_eq!(outputs[1], outputs[0]);
}

#[test]
fn embedded_installation_root_survives_code_path_prepend() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("boot-root-stability");
    let ebin = scratch.join("other-root/lib/probe-1/ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    let expression = format!(
        "R0=code:root_dir(),{{ok,[[R0]]}}=init:get_argument(root),{{root,[R0]}}=lists:keyfind(root,1,init:get_arguments()),true=code:add_patha({:?}),R1=code:root_dir(),erlang:display({{root_stability,R0=:=R1}}),halt().",
        ebin.to_str().unwrap()
    );
    for dream in [false, true] {
        let output = run(launcher(&otp, dream).args(["-noshell", "-eval", &expression]));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{root_stability,true}"
        );
    }
}

const USER_SOURCE: &str = r#"-module(dream_boot_user_probe).
-export([start/0]).
start() ->
    ok = file:write_file(os:getenv("DREAM_BOOT_USER_LOG"), <<"start\n">>, [append]),
    case whereis(user) of
        undefined -> Pid = spawn(fun loop/0), true = register(user, Pid), Pid;
        Pid -> Pid
    end.
loop() ->
    receive
        {io_request, From, ReplyAs, _} -> From ! {io_reply, ReplyAs, ok}, loop();
        _ -> loop()
    end.
"#;

#[test]
fn boot_script_starts_selected_custom_user_once() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("boot-custom-user");
    let source = scratch.join("dream_boot_user_probe.erl");
    std::fs::write(&source, USER_SOURCE).unwrap();
    run(Command::new("timeout")
        .arg("30s")
        .arg(otp.join("bin/erlc"))
        .arg("-o")
        .arg(&*scratch)
        .arg(&source));
    let name = format!("dream_boot_user_{}", std::process::id());
    for (selectors, expected_log) in [
        (["-noshell", "-user", "dream_boot_user_probe"], "start\n"),
        (["-user", "dream_boot_user_probe", "-noshell"], ""),
    ] {
        for dream in [false, true] {
            let log = scratch.join(if dream { "dream.log" } else { "stock.log" });
            let _ = std::fs::remove_file(&log);
            let output = run(launcher(&otp, dream)
                .args(["-sname", &name, "-boot", "no_dot_erlang", "-pa"])
                .arg(&*scratch)
                .args(selectors)
                .args([
                    "-eval",
                    "timer:sleep(100),erlang:display(boot_evaluated),halt().",
                ])
                .env("DREAM_OTP_ROOT", &otp)
                .env("DREAM_BOOT_USER_LOG", &log));
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "boot_evaluated"
            );
            let actual_log = match std::fs::read_to_string(&log) {
                Ok(log) => log,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => panic!("read custom-user start log: {error}"),
            };
            assert_eq!(actual_log, expected_log);
        }
    }
}
