//! The namespaced `erl` launcher: version, emulator selection, epmd handling, and its compile and `-s` modes.

#[allow(unused_imports)]
use crate::support;

use assert_cmd::Command;
use predicates::prelude::*;
use support::cli::dreamvm_cli;

#[test]
fn namespaced_erl_version_identifies_dream_and_the_compatible_otp_release() {
    for version_arg in ["-version", "--version", "-V"] {
        dreamvm_cli()
            .args(["erl", version_arg])
            .assert()
            .success()
            .stdout(predicate::str::starts_with("DREAM emulator version "))
            .stdout(predicate::str::contains("(OTP-"))
            .stdout(predicate::str::contains(" compatible)"))
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn namespaced_erl_accepts_its_canonical_emulator_selection() {
    let emu_type = dreamvm_host_runtime::config::compiled_emulator_type();
    let emu_flavor = if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        "jit"
    } else {
        "emu"
    };
    dreamvm_cli()
        .args([
            "erl",
            "-emu_type",
            emu_type,
            "-emu_flavor",
            "smp",
            "-noshell",
            "-eval",
            concat!(
                "io:format(\"emu=~p~n\", [{erlang:system_info(emu_type), erlang:system_info(emu_flavor)}]), ",
                "io:format(\"build=~p~n\", [{erlang:system_info(build_type), erlang:system_info(debug_compiled), erlang:system_info(lock_checking)}]), ",
                "CpuDetected = erlang:system_info({cpu_topology,detected}), CpuBefore = erlang:system_info(cpu_topology), ",
                "CpuAuthored = [{processor,[],[{core,[{thread,{logical,9}},{thread,{logical,2}}]}]}], ",
                "CpuNormalized = [{processor,[{thread,{logical,9}},{thread,{logical,2}}]}], ",
                "CpuPrior = erlang:system_flag(cpu_topology,CpuAuthored), ",
                "CpuRead = {CpuPrior =:= CpuBefore, erlang:system_info(cpu_topology) =:= CpuNormalized, ",
                "erlang:system_info({cpu_topology,used}) =:= CpuNormalized, erlang:system_info({cpu_topology,defined}) =:= CpuNormalized, ",
                "erlang:system_info({cpu_topology,detected}) =:= CpuDetected}, ",
                "CpuBadQuery = fun(Q) -> try erlang:system_info(Q), false catch error:badarg -> true end end, ",
                "CpuQueries = lists:all(CpuBadQuery,[{cpu_topology},{cpu_topology,used,extra},{cpu_topology,bogus},{cpu_topology,42},defined_cpu_topology,cpu_topology_used,cpu_topology_detected,cpu_topology_defined]), ",
                "CpuBadFlag = fun(V) -> try erlang:system_flag(cpu_topology,V), false catch error:badarg -> erlang:system_info({cpu_topology,defined}) =:= CpuNormalized end end, ",
                "CpuInvalid = lists:all(CpuBadFlag,[[],[{processor,{logical,-1}}],[{processor,{logical,65536}}], ",
                "[{processor,[{thread,{logical,7}},{thread,{logical,7}}]}],[{processor,[{logical,7},{logical,8}]}], ",
                "[{processor,[info],{logical,1}}],[{processor,{core,{processor,{logical,1}}}}],[{processor,{logical,1}}|bad_tail], ",
                "[{logical,0}],[{core,[{logical,0}]}],{core,{logical,0}},{core,{logical,[],0}}]), ",
                "CpuResetPrior = erlang:system_flag(cpu_topology,undefined), ",
                "CpuReset = {CpuResetPrior =:= CpuNormalized, erlang:system_info({cpu_topology,defined}) =:= undefined, erlang:system_info(cpu_topology) =:= CpuDetected}, ",
                "io:format(\"cpu=~0p~n\", [{CpuRead,CpuQueries,CpuInvalid,CpuReset}]), halt().",
            ),
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "emu={{{emu_type},{emu_flavor}}}"
        )))
        .stdout(predicate::str::contains(format!(
            "build={{{emu_type},{},false}}",
            if emu_type == "debug" { "true" } else { "false" },
        )))
        .stdout(predicate::str::contains(
            "cpu={{true,true,true,true,true},true,true,{true,true,true}}",
        ))
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_erl_rejects_an_unavailable_emulator_variant_clearly() {
    let available_type = dreamvm_host_runtime::config::compiled_emulator_type();
    let unavailable_type = if available_type == "debug" {
        "opt"
    } else {
        "debug"
    };
    dreamvm_cli()
        .args(["erl", "-emu_type", unavailable_type, "-noshell"])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(format!(
            "DREAM provides '-emu_type {available_type} -emu_flavor smp'"
        )));
}

