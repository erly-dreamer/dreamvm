//! End-to-end `erl -configfd` launcher differential.
//!
//! The descriptors are real inherited files, not paths rewritten as `-config`.
//! This pins the observable environment merge and the grouped
//! `init:get_argument(configfd)` value against the mise-pinned OTP runtime.
//! The same run checks arbitrary cache keys and a retained PID/reference graph.

#[allow(unused_imports)]
use crate::support;

use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

fn otp_erl() -> Option<PathBuf> {
    support::otp_root().map(|root| support::tool_bin(&root, "erl"))
}

fn run_with_config_descriptors(binary: &Path, prefix: &[&str]) -> (Output, String) {
    let directory = support::tempdir("configfd-launcher");
    let first_path = directory.join("first.config");
    let second_path = directory.join("second.config");
    std::fs::write(&first_path, "[{kernel, [{logger_level, warning}]}].\n")
        .expect("write first configuration");
    std::fs::write(&second_path, "[{kernel, [{logger_level, error}]}].\n")
        .expect("write second configuration");

    let first = std::fs::File::open(first_path).expect("open first configuration");
    let second = std::fs::File::open(second_path).expect("open second configuration");
    rustix::io::fcntl_setfd(&first, rustix::io::FdFlags::empty())
        .expect("make first descriptor inheritable");
    rustix::io::fcntl_setfd(&second, rustix::io::FdFlags::empty())
        .expect("make second descriptor inheritable");
    let first_fd = first.as_raw_fd();
    let second_fd = second.as_raw_fd();
    assert!(first_fd >= 3 && second_fd >= 3);

    let expression = concat!(
        "Key={configfd,make_ref()}, ",
        "Value={self(),make_ref(),#{nested=>[{shared,<<\"config\">>}],key=>Key}}, ",
        "ok=init:set_configfd(Key,Value), ",
        "Roundtrip=(init:get_configfd(Key)=:=Value), ",
        "Missing=(init:get_configfd({missing,make_ref()})=:=none), ",
        "io:format(\"arg=~p env=~p cache=~p missing=~p~n\",",
        "[init:get_argument(configfd),application:get_env(kernel, logger_level),Roundtrip,Missing]), ",
        "erlang:halt()."
    );
    let output = Command::new(binary)
        .args(prefix)
        .arg("-noshell")
        .arg("-configfd")
        .arg(first_fd.to_string())
        .arg(format!("{second_fd}.config"))
        .arg("-eval")
        .arg(expression)
        .env("RUST_LOG", "off")
        .output()
        .expect("run erl-compatible launcher");
    let expected = format!(
        "arg={{ok,[[\"{first_fd}\",\"{second_fd}.config\"]]}} env={{ok,error}} cache=true missing=true"
    );
    (output, expected)
}

#[test]
fn configfd_launcher_matches_otp_order_and_init_argument() {
    let (dream, dream_expected) = run_with_config_descriptors(&support::dream_bin(), &["erl"]);
    assert!(
        dream.status.success(),
        "DREAM failed: {:?}\n{}",
        dream.status,
        String::from_utf8_lossy(&dream.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&dream.stdout).trim(),
        dream_expected
    );

    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    let (reference, reference_expected) = run_with_config_descriptors(&otp, &[]);
    assert!(
        reference.status.success(),
        "OTP failed: {:?}\n{}",
        reference.status,
        String::from_utf8_lossy(&reference.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&reference.stdout).trim(),
        reference_expected
    );
}

/// init appends `.boot` to every `-boot` operand, so `-boot DIR/custom.boot`
/// reads `DIR/custom.boot.boot` (`init.erl` `get_boot/2`). The descriptor
/// configuration must resolve against that same file in both runtimes.
#[test]
fn configfd_resolves_a_suffixed_boot_operand_as_init_does() {
    let Some(root) = support::otp_root() else {
        eprintln!("skip OTP comparison: requires the mise-pinned Erlang");
        return;
    };
    let otp = support::tool_bin(&root, "erl");
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let directory = support::tempdir("configfd-suffixed-boot");
        std::fs::copy(
            root.join("bin/start.boot"),
            directory.join("custom.boot.boot"),
        )
        .expect("copy the pinned start.boot");
        let config_path = directory.join("empty.config");
        std::fs::write(&config_path, "[].\n").expect("write descriptor configuration");
        let config = std::fs::File::open(&config_path).expect("open descriptor configuration");
        rustix::io::fcntl_setfd(&config, rustix::io::FdFlags::empty())
            .expect("make descriptor inheritable");

        let mut command = Command::new(&binary);
        command
            .args(prefix)
            .arg("-boot")
            .arg(directory.join("custom.boot"))
            .args(["-noshell", "-configfd"])
            .arg(config.as_raw_fd().to_string())
            .args(["-eval", "io:format(\"BOOT_READY~n\"),erlang:halt()."])
            .env("RUST_LOG", "off");
        let run = support::run_bounded(command, Duration::from_secs(20));
        assert!(
            run.status.success() && run.stdout.contains("BOOT_READY"),
            "{} did not boot from custom.boot.boot: {:?}\nstdout:\n{}\nstderr:\n{}",
            binary.display(),
            run.status,
            run.stdout,
            run.stderr
        );
    }
}

