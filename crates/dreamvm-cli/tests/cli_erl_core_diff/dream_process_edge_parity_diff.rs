//! Focused OTP differential for monitor flushing, PID locality, registration
//! liveness, ordered process information, local spawn monitoring, and
//! timer arming and access option validation.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

// This process-behavior probe uses committed bytecode. Source-escript
// compilation is covered separately and would run Core/SSA before any row.
fn run_process_edge_fixture(otp_root: &std::path::Path, dream: bool) -> String {
    let directory = support::tempdir("process-edge-parity");
    std::fs::write(
        directory.join("process_edge_parity_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("process_edge_parity_probe"),
    )
    .expect("stage committed process-edge bytecode");
    let binary = if dream {
        support::dream_bin()
    } else {
        support::tool_bin(otp_root, "erl")
    };
    let mut command = std::process::Command::new(binary);
    if dream {
        command.arg("erl");
    }
    // An ordinary child preserves the escript worker's default trap_exit=false;
    // calling main directly from init's eval process would change those rows.
    let out = command
        .args(["-noshell", "-pa"])
        .arg(&directory)
        .args([
            "-eval",
            "{_Pid, Ref} = spawn_monitor(fun() -> process_edge_parity_probe:main([]) end), receive {'DOWN', Ref, process, _, normal} -> halt(0); {'DOWN', Ref, process, _, Reason} -> erlang:display({process_edge_probe_failed, Reason}), halt(1) end.",
        ])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run committed process-edge probe");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "{} process-edge probe failed with {}:\n{output}",
        if dream { "DREAM" } else { "OTP" },
        out.status,
    );
    output
}

#[test]
fn process_edge_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let otp_out = run_process_edge_fixture(&otp_root, false);
    let dream_out = run_process_edge_fixture(&otp_root, true);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "process_iterator_initial|{0,[]}",
            "processes_live_membership|{true,true,true}",
            "custom_tag_flush|flushed",
            "demonitor_reference_kinds|{{true,false},badarg,{true,false},{true,false}}",
            "demonitor_user_tuple_flush|{first_only,flushed}",
            "demonitor_continuations_options|{flushed,flushed,badarg,true,false}",
            "register_observed_dead|badarg",
            "pid_locality|{true,false,true,badarg}",
            "monitor_immediate_objects|{{true,noproc},{true,noproc},{true,noconnection},{true,noproc},{true,noproc},badarg}",
            "monitor_self_no_relation|{true,true,false,false,false,false}",
            "monitor_registered_name_rebind|{true,true,true,true}",
            "identity_text_boundaries|{\"<0.0.0>\",\"#Port<0.0>\",\"#Ref<0.0.0.1>\",true,true,true,badarg,badarg,badarg}",
            "system_process_query|{true,true,false,false,false,badarg,badarg}",
            "spawn_request_abandon_unknown|{false,badarg}",
            "name_registry_transactions|{undefined,none,registered_name,register,unregister}",
            "registered_names_snapshot|{true,false}",
            "group_leader_signal|{true,true,badarg}",
            "process_info_default|{[current_function,initial_call,status,\
message_queue_len,links,dictionary,trap_exit,error_handler,priority,\
group_leader,total_heap_size,heap_size,stack_size,reductions,\
garbage_collection,suspending],false,registered_name,process_info_probe,undefined,badarg}",
            "process_info_values|{true,true,true,true,true,true,true,running,normal,false,true,undefined,[max_heap_size,min_bin_vheap_size,min_heap_size,fullsweep_after,minor_gcs],[old_heap_block_size,heap_block_size,mbuf_size,recent_size,stack_size,old_heap_size,heap_size,bin_vheap_size,bin_vheap_block_size,bin_old_vheap_size,bin_old_vheap_block_size],[error_logger,include_shared_binaries,kill,size],true,46422,46422,46422}",
            "process_info_requests|{[],[],{{dictionary,info_lookup_key},{value,#{nested => [1,<<2,3>>]}}},[{registered_name,[]},{{dictionary,info_lookup_key},{value,#{nested => [1,<<2,3>>]}}},{trap_exit,false},{{dictionary,missing_info_key},undefined},{registered_name,[]}],true,true,[badarg,badarg,badarg,badarg]}",
            "process_info_dead_keys|{undefined,undefined}",
            "process_info_exit_order|{undefined,undefined}",
            "process_info_locality|{badarg,badarg,undefined,undefined,badarg,badarg}",
            "process_info_trace_token|{true,true,[],[],badarg,{sequential_trace_token,[]}}",
            "process_info_hibernated|{hibernated,{current_function,{erlang,hibernate,3}}}",
            "spawn_monitor_mfa|{true,true,normal,badarg}",
            "spawn_opt_initial_call|{true,{initial_call,{erlang,apply,2}}}",
            "spawn_opt_fun|{true,true,badarity,badarg}",
            "send_callable|{true,true,{erlang,send,2,true},{erlang,'!',2,true},{erlang,'!',2,true},{erlang,send,2,true},{erlang,send,3,true}}",
            "timer_delivery|[wrapped,bare,wrapped,bare,wrapped,bare]",
            "timer_absolute_bounds|{true,wrapped,bare}",
            "timer_validation|[[{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,n\
one,erl_erts_errors},{badarg,badopt,erl_erts_errors},{badarg,badopt,erl_erts_errors},{bada\
rg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{ba\
darg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{ba\
darg,time,erl_erts_errors}],[{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors}\
,{badarg,none,erl_erts_errors},{badarg,badopt,erl_erts_errors},{badarg,badopt,erl_erts_err\
ors},{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_e\
rrors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_e\
rrors},{badarg,time,erl_erts_errors}]]",
            "timer_destination|{true,[[{badarg,none,erl_erts_errors},{badarg,none,erl_erts_errors}],[{b\
adarg,none,erl_erts_errors},{badarg,none,erl_erts_errors}]]}",
            "timer_relative_end|[{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors}]",
            "timer_late_name|{true,true}",
            "timer_option_split|{badarg,ok}",
            "read_timer_async|true",
            "monitor_options_tag|{{true,noproc},{true,noproc},{true,noconnection},{true,noproc}}",
            "monitor_options_alias|{{true,killed,false,false},{true,none,false,false},{true,killed,true,false}}",
            "monitor_options_priority|{priority,ordinary}",
            "monitor_options_validation|{true,false,badarg,badarg,badarg,badarg}",
            "exit_external_ports|{[true,true,true,true],[badarg,badarg,badarg,badarg]}",
            "bump_reductions|{true,true,badarg,badarg}",
        ],
        "sanity: pinned OTP process-edge baseline changed:\n{otp:#?}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM process-edge behavior diverged from pinned OTP",
    );
}

