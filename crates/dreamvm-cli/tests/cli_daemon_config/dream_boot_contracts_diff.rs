//! Launch flags, installation root, and custom-user startup use one boot state.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use support::{dream_bin, otp_root, tempdir};

fn run(command: &mut Command) -> Output {
    let output = support::output_bounded(command, Duration::from_secs(30));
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
    let mut command = if dream {
        let mut command = Command::new(dream_bin());
        command.arg("erl");
        command
    } else {
        Command::new(otp.join("bin/erl"))
    };
    command.args(["+S", "1"]);
    command.env_remove("DREAMVM_OTP_ROOT");
    // Every fixture here pins an exact boot argument set, so ambient emulator
    // flag sources must not reach the child through this shared launcher.
    command.env_remove("ERL_FLAGS");
    command.env_remove("ERL_AFLAGS");
    command.env_remove("ERL_ZFLAGS");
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
            .env("DREAMVM_OTP_ROOT", &otp));
        outputs.push(String::from_utf8(output.stdout).unwrap());
    }
    assert_eq!(
        outputs[0].trim(),
        format!("{{boot,{{ok,[[\"{name}\"]]}},error,\"dream.example\"}}")
    );
    assert_eq!(outputs[1].trim(), outputs[0].trim());
}

#[test]
fn named_boot_uses_the_original_supervised_kernel_child() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_supervision_{}", std::process::id());
    let expression = "P=whereis(net_kernel),{net_kernel,P,worker,_}=lists:keyfind(net_kernel,1,supervisor:which_children(net_sup)),{links,L}=process_info(P,links),erlang:display({is_pid(P),lists:member(whereis(net_sup),L),net_kernel:stop()}),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{true,true,{error,not_allowed}}"
        );
    }
}

#[test]
fn kernel_state_reports_the_original_startup_origin() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_origin_{}", std::process::id());
    for named in [false, true] {
        let expression = if named {
            "S=net_kernel:get_state(),erlang:display({maps:get(started,S),maps:get(name_type,S)}),halt()."
        } else {
            "{ok,_}=net_kernel:start([dream_dynamic_origin,shortnames]),S=net_kernel:get_state(),erlang:display({maps:get(started,S),maps:get(name_type,S)}),ok=net_kernel:stop(),halt()."
        };
        for dream in [false, true] {
            let mut command = launcher(&otp, dream);
            if named {
                command.args(["-sname", &name]);
            }
            let output = run(command
                .args(["-noshell", "-boot", "no_dot_erlang", "-eval", expression])
                .env("DREAMVM_OTP_ROOT", &otp));
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                if named {
                    "{static,static}"
                } else {
                    "{dynamic,static}"
                },
                "named={named}, dream={dream}"
            );
        }
    }
}

#[test]
fn named_auth_and_bif_queries_share_cookie_updates() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_cookie_{}", std::process::id());
    let expression = "true=erlang:set_cookie(cookie_one),A=auth:get_cookie(),true=auth:set_cookie(cookie_two),B=erlang:get_cookie(),true=erlang:set_cookie('peer@host',peer_one),C=auth:get_cookie('peer@host'),true=auth:set_cookie('peer@host',peer_two),D=erlang:get_cookie('peer@host'),true=auth:set_cookie(''),E=erlang:get_cookie(),erlang:display({A,B,C,D,E}),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "boot_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{cookie_one,cookie_two,peer_one,peer_two,''}"
        );
    }
}

#[test]
fn named_auth_commits_original_cookie_seed_and_sync() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_cookie_seed_{}@127.0.0.1", std::process::id());
    let expression = "A=erlang:get_cookie(),B=auth:get_cookie(),C=auth:get_cookie('empty@host'),D=auth:get_cookie('duplicate@host'),true=auth:set_cookie(next_default),E=gen_server:call(auth,{get_cookie,node()}),erlang:display({A,B,C,D,E}),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-name",
                &name,
                "-setcookie",
                "boot_cookie",
                "-setcookie",
                &name,
                "promoted_cookie",
                "-setcookie",
                "empty@host",
                "",
                "-setcookie",
                "duplicate@host",
                "first",
                "-setcookie",
                "duplicate@host",
                "second",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{promoted_cookie,promoted_cookie,'',promoted_cookie,next_default}"
        );
    }
}

