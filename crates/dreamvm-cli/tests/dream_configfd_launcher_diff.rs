//! End-to-end `erl -configfd` launcher differential.
//!
//! The descriptors are real inherited files, not paths rewritten as `-config`.
//! This pins the observable environment merge and the grouped
//! `init:get_argument(configfd)` value against the mise-pinned OTP runtime.
//! The same run checks arbitrary cache keys and a retained PID/reference graph.

#![cfg(unix)]

mod support;

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dream_bin() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(
        binary.is_file(),
        "DREAM binary missing: {}",
        binary.display()
    );
    binary
}

fn mise_otp_erl() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let binary = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5/bin/erl");
    binary.is_file().then_some(binary)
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
    let (dream, dream_expected) = run_with_config_descriptors(&dream_bin(), &["erl"]);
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

    let Some(otp) = mise_otp_erl() else {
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

// A launcher can wait before evaluating any BEAM expression. Keep that leg
// bounded independently of nextest, and retain both streams on a boot failure.
fn run_kernel_config(binary: &Path, prefix: &[&str], configs: &[&str], flags: &[&str]) -> Output {
    let directory = support::tempdir("kernel-config-launcher");
    let otp = mise_otp_erl().expect("pinned OTP launcher");
    let root = otp.parent().unwrap().parent().unwrap();
    let epmd_port = dreamvm_test_toolchain::free_port();
    let _epmd = dreamvm_test_toolchain::SpawnedEpmd::start(root, epmd_port)
        .expect("start private epmd for synchronization");
    let mut command = Command::new("timeout");
    command
        .args(["--signal=KILL", "20s"])
        .arg(binary)
        .args(prefix);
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
        .env("DREAM_LOG", "off")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .current_dir(&directory)
        .output()
        .expect("run bounded kernel configuration launcher")
}

fn assert_kernel_ready(configs: &[&str], flags: &[&str]) {
    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (dream_bin(), &["erl"][..])] {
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
    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    let root = otp.parent().unwrap().parent().unwrap();
    let port = dreamvm_test_toolchain::free_port();
    let _epmd = dreamvm_test_toolchain::SpawnedEpmd::start(root, port)
        .expect("start private epmd for kernel configuration");
    // Neither engine may fall back to erl_epmd and publish this named node.
    // The non-atom environment value wins over the simultaneous init option.
    for (binary, prefix) in [(otp, &[][..]), (dream_bin(), &["erl"][..])] {
        let directory = support::tempdir("epmd-config-launcher");
        let path = directory.join("kernel.config");
        std::fs::write(&path, "[{kernel,[{epmd_module,42}]}].")
            .expect("write invalid module configuration");
        let output = Command::new("timeout")
            .args(["--signal=KILL", "20s"])
            .arg(&binary)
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
            .env("DREAM_LOG", "off")
            .current_dir(&directory)
            .output()
            .expect("run bounded named launcher");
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
    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (dream_bin(), &["erl"][..])] {
        let root = mise_otp_erl().unwrap();
        let root = root.parent().unwrap().parent().unwrap();
        let port = dreamvm_test_toolchain::free_port();
        let _epmd = dreamvm_test_toolchain::SpawnedEpmd::start(root, port)
            .expect("start private registrar probe epmd");
        let directory = support::tempdir("inert-epmd-config");
        let path = directory.join("kernel.config");
        std::fs::write(&path, config).unwrap();
        let output = Command::new("timeout")
            .args(["--signal=KILL", "20s"])
            .arg(&binary)
            .args(prefix)
            .args(["+S", "2:2", "-noshell"])
            .arg("-config")
            .arg(path)
            .args(flags)
            .args(["-eval", expression])
            .env("ERL_EPMD_PORT", port.to_string())
            .env("RUST_LOG", "off")
            .current_dir(&directory)
            .output()
            .unwrap();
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
    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (dream_bin(), &["erl"][..])] {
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
    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    for (binary, prefix) in [(otp, &[][..]), (dream_bin(), &["erl"][..])] {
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
        "{error,_}=net_kernel:start([kernel_ondemand_probe,shortnames]),false=is_alive(),io:format(\"CONFIG_REJECTED~n\"),halt().",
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
fn on_demand_custom_registrar_keeps_supervisor_identity_and_refuses_native_fallback() {
    let otp = mise_otp_erl().expect("pinned OTP registrar oracle");
    let directory = support::tempdir("on-demand-registrar");
    std::fs::write(
        directory.join("on_demand_registrar_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_demand_registrar_probe"),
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
    let native = concat!(
        "{error,{{shutdown,{failed_to_start_child,net_kernel,{'EXIT',nodistribution}}},_}}",
        "=net_kernel:start([kernel_custom_probe,shortnames]), ",
        "receive {registrar_start,S,R} -> true=is_pid(S),true=is_pid(R), ",
        "false=is_process_alive(S),false=is_process_alive(R) end, ",
        "undefined=whereis(net_sup),undefined=whereis(net_kernel), ",
        "receive {registrar_register,_} -> error(silent_custom_fallback) after 0 -> ok end, ",
    );
    let end = concat!(
        "false=is_alive(),Me=self(),Me=get(registrar_original), ",
        "receive registrar_unread -> ok end, ",
        "receive {registrar_start,_,_} -> error(duplicate_registrar_start) after 0 -> ok end, ",
        "io:format(\"REGISTRAR_OWNER_BOUNDARY~n\"),halt()."
    );
    for (binary, prefix, body) in [
        (otp, &[][..], reference),
        (dream_bin(), &["erl"][..], native),
    ] {
        let expression = format!("{common}{body}{end}");
        let output = Command::new("timeout")
            .args(["--signal=KILL", "20s"])
            .arg(&binary)
            .args(prefix)
            .args(["+S", "2:2", "-noshell", "-pa"])
            .arg(&directory)
            .args(["-eval", &expression])
            .env("RUST_LOG", "off")
            .env("DREAM_LOG", "off")
            .current_dir(&directory)
            .output()
            .unwrap();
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