const MONITOR_DISTRIBUTION_PROBE: &str = r##"#!/usr/bin/env escript
%%! -noshell

main([NodeName]) ->
    {ok, _} = net_kernel:start([list_to_atom(NodeName), shortnames]),
    MonitorDown = fun(Target) ->
        Ref = monitor(process, Target),
        receive
            {'DOWN', Ref, process, Object, Reason} ->
                {Object =:= Target, Reason}
        after 5000 -> timeout
        end
    end,
    <<131, 88, 119, NodeLen:8, _:NodeLen/binary,
      Id:32, Serial:32, Creation:32>> = term_to_binary(self()),
    InvalidNode = <<"arbitrary_node_atom">>,
    InvalidPeerPid = binary_to_term(<<131, 88, 119, (byte_size(InvalidNode)):8,
        InvalidNode/binary, Id:32, Serial:32, Creation:32>>),
    io:format("monitor_distributed_atoms|~0p~n", [{
        MonitorDown({missing_monitor_name, arbitrary_node_atom}),
        MonitorDown({missing_monitor_name, 'nonode@nohost'}),
        MonitorDown(InvalidPeerPid)}]),
    io:format("monitor_distributed_connect_failure|~0p~n", [
        MonitorDown({missing_monitor_name, 'missing_monitor_peer@localhost'})]),
    ok = net_kernel:stop().
"##;

#[test]
fn monitor_distribution_targets_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile(
        "monitor-distribution-parity",
        ".escript",
        MONITOR_DISTRIBUTION_PROBE,
    );
    let node_name = format!("dream_monitor_edge_{}", std::process::id());
    let otp_out = run_otp_escript(&otp_root, &script, &[&node_name]);
    let dream_out = run_dream_escript(&otp_root, &script, &[&node_name]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);
    assert_eq!(
        otp,
        vec![
            "monitor_distributed_atoms|{{true,noconnection},{true,noconnection},{true,noconnection}}",
            "monitor_distributed_connect_failure|{true,noconnection}",
        ],
        "the pinned oracle must exercise arbitrary atom endpoints and connect failure",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "distributed monitor target semantics",
    );
}