// A launcher can wait before evaluating any BEAM expression. Keep that leg
// bounded independently of nextest, and retain both streams on a boot failure.
fn run_kernel_config(binary: &Path, prefix: &[&str], configs: &[&str], flags: &[&str]) -> Output {
    let directory = support::tempdir("kernel-config-launcher");
    let otp = otp_erl().expect("pinned OTP launcher");
    let root = otp.parent().unwrap().parent().unwrap();
    let epmd_port = dreamvm_test::toolchain::free_port();
    let _epmd = dreamvm_test::toolchain::SpawnedEpmd::start(root, epmd_port)
        .expect("start private epmd for synchronization");
    let mut command = Command::new(binary);
    command.args(prefix);
    let node_name = directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace('-', "_");
    command
        .args(["+S", "2:2", "-noshell", "-sname"])
        .arg(node_name);
    for (index, contents) in configs.iter().enumerate() {
        let path = directory.join(format!("kernel-{index}.config"));
        std::fs::write(&path, contents).expect("write kernel configuration");
        command.arg("-config").arg(path);
    }
    command
        .args(flags)
        .args(["-eval", "io:format(\"CONFIG_READY~n\"),erlang:halt()."]);
    command
        .env("RUST_LOG", "off")
        .env("DREAMVM_LOG", "off")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .current_dir(&directory);
    // A launcher that keeps waiting is part of the contract here: the deadline kills its
    // process group, and the caller sees the `SIGKILL`.
    let run = support::run_bounded(command, Duration::from_secs(20));
    Output {
        status: run.status,
        stdout: run.stdout.into_bytes(),
        stderr: run.stderr.into_bytes(),
    }
}

fn assert_kernel_ready(configs: &[&str], flags: &[&str]) {
    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(&binary, prefix, configs, flags);
        assert!(
            output.status.success(),
            "{} kernel boot failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            binary.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("CONFIG_READY"));
    }
}

#[test]
fn absent_sync_timeout_skips_node_list_validation() {
    assert_kernel_ready(&["[{kernel,[{sync_nodes_mandatory,not_a_list}]}]."], &[]);
}

#[test]
fn later_kernel_config_resets_sync_nodes_and_timeout() {
    assert_kernel_ready(
        &[
            "[{kernel,[{sync_nodes_timeout,0},{sync_nodes_mandatory,[missing@localhost]}]}].",
            "[{kernel,[{sync_nodes_timeout,infinity},{sync_nodes_mandatory,[]}]}].",
        ],
        &[],
    );
}

#[test]
fn command_kernel_environment_resets_file_sync_policy() {
    assert_kernel_ready(
        &["[{kernel,[{sync_nodes_timeout,1},{sync_nodes_mandatory,[missing@localhost]}]}]."],
        &[
            "-kernel",
            "sync_nodes_timeout",
            "infinity",
            "sync_nodes_mandatory",
            "[]",
        ],
    );
}

#[test]
fn file_epmd_value_validation_precedes_init_argument_conflict() {
    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    let root = otp.parent().unwrap().parent().unwrap();
    let port = dreamvm_test::toolchain::free_port();
    let _epmd = dreamvm_test::toolchain::SpawnedEpmd::start(root, port)
        .expect("start private epmd for kernel configuration");
    // Neither engine may fall back to erl_epmd and publish this named node.
    // The non-atom environment value wins over the simultaneous init option.
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let directory = support::tempdir("epmd-config-launcher");
        let path = directory.join("kernel.config");
        std::fs::write(&path, "[{kernel,[{epmd_module,42}]}].")
            .expect("write invalid module configuration");
        let output = support::output_bounded(
            Command::new(&binary)
                .args(prefix)
                .args(["+S", "2:2", "-noshell", "-sname", "kernel_config_probe"])
                .arg("-config")
                .arg(path)
                .args([
                    "-epmd_module",
                    "erl_epmd",
                    "-eval",
                    "io:format(\"CONFIG_READY~n\"),halt().",
                ])
                .env("ERL_EPMD_PORT", port.to_string())
                .env("RUST_LOG", "off")
                .env("DREAMVM_LOG", "off")
                .current_dir(&directory),
            Duration::from_secs(20),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} unexpectedly booted: {text}",
            binary.display()
        );
        assert!(
            text.contains("invalid_parameter_value"),
            "{} failed with wrong cause: {:?}\n{text}",
            binary.display(),
            output.status
        );
        assert!(!text.contains("CONFIG_READY"));
    }
}