#[test]
fn named_auth_restart_reinitializes_original_cookie_inputs() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_auth_restart_{}", std::process::id());
    let expression = "true=erlang:set_cookie(changed_cookie),true=auth:set_cookie('initial@host',changed_peer),true=auth:set_cookie('runtime@host',runtime_peer),Before=auth:get_cookie(),ok=supervisor:terminate_child(net_sup,auth),Absent={auth:get_cookie(),erlang:get_cookie()}, {ok,_}=supervisor:restart_child(net_sup,auth),erlang:display({Before,Absent,erlang:get_cookie(),auth:get_cookie('initial@host'),auth:get_cookie('runtime@host')}),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "original_cookie",
                "-setcookie",
                "initial@host",
                "initial_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{changed_cookie,{nocookie,nocookie},original_cookie,initial_cookie,original_cookie}"
        );
    }
}

#[test]
fn named_auth_reloads_original_cookie_file_on_restart() {
    use std::os::unix::fs::PermissionsExt;
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("boot-auth-cookie-file");
    for dream in [false, true] {
        let home = scratch.join(if dream { "dream" } else { "stock" });
        std::fs::create_dir(&home).unwrap();
        let cookie_file = home.join(".erlang.cookie");
        std::fs::write(&cookie_file, "original_cookie\n").unwrap();
        std::fs::set_permissions(&cookie_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let expression = format!(
            "Before=erlang:get_cookie(),ok=file:write_file({:?},<<\"replacement_cookie\n\">>),ok=supervisor:terminate_child(net_sup,auth),Absent=erlang:get_cookie(),{{ok,_}}=supervisor:restart_child(net_sup,auth),erlang:display({{Before,Absent,erlang:get_cookie()}}),halt().",
            cookie_file.to_str().unwrap()
        );
        let name = format!("dream_boot_auth_file_{}_{}", std::process::id(), dream);
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                &expression,
            ])
            .env("HOME", &home)
            .env_remove("ERL_COOKIE")
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{original_cookie,nocookie,replacement_cookie}"
        );
    }
}

#[test]
fn failed_auth_initialization_retires_original_cookie_owner() {
    use std::os::unix::fs::PermissionsExt;
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("boot-auth-failed-init");
    for dream in [false, true] {
        let home = scratch.join(if dream { "dream" } else { "stock" });
        std::fs::create_dir(&home).unwrap();
        let cookie_file = home.join(".erlang.cookie");
        std::fs::write(&cookie_file, "original_cookie\n").unwrap();
        std::fs::set_permissions(&cookie_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let expression = format!(
            "original_cookie=erlang:get_cookie(),A0=whereis(auth),ok=file:write_file({:?},<<>>),ok=supervisor:terminate_child(net_sup,auth),R=supervisor:restart_child(net_sup,auth),Dead=is_process_alive(A0)=:=false,Rejected=case R of {{error,{{\"Too short cookie string\",_}}}}->true; _->false end,Retired=whereis(auth),erlang:display({{auth_init_failure,Dead,Rejected,Retired,auth:get_cookie(),erlang:get_cookie()}}),halt().",
            cookie_file.to_str().unwrap()
        );
        let name = format!("dream_boot_auth_failure_{}_{}", std::process::id(), dream);
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                &expression,
            ])
            .env("HOME", &home)
            .env_remove("ERL_COOKIE")
            .env("DREAMVM_OTP_ROOT", &otp));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let results: Vec<_> = stdout
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("{auth_init_failure,"))
            .collect();
        assert_eq!(
            results,
            ["{auth_init_failure,true,true,undefined,nocookie,nocookie}"]
        );
    }
}

#[test]
fn supervised_auth_preserves_original_linked_exit_policy() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_boot_auth_exit_{}", std::process::id());
    let expression = "A=whereis(auth),Flags=process_info(A,trap_exit),erlang:display({auth_trap_flag,Flags}),{trap_exit,true}=Flags,{P,M}=spawn_monitor(fun()->link(A),exit(auth_link_probe)end),receive {'DOWN',M,process,P,auth_link_probe}->ok end,hello=gen_server:call(A,echo),erlang:display({auth_linked_exit,A=:=whereis(auth)}),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "configured_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            stdout.lines().map(str::trim).collect::<Vec<_>>(),
            [
                "{auth_trap_flag,{trap_exit,true}}",
                "{auth_linked_exit,true}"
            ]
        );
    }
}