#[test]
fn unlink_hides_the_callers_half_before_target_acknowledgement() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let directory = support::tempdir("unlink-local-half");
    std::fs::write(
        directory.join("process_edge_parity_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("process_edge_parity_probe"),
    )
    .expect("stage committed unlink visibility probe");
    let eval = "{Pid,Ref}=spawn_opt(fun()->process_edge_parity_probe:unlink_visibility() end,[{scheduler,1},monitor]), receive {'DOWN',Ref,process,Pid,normal}->halt(0); {'DOWN',Ref,process,Pid,Reason}->erlang:display({unlink_probe_failed,Reason}),halt(1) end.";
    let expected = vec![
        "unlink_same_home|{true,false,false,true,true,false,kept}",
        "unlink_cross_home|{true,false,false,true,true,false,kept}",
    ];
    for dream in [false, true] {
        let binary = if dream {
            support::dream_bin()
        } else {
            support::tool_bin(&otp_root, "erl")
        };
        let mut command = assert_cmd::Command::new(binary);
        if dream {
            command.arg("erl");
        }
        let output = command
            .args(["+S", "2:2", "-noshell", "-pa"])
            .arg(&directory)
            .args(["-eval", eval])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .timeout(std::time::Duration::from_secs(30))
            .output()
            .expect("run committed unlink visibility probe");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "dream={dream}: {text}");
        assert_eq!(result_lines(&text), expected, "dream={dream}: {text}");
    }
    std::fs::remove_dir_all(directory).expect("remove staged unlink fixture");
}

#[test]
fn group_leader_changes_are_acknowledged_across_scheduler_homes() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let directory = support::tempdir("group-leader-cross-home");
    std::fs::write(
        directory.join("process_edge_parity_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("process_edge_parity_probe"),
    )
    .expect("stage committed group-leader visibility probe");
    let eval = "{Pid,Ref}=spawn_opt(fun()->process_edge_parity_probe:group_leader_visibility() end,[{scheduler,1},monitor]), receive {'DOWN',Ref,process,Pid,normal}->halt(0); {'DOWN',Ref,process,Pid,Reason}->erlang:display({group_leader_probe_failed,Reason}),halt(1) end.";
    let expected = vec![
        "group_leader_same_home|{true,true,true,true,badarg,badarg,true}",
        "group_leader_cross_home|{true,true,true,true,badarg,badarg,true}",
        "group_leader_self|true",
    ];
    for dream in [false, true] {
        let binary = if dream {
            support::dream_bin()
        } else {
            support::tool_bin(&otp_root, "erl")
        };
        let mut command = assert_cmd::Command::new(binary);
        if dream {
            command.arg("erl");
        }
        let output = command
            .args(["+S", "2:2", "-noshell", "-pa"])
            .arg(&directory)
            .args(["-eval", eval])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .timeout(std::time::Duration::from_secs(30))
            .output()
            .expect("run committed group-leader visibility probe");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "dream={dream}: {text}");
        assert_eq!(result_lines(&text), expected, "dream={dream}: {text}");
    }
    std::fs::remove_dir_all(directory).expect("remove staged group-leader fixture");
}

/// A local `spawn_request/5` with `{monitor, [{tag, Tag}]}` delivers its monitor
/// message under `Tag` in place of `'DOWN'`, as `erpc:multicall/5` with a timeout
/// relies on for the local node's reply.
const SPAWN_REQUEST_MONITOR_TAG_PROBE: &str = r##"#!/usr/bin/env escript
%%! -noshell

main([]) ->
    Tag = make_ref(),
    Shape = fun(ReqId, Expected) ->
        receive
            {Tag, ReqId, process, _, Reason} -> {tagged, Reason =:= Expected};
            {'DOWN', ReqId, process, _, Reason} -> {down, Reason =:= Expected}
        after 5000 -> timeout
        end
    end,
    R1 = spawn_request(erlang, exit, [{Tag, x}],
                       [{reply, error_only}, {reply_tag, Tag}, {monitor, [{tag, Tag}]}]),
    io:format("spawn_request_tag_error_only|~0p~n", [Shape(R1, {Tag, x})]),
    R2 = spawn_request(erlang, exit, [y], [{reply, error_only}, monitor]),
    io:format("spawn_request_untagged|~0p~n", [Shape(R2, y)]),
    R3 = spawn_request(node(), erlang, exit, [z], [{reply, no}, {monitor, [{tag, Tag}]}]),
    io:format("spawn_request_node_tag|~0p~n", [Shape(R3, z)]),
    io:format("erpc_multicall_local_timeout|~0p~n",
              [erpc:multicall([node()], erlang, node, [], 5000) =:= [{ok, node()}]]).
"##;

#[test]
fn local_spawn_request_monitor_tag_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile(
        "spawn-request-monitor-tag",
        ".escript",
        SPAWN_REQUEST_MONITOR_TAG_PROBE,
    );
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    assert_eq!(
        otp,
        vec![
            "spawn_request_tag_error_only|{tagged,true}",
            "spawn_request_untagged|{down,true}",
            "spawn_request_node_tag|{tagged,true}",
            "erpc_multicall_local_timeout|true",
        ],
        "the pinned oracle must deliver tagged monitor messages",
    );
    assert_result_lines_match(
        &result_lines(&dream_out),
        &otp,
        &dream_out,
        "local spawn_request monitor tag",
    );
}