fn assert_unnamed_registrar(config: &str, flags: &[&str], expression: &str, expected: &str) {
    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let root = otp_erl().unwrap();
        let root = root.parent().unwrap().parent().unwrap();
        let port = dreamvm_test::toolchain::free_port();
        let _epmd = dreamvm_test::toolchain::SpawnedEpmd::start(root, port)
            .expect("start private registrar probe epmd");
        let directory = support::tempdir("inert-epmd-config");
        let path = directory.join("kernel.config");
        std::fs::write(&path, config).unwrap();
        let output = support::output_bounded(
            Command::new(&binary)
                .args(prefix)
                .args(["+S", "2:2", "-noshell"])
                .arg("-config")
                .arg(path)
                .args(flags)
                .args(["-eval", expression])
                .env("ERL_EPMD_PORT", port.to_string())
                .env("RUST_LOG", "off")
                .current_dir(&directory),
            Duration::from_secs(20),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "{} failed: {:?}\n{text}",
            binary.display(),
            output.status
        );
        assert!(
            text.contains(expected),
            "{} missing {expected}:\n{text}",
            binary.display()
        );
    }
}

#[test]
fn unnamed_boot_does_not_consume_registrar_configuration() {
    for (config, flags) in [
        (
            "[{kernel,[{epmd_module,42}]}].",
            vec!["-epmd_module", "erl_epmd"],
        ),
        (
            "[{kernel,[{epmd_module,custom_epmd}]}].",
            vec!["-epmd_module", "erl_epmd"],
        ),
        (
            "[].",
            vec![
                "-kernel",
                "epmd_module",
                "custom_epmd",
                "-epmd_module",
                "erl_epmd",
            ],
        ),
    ] {
        assert_unnamed_registrar(
            config,
            &flags,
            "false=is_alive(),io:format(\"CONFIG_READY~n\"),halt().",
            "CONFIG_READY",
        );
    }
}

#[test]
fn enabled_sync_validation_checks_timeout_before_node_lists() {
    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(
            &binary,
            prefix,
            &[
                "[{kernel,[{sync_nodes_optional,bad_optional},{sync_nodes_mandatory,bad_mandatory},{sync_nodes_timeout,0}]}].",
            ],
            &[],
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} unexpectedly booted: {text}",
            binary.display()
        );
        assert!(
            text.contains("badopt") && text.contains("sync_nodes_timeout"),
            "{} wrong validation cause: {text}",
            binary.display()
        );
        assert!(!text.contains("CONFIG_READY"));
    }
}

#[test]
fn absent_sync_timeout_skips_missing_mandatory_nodes() {
    assert_kernel_ready(
        &["[{kernel,[{sync_nodes_mandatory,[missing@localhost]}]}]."],
        &[],
    );
}

#[test]
fn file_registrar_conflicts_with_init_argument_at_named_startup() {
    let Some(otp) = otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(
            &binary,
            prefix,
            &["[{kernel,[{epmd_module,erl_epmd}]}]."],
            &["-epmd_module", "erl_epmd"],
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} unexpectedly booted: {text}",
            binary.display()
        );
        assert!(
            text.contains("invalid_configuration"),
            "{} wrong conflict cause: {text}",
            binary.display()
        );
        assert!(!text.contains("CONFIG_READY"));
    }
}

#[test]
fn on_demand_distribution_validates_the_seeded_registrar_before_admission() {
    assert_unnamed_registrar(
        "[{kernel,[{epmd_module,42}]}].",
        &[],
        concat!(
            "{error,{{{invalid_parameter_value,epmd_module,42},_},_}}=Error=",
            "net_kernel:start([kernel_ondemand_probe,shortnames]),false=is_alive(),",
            "io:format(\"CONFIG_REJECTED ~tp~n\",[Error]),halt().",
        ),
        "invalid_parameter_value",
    );
}

#[test]
fn on_demand_registrar_failure_uses_live_environment_and_supervisor_result() {
    assert_unnamed_registrar(
        "[].",
        &[],
        r#"
        Caller=self(),put(registrar_probe,original),self()!unread,
        ok=application:set_env(kernel,epmd_module,#{original=>[42,<<"reason">>]}),
        {error,{{{invalid_parameter_value,epmd_module,#{original:=[42,<<"reason">>]}},
                  [{net_kernel,epmd_module,0,_},{erl_distribution,init,1,_}|_]},
                {child,undefined,net_sup_dynamic,{erl_distribution,start_link,[#{
                    name:=kernel_live_probe,supervisor:=net_sup_dynamic,clean_halt:=false}]},
                 permanent,false,1000,supervisor,[erl_distribution]}}}
            =net_kernel:start([kernel_live_probe,shortnames]),
        false=is_alive(),nonode@nohost=node(),undefined=whereis(net_sup),
        undefined=whereis(net_kernel),
        false=lists:keymember(net_sup_dynamic,1,supervisor:which_children(kernel_sup)),
        Caller=self(),original=get(registrar_probe),receive unread->ok after 0->error(lost_mail) end,
        io:format("LIVE_REGISTRAR_REJECTED~n"),halt().
    "#,
        "LIVE_REGISTRAR_REJECTED",
    );
}

#[test]
fn on_demand_registrar_conflict_retains_original_supervisor_failure() {
    assert_unnamed_registrar(
        "[].",
        &["-epmd_module", "erl_epmd"],
        r#"
        ok=application:set_env(kernel,epmd_module,erl_epmd),
        {error,{{{invalid_configuration,
                  "either -epmd_module or kernel epmd_module should be specified, not both"},
                 [{net_kernel,epmd_module,0,_},{erl_distribution,init,1,_}|_]},
                {child,undefined,net_sup_dynamic,{erl_distribution,start_link,[#{
                    name:=kernel_conflict_probe,supervisor:=net_sup_dynamic,clean_halt:=false}]},
                 permanent,false,1000,supervisor,[erl_distribution]}}}
            =net_kernel:start([kernel_conflict_probe,shortnames]),
        false=is_alive(),undefined=whereis(net_sup),undefined=whereis(net_kernel),
        false=lists:keymember(net_sup_dynamic,1,supervisor:which_children(kernel_sup)),
        io:format("LIVE_CONFLICT_REJECTED~n"),halt().
    "#,
        "LIVE_CONFLICT_REJECTED",
    );
}