// Failed distribution startup (such as `-start_epmd false` without an external
// daemon) fails early in protocol startup like stock `erl` and must never
// proceed into user `-eval` expressions.
fn assert_failed_named_boot_report(stdout: &[u8], _node: &str) {
    let stdout = String::from_utf8_lossy(stdout);
    assert!(
        !stdout.contains("FAILED_BOOT_EVAL_RAN"),
        "failed distribution startup must not execute user eval: {stdout}"
    );
}

#[test]
fn namespaced_erl_start_epmd_false_requires_an_external_daemon() {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);

    let assertion = dreamvm_cli()
        .args([
            "erl",
            "-start_epmd",
            "false",
            "-sname",
            "dream_start_epmd_false",
            "-noshell",
            "-eval",
            "io:format(\"FAILED_BOOT_EVAL_RAN~n\"), halt().",
        ])
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        // Pinned OTP 29.0.5: the boot's `net_kernel` (`clean_halt`) prints the
        // registrar's failure to stdout and halts with status 1
        // (`net_kernel:register_error/3`, `start_protos/4`).
        .code(1)
        .stdout(predicate::str::contains(
            "Protocol 'inet_tcp': register/listen error: econnrefused",
        ));
    assert_failed_named_boot_report(&assertion.get_output().stdout, "dream_start_epmd_false");
}

#[test]
fn namespaced_erl_no_epmd_does_not_fall_back_to_native_distribution() {
    // The real supervisor owns both the error graph and its diagnostics.
    // Successful native fallback must not replace the failed original child.
    let expression = r#"
        Result = net_kernel:start([dream_no_epmd_dynamic, shortnames]),
        Expected = case Result of
            {error, {{shutdown, {failed_to_start_child, net_kernel,
                                {'EXIT', nodistribution}}},
                     {child, undefined, net_sup_dynamic,
                      {erl_distribution, start_link,
                       [#{name := dream_no_epmd_dynamic,
                          supervisor := net_sup_dynamic}]},
                      permanent, false, 1000, supervisor, [erl_distribution]}}} -> true;
            _ -> false
        end,
        io:format("NO_EPMD_RESULT=~p~n",
                  [{Expected, is_alive(), whereis(net_kernel), whereis(net_sup)}]),
        halt().
    "#;
    let mut dream = dreamvm_cli();
    dream.arg("erl");
    let mut commands = vec![dream];
    if let Some(otp_root) = support::otp_root() {
        commands.push(Command::new(support::tool_bin(&otp_root, "erl")));
    }
    for mut command in commands {
        let assertion = command
            .args([
                "-no_epmd",
                "-proto_dist",
                "inet_tcp",
                "-noshell",
                "-eval",
                expression,
            ])
            .env("ERL_FLAGS", "+S 2:2")
            .timeout(std::time::Duration::from_secs(30))
            .assert()
            .success()
            .stderr(predicate::str::is_empty());
        let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
        let rows: Vec<_> = stdout
            .lines()
            .filter(|line| line.starts_with("NO_EPMD_RESULT="))
            .collect();
        assert_eq!(
            rows,
            ["NO_EPMD_RESULT={true,false,undefined,undefined}"],
            "original supervisor refusal and absent publication: {stdout}"
        );
    }
}

#[test]
fn namespaced_erl_no_epmd_rejects_named_native_distribution_clearly() {
    dreamvm_cli()
        .args([
            "erl",
            "-no_epmd",
            "-proto_dist",
            "custom_dist",
            "-sname",
            "dream_no_epmd_named",
            "-noshell",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "requires an alternative distribution carrier; DREAM's native distribution currently uses EPMD",
        ));
}