#[test]
fn auth_retains_recognized_raw_cookie_terms() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_auth_raw_{}", std::process::id());
    let expression = concat!(
        "P=whereis(auth),C=#{pid=>self(),ref=>make_ref(),callable=>fun erlang:abs/1,payload=><<1,2,3>>},",
        "true=gen_server:call(P,{set_our_cookie,C}),",
        "C=gen_server:call(P,get_our_cookie),C=auth:get_cookie(),C=erlang:get_cookie(),",
        "true=erlang:garbage_collect(P),C=gen_server:call(P,get_our_cookie),",
        "F=maps:get(callable,C),4=F(-4),",
        "Key={raw_key,[1,2]},V={raw_cookie,self(),make_ref()},",
        "true=gen_server:call(P,{set_cookie,Key,V}),V=gen_server:call(P,{get_cookie,Key}),V=auth:get_cookie(Key),",
        "true=gen_server:call(P,{set_cookie,'peer@host',V}),V=erlang:get_cookie('peer@host'),",
        "true=gen_server:call(P,{set_cookie,node(),[selected,C]}),",
        "true=gen_server:call(P,sync_cookie),[selected,C]=erlang:get_cookie(),",
        "true=gen_server:call(P,{set_our_cookie,restored_cookie}),",
        "restored_cookie=gen_server:call(P,{get_cookie,node()}),",
        "erlang:display({raw_auth,P=:=whereis(auth),auth:get_cookie()=:=restored_cookie}),halt()."
    );
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "initial_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{raw_auth,true,true}"
        );
    }
}

#[test]
fn registered_init_argument_queries_are_all_admitted_to_inits_mailbox() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("init-query-owner");
    std::fs::write(
        scratch.join("init_get_argument_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("init_get_argument_probe"),
    )
    .unwrap();
    let expression = "erlang:display(init_get_argument_probe:queued_queries()),halt().";
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args(["-noshell", "-boot", "no_dot_erlang", "-pa"])
            .arg(&*scratch)
            .args([
                "-dream_probe",
                "alpha",
                "beta",
                "-dream_probe",
                "gamma",
                "-eval",
                expression,
                "-extra",
                "plain_alpha",
                "plain_beta",
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{init_query_owner,queued,true}"
        );
    }
}

#[test]
fn original_init_pid_answers_queries_after_name_removal() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("init-retained-pid");
    std::fs::write(
        scratch.join("init_get_argument_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("init_get_argument_probe"),
    )
    .unwrap();
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args(["-noshell", "-boot", "no_dot_erlang", "-pa"])
            .arg(&*scratch)
            .args([
                "-dream_probe",
                "alpha",
                "beta",
                "-dream_probe",
                "gamma",
                "-eval",
                "erlang:display(init_get_argument_probe:retained_pid_queries()),halt().",
                "-extra",
                "plain_alpha",
                "plain_beta",
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{init_retained_pid,true,true}"
        );
    }
}

#[test]
fn native_cookie_read_waits_for_original_auth_initialization() {
    let Some(otp) = otp_root() else { return };
    let scratch = tempdir("auth-init-owner");
    let home = scratch.join("home");
    std::fs::create_dir(&home).unwrap();
    let cookie = home.join(".erlang.cookie");
    std::fs::write(&cookie, "initial_cookie\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&cookie, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        scratch.join("auth_initialization_order.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("auth_initialization_order"),
    )
    .unwrap();
    let name = format!("dream_auth_init_owner_{}", std::process::id());
    for dream in [false, true] {
        let mut command = if dream {
            let mut command = Command::new(dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.join("bin/erl"))
        };
        // Same environment policy as the shared launcher above (this fixture
        // needs its own scheduler count, so it builds its own command).
        let output = run(command
            .args([
                "+S",
                "2:2",
                "-sname",
                &name,
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-pa",
            ])
            .arg(&*scratch)
            .args(["-eval", "auth_initialization_order:run()."])
            .env("HOME", &home)
            .env("DREAMVM_OTP_ROOT", &otp)
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_AFLAGS")
            .env_remove("ERL_ZFLAGS"));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{auth_init_access,queued,initial_cookie}"
        );
    }
}

#[test]
fn accepted_auth_cookie_write_survives_waiting_caller_death() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_auth_caller_death_{}", std::process::id());
    let expression = concat!(
        "P=whereis(auth),ok=sys:suspend(P),Parent=self(),",
        "{W,R}=spawn_monitor(fun()->Parent!{cookie_call,erlang:set_cookie(committed_cookie)} end),",
        "Wait=fun F(0)->erlang:error(missing_auth_request);F(N)->",
        "{messages,Ms}=process_info(P,messages),",
        "case lists:any(fun({'$gen_call',{Caller,_},{set_our_cookie,committed_cookie}})->Caller=:=W;(_)->false end,Ms) of ",
        "true->ok;false->receive {cookie_call,_}->erlang:error(bypassed_auth) after 1->F(N-1) end end end,",
        "ok=Wait(5000),exit(W,kill),receive {'DOWN',R,process,W,killed}->ok after 5000->erlang:error(missing_caller_exit) end,",
        "ok=sys:resume(P),hello=gen_server:call(P,echo),committed_cookie=erlang:get_cookie(),",
        "erlang:display({auth_caller_death,P=:=whereis(auth)}),halt()."
    );
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "initial_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{auth_caller_death,true}"
        );
    }
}