#[test]
fn on_demand_start_returns_the_actual_supervisor_and_retires_its_child() {
    assert_unnamed_registrar(
        "[].",
        &[],
        r#"
        {ok,S1}=net_kernel:start([kernel_supervisor_probe,shortnames]),
        S1=whereis(net_sup),K1=whereis(net_kernel),true=is_pid(K1),false=(S1=:=K1),
        {net_sup_dynamic,S1,supervisor,[erl_distribution]}=
            lists:keyfind(net_sup_dynamic,1,supervisor:which_children(kernel_sup)),
        {error,{already_started,S1}}=net_kernel:start([kernel_supervisor_probe,shortnames]),
        C1=erlang:system_info(creation),
        M1=monitor(process,S1),MK1=monitor(process,K1),ok=net_kernel:stop(),
        receive {'DOWN',M1,process,S1,shutdown}->ok after 1000->error(supervisor_alive) end,
        receive {'DOWN',MK1,process,K1,shutdown}->ok after 1000->error(child_alive) end,
        undefined=whereis(net_sup),undefined=whereis(net_kernel),false=is_alive(),
        {ok,S2}=net_kernel:start([kernel_supervisor_probe,shortnames]),
        S2=whereis(net_sup),K2=whereis(net_kernel),true=is_pid(K2),
        false=(S2=:=S1),false=(K2=:=K1),true=(erlang:system_info(creation)=/=C1),
        ok=net_kernel:stop(),io:format("SUPERVISOR_LIFECYCLE~n"),halt().
    "#,
        "SUPERVISOR_LIFECYCLE",
    );
}

#[test]
fn on_demand_native_child_preserves_original_traced_start_admission() {
    assert_unnamed_registrar(
        "[].",
        &[],
        concat!(
            "MS=[{[{local,net_kernel},net_kernel,'$1',[]],",
            "lists:duplicate(129,{is_map,'$1'}),[{return_trace}]}], ",
            "_=erlang:trace_pattern({gen_server,start_link,4},MS,[local]), ",
            "_=erlang:trace(new,true,[call,return_to,{tracer,self()}]), ",
            "{ok,S}=net_kernel:start([kernel_traced_child_probe,shortnames]), ",
            "S=whereis(net_sup), K=whereis(net_kernel), true=(S=/=K), ",
            "Ref=erlang:trace_delivered(all), ",
            "receive {trace_delivered,all,Ref} -> ok end, ",
            "receive {trace,S,call,{gen_server,start_link,",
            "[{local,net_kernel},net_kernel,Init,[]]}} when is_map(Init) -> ok end, ",
            "receive {trace,S,return_from,{gen_server,start_link,4},{ok,K}} -> ok end, ",
            "receive {trace,S,return_to,{net_kernel,start_link,1}} -> ok end, ",
            "receive {trace,S,call,{gen_server,start_link,_}} -> error(duplicate_start) ",
            "after 0 -> ok end, ",
            "_=erlang:trace(new,false,[call,return_to]), ",
            "_=erlang:trace(S,false,[call,return_to]), ",
            "_=erlang:trace_pattern({gen_server,start_link,4},false,[local]), ",
            "ok=net_kernel:stop(), false=is_alive(), ",
            "io:format(\"TRACED_CHILD_ONCE~n\"),halt()."
        ),
        "TRACED_CHILD_ONCE",
    );
}