#[cfg(unix)]
#[test]
fn namespaced_erl_epmd_runs_only_for_a_named_node_and_never_hides_failure() {
    let state = support::tempdir("erl-custom-epmd");
    let marker = state.join("started");
    let command = support::executable_tempfile(
        "custom-epmd",
        ".sh",
        "#!/bin/sh\nprintf started > \"$DREAMVM_EPMD_MARKER\"\n",
    );
    let command = command.to_string_lossy().into_owned();

    dreamvm_cli()
        .args(["erl", "-epmd", &command, "-noshell", "-eval", "halt()."])
        .env("DREAMVM_EPMD_MARKER", &marker)
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::is_empty());
    assert!(
        !marker.exists(),
        "erlexec does not start EPMD for an unnamed VM"
    );

    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);
    let assertion = dreamvm_cli()
        .args([
            "erl",
            "-epmd",
            &command,
            "-start_epmd",
            "false",
            "-sname",
            "dream_custom_epmd_disabled",
            "-noshell",
            "-eval",
            "io:format(\"FAILED_BOOT_EVAL_RAN~n\"), halt().",
        ])
        .env("DREAMVM_EPMD_MARKER", &marker)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        // Pinned the pinned OTP, as for `-start_epmd false` without `-epmd`: the boot's
        // `net_kernel` prints the registrar's failure to stdout and halts with status 1.
        .code(1)
        .stdout(predicate::str::contains(
            "Protocol 'inet_tcp': register/listen error: econnrefused",
        ));
    assert_failed_named_boot_report(&assertion.get_output().stdout, "dream_custom_epmd_disabled");
    assert!(
        !marker.exists(),
        "-start_epmd false suppresses the custom startup command"
    );

    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused EPMD port");
    let epmd_port = listener.local_addr().expect("reserved address").port();
    drop(listener);

    let assertion = dreamvm_cli()
        .args([
            "erl",
            "-epmd",
            &command,
            "-sname",
            "dream_custom_epmd",
            "-noshell",
            "-eval",
            "io:format(\"FAILED_BOOT_EVAL_RAN~n\"), halt().",
        ])
        .env("DREAMVM_EPMD_MARKER", &marker)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        // Pinned the pinned OTP: erlexec runs the custom command, which starts no EPMD, so
        // the boot's `net_kernel` reports the registrar's failure and halts with status 1.
        .code(1)
        .stdout(predicate::str::contains(
            "Protocol 'inet_tcp': register/listen error: econnrefused",
        ));
    assert_failed_named_boot_report(&assertion.get_output().stdout, "dream_custom_epmd");
    assert_eq!(
        std::fs::read_to_string(marker).expect("custom EPMD command must run"),
        "started"
    );
}

#[test]
fn namespaced_erl_make_compiles_and_ignores_later_arguments() {
    let project = support::tempdir("erl-make");
    std::fs::write(
        project.join("alpha.erl"),
        "-module(alpha).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");

    dreamvm_cli()
        .current_dir(&project)
        .args([
            "erl",
            "-make",
            "-eval",
            "io:format(\"MAKE_DID_NOT_IGNORE_THE_REST~n\")",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::contains("Recompile: alpha"))
        .stdout(predicate::str::contains("MAKE_DID_NOT_IGNORE_THE_REST").not())
        .stderr(predicate::str::is_empty());

    assert!(project.join("alpha.beam").is_file());
}

#[test]
fn namespaced_erl_compile_compiles_the_named_files() {
    let project = support::tempdir("erl-compile");
    std::fs::write(
        project.join("beta.erl"),
        "-module(beta).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");

    dreamvm_cli()
        .current_dir(&project)
        .args(["erl", "-compile", "beta.erl"])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::is_empty());

    assert!(project.join("beta.beam").is_file());
}

#[test]
fn namespaced_erl_terminal_s_forwards_every_remaining_argument() {
    let project = support::tempdir("erl-terminal-s");
    std::fs::write(
        project.join("terminal_s_probe.erl"),
        "-module(terminal_s_probe).\n\
         -export([main/1]).\n\
         main(Args) -> io:format(\"args=~p~n\", [Args]), halt().\n",
    )
    .expect("write Erlang source");
    dreamvm_cli()
        .current_dir(&project)
        .args(["erlc", "terminal_s_probe.erl"])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success();

    dreamvm_cli()
        .args([
            "erl",
            "-pa",
            project.to_str().expect("UTF-8 temp path"),
            "-S",
            "terminal_s_probe",
            "main",
            "one",
            "--",
            "-two",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .success()
        .stdout("args=[\"one\",\"--\",\"-two\"]\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn namespaced_erl_terminal_s_without_a_module_matches_erlexec_failure() {
    dreamvm_cli()
        .args(["erl", "-S"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(
            "Error! The -S option must be followed by at least a module to start, such as \
             `-S Module` or `-S Module Function` to start with a function.\r\n\r\n",
        );
}