#[test]
fn auth_handles_original_legacy_reply_envelopes() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_auth_legacy_{}", std::process::id());
    let expression = concat!(
        "P=whereis(auth),P!{self(),badcookie,ddd_server,ignored},hello=gen_server:call(P,echo),",
        "Tag=make_ref(),P!{self(),badcookie,net_kernel,{'$gen_call',{self(),Tag},{is_auth,node()}}},",
        "receive {Tag,no}->ok after 5000->erlang:error(missing_auth_denial) end,",
        "P!{self(),badcookie,self(),{{auth_reply,node()},legacy_reply}},",
        "receive {{auth_reply,_},legacy_reply}->ok after 5000->erlang:error(missing_legacy_reply) end,",
        "hello=gen_server:call(P,echo),erlang:display({legacy_auth,P=:=whereis(auth),erlang:get_cookie()}),halt()."
    );
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "initial_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{legacy_auth,true,initial_cookie}"
        );
    }
}

#[test]
fn auth_legacy_failure_retains_its_real_state_and_error_spine() {
    let Some(otp) = otp_root() else { return };
    let name = format!("dream_auth_state_{}", std::process::id());
    // The pinned OTP auth:handle_info/2 passes its actual state record into
    // lists:member/2 for this recognized legacy envelope. Keep the complete
    // resulting reason and frames, including the original live table identity.
    let expression = concat!(
        "ok=logger:set_primary_config(level,none),P=whereis(auth),",
        "State=sys:get_state(P),{state,initial_cookie,T}=State,",
        "true=is_reference(T),P=ets:info(T,owner),M=monitor(process,P),",
        "P!{self(),badcookie,unhandled_name,unhandled_message},",
        "Expected={badarg,[{lists,member,[unhandled_name,State],",
        "[{error_info,#{module=>erl_stdlib_errors}}]},",
        "{auth,handle_info,2,[{file,\"auth.erl\"},{line,306}]},",
        "{gen_server,try_handle_info,3,[{file,\"gen_server.erl\"},{line,2434}]},",
        "{gen_server,handle_msg,3,[{file,\"gen_server.erl\"},{line,2420}]},",
        "{proc_lib,init_p_do_apply,3,[{file,\"proc_lib.erl\"},{line,333}]}]},",
        "receive {'DOWN',M,process,P,Reason}->Expected=Reason ",
        "after 5000->erlang:error(missing_auth_legacy_failure) end,",
        "undefined=ets:info(T),erlang:display({auth_legacy_state,true}),halt()."
    );
    for dream in [false, true] {
        let output = run(launcher(&otp, dream)
            .args([
                "-sname",
                &name,
                "-setcookie",
                "initial_cookie",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                expression,
            ])
            .env("DREAMVM_OTP_ROOT", &otp));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "{auth_legacy_state,true}"
        );
    }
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
    ok = file:write_file(os:getenv("DREAMVM_BOOT_USER_LOG"), <<"start\n">>, [append]),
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
    run(Command::new(otp.join("bin/erlc"))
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
            match std::fs::remove_file(&log) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("remove stale custom-user log {}: {error}", log.display()),
            }
            let output = run(launcher(&otp, dream)
                .args(["-sname", &name, "-boot", "no_dot_erlang", "-pa"])
                .arg(&*scratch)
                .args(selectors)
                .args([
                    "-eval",
                    "timer:sleep(100),erlang:display(boot_evaluated),halt().",
                ])
                .env("DREAMVM_OTP_ROOT", &otp)
                .env("DREAMVM_BOOT_USER_LOG", &log));
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "boot_evaluated"
            );
            if expected_log.is_empty() {
                // An inactive selector must not start the probe at all: no log
                // file, not merely an empty one.
                assert!(
                    !log.exists(),
                    "inactive custom-user selector must not create {}: {:?}",
                    log.display(),
                    std::fs::read(&log)
                );
            } else {
                let actual_log = std::fs::read_to_string(&log)
                    .unwrap_or_else(|error| panic!("read custom-user start log: {error}"));
                assert_eq!(actual_log, expected_log);
            }
        }
    }
}