#[test]
fn on_demand_custom_registrar_matches_otp_reference() {
    let otp = otp_erl().expect("pinned OTP registrar oracle");
    let directory = support::tempdir("on-demand-registrar");
    std::fs::write(
        directory.join("on_demand_registrar_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("on_demand_registrar_probe"),
    )
    .unwrap();
    let common = concat!(
        "Me=self(),put(registrar_original,Me),self()!registrar_unread, ",
        "ok=application:set_env(kernel,epmd_module,on_demand_registrar_probe), ",
        "ok=application:set_env(kernel,registrar_observer,Me), ",
    );
    let reference = concat!(
        "{ok,S}=net_kernel:start([kernel_custom_probe,shortnames]), ",
        "S=whereis(net_sup),K=whereis(net_kernel),true=(S=/=K), ",
        "receive {registrar_start,S,R} -> true=is_pid(R) end, ",
        "receive {registrar_register,K} -> ok end, ",
        "M=monitor(process,R),ok=net_kernel:stop(), ",
        "receive {'DOWN',M,process,R,shutdown} -> ok end, ",
    );
    let end = concat!(
        "false=is_alive(),Me=self(),Me=get(registrar_original), ",
        "receive registrar_unread -> ok end, ",
        "receive {registrar_start,_,_} -> error(duplicate_registrar_start) after 0 -> ok end, ",
        "io:format(\"REGISTRAR_OWNER_BOUNDARY~n\"),halt()."
    );
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let expression = format!("{common}{reference}{end}");
        let output = support::output_bounded(
            Command::new(&binary)
                .args(prefix)
                .args(["+S", "2:2", "-noshell", "-pa"])
                .arg(&directory)
                .args(["-eval", &expression])
                .env("RUST_LOG", "off")
                .env("DREAMVM_LOG", "off")
                .current_dir(&directory),
            Duration::from_secs(20),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "{} failed: {:?}\n{text}",
            binary.display(),
            output.status
        );
        assert!(text.contains("REGISTRAR_OWNER_BOUNDARY"), "{text}");
    }
}

#[test]
fn enabled_sync_consumes_malformed_elements_and_improper_lists_like_otp() {
    let otp = otp_erl().expect("pinned OTP synchronization oracle");
    let cases = [
        ("mandatory", "[7]", "function_clause", "net_adm"),
        ("optional", "[7]", "function_clause", "net_adm"),
        ("mandatory", "[missing@localhost|bad_tail]", "badarg", "++"),
        (
            "optional",
            "[missing@localhost|bad_tail]",
            "function_clause",
            "foreach_1",
        ),
    ];
    // Qualify every pinned outcome before asking DREAM to agree.
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        for (kind, value, reason, frame) in cases {
            let config =
                format!("[{{kernel,[{{sync_nodes_timeout,100}},{{sync_nodes_{kind},{value}}}]}}].");
            let output = run_kernel_config(&binary, prefix, &[&config], &[]);
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                !output.status.success(),
                "{} accepted {kind} {value}: {text}",
                binary.display()
            );
            // Stock diagnostics pin the consuming cause. DREAM's launcher
            // currently renders boot reasons as character conses; only the
            // failed-start outcome is compared here.
            if prefix.is_empty() {
                assert!(
                    text.contains(reason) && text.contains(frame) && text.contains("kernel_config"),
                    "{} wrong consuming failure for {kind} {value}: {text}",
                    binary.display()
                );
            }
            assert!(!text.contains("CONFIG_READY"), "{text}");
            assert!(
                !text.contains("badopt"),
                "malformed elements are not parser badopt: {text}"
            );
        }
    }
}

#[test]
fn finite_sync_timeout_retains_original_mandatory_failure() {
    let otp = otp_erl().expect("pinned OTP synchronization oracle");
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(
            &binary,
            prefix,
            &["[{kernel,[{sync_nodes_timeout,100},{sync_nodes_mandatory,[missing@localhost]}]}]."],
            &[],
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} booted with missing mandatory peer: {text}",
            binary.display()
        );
        assert!(
            !prefix.is_empty()
                || text.contains("mandatory_nodes_down") && text.contains("missing@localhost"),
            "{} wrong failure: {text}",
            binary.display()
        );
        assert!(!text.contains("CONFIG_READY"), "{text}");
    }
}

#[test]
fn oversized_sync_timeout_fails_only_its_linked_timer_worker() {
    let otp = otp_erl().expect("pinned OTP synchronization oracle");
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(
            &binary,
            prefix,
            &[
                "[{kernel,[{sync_nodes_timeout,4294967296},{sync_nodes_mandatory,[missing@localhost]}]}].",
            ],
            &[],
        );
        assert!(
            output.status.signal() == Some(9) || output.status.code() == Some(137),
            "{} must remain blocked until its outer bound: {:?}",
            binary.display(),
            output.status
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} unexpectedly completed sync init: {text}",
            binary.display()
        );
        assert!(
            text.contains("timeout_value") && text.contains("send_timeout"),
            "{} lost original timer failure: {text}",
            binary.display()
        );
        assert!(
            !text.contains("CONFIG_READY")
                && !text.contains("badopt")
                && !text.contains("mandatory_nodes_down"),
            "worker failure must not settle the trapping barrier: {text}"
        );
    }
}

#[test]
fn infinite_optional_sync_keeps_boot_waiting_for_its_peer() {
    let otp = otp_erl().expect("pinned OTP synchronization oracle");
    for (binary, prefix) in [(otp, &[][..]), (support::dream_bin(), &["erl"][..])] {
        let output = run_kernel_config(
            &binary,
            prefix,
            &[
                "[{kernel,[{sync_nodes_timeout,infinity},{sync_nodes_optional,[missing@localhost]}]}].",
            ],
            &[],
        );
        assert!(
            output.status.signal() == Some(9) || output.status.code() == Some(137),
            "{} must remain blocked until its outer bound: {:?}",
            binary.display(),
            output.status
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "{} completed before optional peer joined: {text}",
            binary.display()
        );
        assert!(
            !text.contains("CONFIG_READY")
                && !text.contains("timeout_value")
                && !text.contains("mandatory_nodes_down"),
            "infinite wait acquired a timeout: {text}"
        );
    }
}

#[test]
fn sync_startup_uses_real_mandatory_and_optional_peer_readiness() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Stdio};
    // The peer's readiness line is read while it runs, so it is spawned directly
    // in its own process group rather than through the draining helpers. Dropping
    // it kills that group; the peer also halts itself after 20 s, so a test killed
    // before the drop cannot leave it running.
    struct Peer(Child);
    impl Drop for Peer {
        fn drop(&mut self) {
            if let Some(group) = rustix::process::Pid::from_raw(self.0.id() as i32) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let otp = otp_erl().expect("pinned OTP synchronization oracle");
    let root = otp.parent().unwrap().parent().unwrap();
    for (binary, prefix) in [(otp.clone(), &[][..]), (support::dream_bin(), &["erl"][..])] {
        for kind in ["mandatory", "optional"] {
            let directory = support::tempdir("kernel-sync-peer");
            let name = directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace('-', "_");
            let port = dreamvm_test::toolchain::free_port();
            let _epmd =
                dreamvm_test::toolchain::SpawnedEpmd::start(root, port).expect("private EPMD");
            let mut peer = Peer(
                Command::new(&otp)
                    .args(["+S", "1:1", "-noshell", "-sname"])
                    .arg(format!("peer_{name}"))
                    .args([
                        "-setcookie",
                        "sync_policy_cookie",
                        "-eval",
                        r#"io:format("SYNC_PEER=~p~n",[node()]),receive stop -> halt() after 20000 -> halt() end."#,
                    ])
                    .env("ERL_EPMD_PORT", port.to_string())
                    .current_dir(&directory)
                    .process_group(0)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .expect("start real sync peer"),
            );
            let mut line = String::new();
            let mut peer_stdout = BufReader::new(peer.0.stdout.take().unwrap());
            peer_stdout
                .read_line(&mut line)
                .expect("original peer readiness");
            let peer_name = line
                .trim()
                .strip_prefix("SYNC_PEER=")
                .expect("real peer node identity");
            let nodes = format!("[{peer_name}]");
            let key = format!("sync_nodes_{kind}");
            let expression = format!(
                r#"Me=self(),put(sync_original,Me),self()!sync_unread,{{ok,[Peer]}}=application:get_env(kernel,{key}),true=lists:member(Peer,nodes()),Me=self(),Me=get(sync_original),receive sync_unread -> ok end,io:format("SYNC_PEER_READY~n"),halt()."#
            );
            let output = support::output_bounded(
                Command::new(&binary)
                    .args(prefix)
                    .args(["+S", "2:2", "-noshell", "-sname"])
                    .arg(format!("target_{name}"))
                    .args([
                        "-setcookie",
                        "sync_policy_cookie",
                        "-kernel",
                        "sync_nodes_timeout",
                        "infinity",
                    ])
                    .arg(&key)
                    .arg(&nodes)
                    .args(["-eval", &expression])
                    .env("ERL_EPMD_PORT", port.to_string())
                    .env("DREAMVM_LOG", "off")
                    .env("RUST_LOG", "off")
                    .current_dir(&directory),
                Duration::from_secs(20),
            );
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.status.success() && text.contains("SYNC_PEER_READY"),
                "{} {kind} peer readiness failed: {:?} {text}",
                binary.display(),
                output.status
            );
        }
    }
}

// No -eval or -boot: this exercises the daemon startup owner rather than
// implicitly starting kernel through the erl launcher's boot script.
fn bare_sync_readiness(config: &str, expect_ready: Option<bool>) -> Output {
    bare_sync_readiness_with_peer(config, expect_ready, false, &[])
}

/// A bare daemon that must stay unready and print `evidence`. The observer
/// waits for that evidence instead of for a fixed window.
fn bare_sync_failure_output(config: &str, evidence: &[&str]) -> Output {
    bare_sync_readiness_with_peer(config, Some(false), false, evidence)
}

/// Upper bound on any wait for the daemon, well inside the nextest cap even
/// when a test starts several daemons in turn.
const BARE_DAEMON_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

fn bare_sync_readiness_with_peer(
    config: &str,
    expect_ready: Option<bool>,
    release_peer: bool,
    evidence: &[&str],
) -> Output {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let directory = support::tempdir("bare-kernel-sync");
    let otp = otp_erl().expect("pinned OTP synchronization tools");
    let epmd_port = dreamvm_test::toolchain::free_port();
    let _epmd = dreamvm_test::toolchain::SpawnedEpmd::start(
        otp.parent().unwrap().parent().unwrap(),
        epmd_port,
    )
    .expect("private daemon epmd");
    let path = directory.join("sys.config");
    std::fs::write(&path, config).expect("write bare daemon environment");
    let address: SocketAddr = format!("127.0.0.1:{}", dreamvm_test::toolchain::free_port())
        .parse()
        .unwrap();
    let name = format!(
        "{}@127.0.0.1",
        directory
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace('-', "_")
    );
    let mut child = Command::new(support::dream_bin())
        .args([
            "daemon",
            "--name",
            &name,
            "--cookie",
            "testcookie",
            "--healthz-addr",
            &address.to_string(),
            "--sys-config",
        ])
        .arg(path)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("RUST_LOG", "off")
        .env("DREAMVM_LOG", "off")
        .current_dir(&directory)
        .stdout(std::fs::File::create(directory.join("daemon.stdout")).unwrap())
        .stderr(std::fs::File::create(directory.join("daemon.stderr")).unwrap())
        .process_group(0)
        .spawn()
        .expect("start bare daemon");
    let deadline = Instant::now() + BARE_DAEMON_DEADLINE;
    let mut observed = None;
    let mut ready = false;
    let mut peer = None;
    let mut saw_waiting = false;
    let mut peer_connected = false;
    while Instant::now() < deadline {
        if child.try_wait().expect("daemon status").is_some() {
            break;
        }
        if let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(100)) {
            stream
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            if stream
                .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .is_ok()
            {
                let mut response = String::new();
                if stream.read_to_string(&mut response).is_ok() {
                    observed.get_or_insert_with(Instant::now);
                    ready = response.starts_with("HTTP/1.1 200");
                    if release_peer
                        && response.starts_with("HTTP/1.1 503")
                        && observed.is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
                    {
                        saw_waiting = true;
                        if peer.is_none() {
                            // Start the real peer only after original startup
                            // is visibly waiting. Its inbound connection emits
                            // the nodeup consumed by kernel_config.
                            peer = Some(
                                Command::new(&otp)
                                    .args([
                                        "+S",
                                        "1:1",
                                        "-noshell",
                                        "-name",
                                        "sync_release_peer@127.0.0.1",
                                        "-setcookie",
                                        "testcookie",
                                        "-eval",
                                    ])
                                    .arg(format!(
                                        "pong=net_adm:ping('{name}'),io:format(\"SYNC_PEER_CONNECTED~n\"),receive stop -> halt() end."
                                    ))
                                    .env("ERL_EPMD_PORT", epmd_port.to_string())
                                    .current_dir(&directory)
                                    .stdout(
                                        std::fs::File::create(directory.join("peer.stdout"))
                                            .unwrap(),
                                    )
                                    .stderr(
                                        std::fs::File::create(directory.join("peer.stderr"))
                                            .unwrap(),
                                    )
                                    .process_group(0)
                                    .spawn()
                                    .expect("start delayed real sync peer"),
                            );
                        }
                    }
                    peer_connected = std::fs::read_to_string(directory.join("peer.stdout"))
                        .is_ok_and(|text| text.lines().any(|line| line == "SYNC_PEER_CONNECTED"));
                    if ready && (!release_peer || peer.is_none() || peer_connected) {
                        break;
                    }
                }
            }
        }
        if expect_ready == Some(false) && observed.is_some() {
            if evidence.is_empty() {
                // Nothing to wait for: retain an observation window for a
                // prematurely completed optional-only barrier.
                if observed.is_some_and(|at| at.elapsed() >= Duration::from_secs(2)) {
                    break;
                }
            } else {
                let text = ["daemon.stdout", "daemon.stderr"]
                    .iter()
                    .map(|name| std::fs::read_to_string(directory.join(name)).unwrap_or_default())
                    .collect::<String>();
                if evidence.iter().all(|needle| text.contains(needle)) {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(mut peer) = peer {
        let pid = rustix::process::Pid::from_raw(peer.id() as i32).unwrap();
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        peer.wait().expect("retire delayed sync peer");
    }
    let exited = child.try_wait().expect("final daemon status").is_some();
    let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    // Boot errors may exceed a pipe buffer. Keep actual diagnostics in the
    // existing scratch directory while the readiness observer drives no I/O.
    let output = Output {
        status: child.wait().expect("retire bare daemon"),
        stdout: std::fs::read(directory.join("daemon.stdout")).unwrap(),
        stderr: std::fs::read(directory.join("daemon.stderr")).unwrap(),
    };
    if release_peer {
        assert!(
            saw_waiting && peer_connected,
            "bare startup must wait for its connected original peer: stdout={} stderr={}",
            std::fs::read_to_string(directory.join("peer.stdout")).unwrap_or_default(),
            std::fs::read_to_string(directory.join("peer.stderr")).unwrap_or_default()
        );
    }
    if let Some(expected) = expect_ready {
        assert!(
            observed.is_some(),
            "health listener never answered: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !exited,
            "daemon exited during synchronization: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            ready,
            expected,
            "bare daemon readiness differs: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    } else {
        assert!(
            exited && !output.status.success() && !ready,
            "invalid startup must fail without readiness: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    output
}

#[test]
fn bare_daemon_optional_infinity_retains_original_kernel_wait() {
    bare_sync_readiness(
        "[{kernel,[{sync_nodes_timeout,infinity},{sync_nodes_optional,[missing@localhost]}]}].",
        Some(false),
    );
}

#[test]
fn bare_daemon_absent_sync_timeout_bypasses_unused_configuration() {
    bare_sync_readiness("[{kernel,[{sync_nodes_optional,[7]}]}].", Some(true));
}

#[test]
fn bare_daemon_oversized_timer_retains_original_worker_failure() {
    let output = bare_sync_failure_output(
        "[{kernel,[{sync_nodes_timeout,4294967296},{sync_nodes_mandatory,[missing@localhost]}]}].",
        &["timeout_value", "send_timeout"],
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.contains("timeout_value") && text.contains("send_timeout"),
        "{text}"
    );
}

#[test]
fn original_kernel_child_preserves_structured_sync_failures() {
    // Use the real supervisor's child admission, so kernel_config reads the
    // original kernel application environment and returns structured causes.
    let expression = r#"
        Check = fun(Kind,Value,Expected,M,F) ->
            ok=application:set_env(kernel,sync_nodes_timeout,50),
            ok=application:set_env(kernel,sync_nodes_mandatory,[]),
            ok=application:set_env(kernel,sync_nodes_optional,[]),
            ok=application:set_env(kernel,Kind,Value),
            {error,{{Expected,Stack},_}}=supervisor:start_child(kernel_sup,
                #{id=>sync_probe,start=>{kernel_config,start_link,[]},restart=>temporary}),
            true=lists:any(fun({Mod,Fun,_,_})-> Mod=:=M andalso Fun=:=F end,Stack),
            true=lists:any(fun({Mod,_,_,_})-> Mod=:=kernel_config end,Stack)
        end,
        Check(sync_nodes_mandatory,[7],function_clause,net_adm,ping),
        Check(sync_nodes_optional,[7],function_clause,net_adm,ping),
        Check(sync_nodes_mandatory,[missing@localhost|bad_tail],badarg,erlang,'++'),
        Check(sync_nodes_optional,[missing@localhost|bad_tail],function_clause,lists,foreach_1),
        ok=application:set_env(kernel,sync_nodes_optional,[]),
        ok=application:set_env(kernel,sync_nodes_mandatory,[missing@localhost]),
        {error,{{mandatory_nodes_down,[missing@localhost]},_}}=
            supervisor:start_child(kernel_sup,
                #{id=>sync_probe,start=>{kernel_config,start_link,[]},restart=>temporary}),
        io:format("SYNC_CAUSES=true~n"),erlang:halt().
    "#;
    for (binary, prefix) in [
        (otp_erl().expect("pinned OTP child oracle"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ] {
        let directory = support::tempdir("kernel-sync-child");
        let output = support::output_bounded(
            Command::new(&binary)
                .args(prefix)
                .args(["+S", "2:2", "-noshell", "-eval", expression])
                .current_dir(&directory)
                .env("RUST_LOG", "off")
                .env("DREAMVM_LOG", "off"),
            Duration::from_secs(15),
        );
        assert!(
            output.status.success(),
            "{} failed: stdout={} stderr={}",
            binary.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line == "SYNC_CAUSES=true")
        );
    }
}

#[test]
fn bare_daemon_sync_failure_is_consumed_by_original_kernel_child() {
    for (kind, value) in [
        ("mandatory", "[7]"),
        ("optional", "[7]"),
        ("mandatory", "[missing@localhost|bad_tail]"),
        ("optional", "[missing@localhost|bad_tail]"),
        ("mandatory", "[missing@localhost]"),
    ] {
        bare_sync_readiness(
            &format!("[{{kernel,[{{sync_nodes_timeout,100}},{{sync_nodes_{kind},{value}}}]}}]."),
            None,
        );
    }
}

#[test]
fn bare_daemon_finite_optional_timeout_reaches_readiness() {
    bare_sync_readiness(
        "[{kernel,[{sync_nodes_timeout,100},{sync_nodes_optional,[missing@localhost]}]}].",
        Some(true),
    );
}

#[test]
fn bare_daemon_original_kernel_wait_releases_on_real_peer_nodeup() {
    for kind in ["mandatory", "optional"] {
        bare_sync_readiness_with_peer(
            &format!(
                "[{{kernel,[{{sync_nodes_timeout,infinity}},{{sync_nodes_{kind},['sync_release_peer@127.0.0.1']}}]}}]."
            ),
            Some(true),
            true,
            &[],
        );
    }
}
