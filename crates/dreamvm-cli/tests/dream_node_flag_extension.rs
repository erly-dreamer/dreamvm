//! DREAM's node-flag extension uses real BEAM calls and returns the previous
//! flag while the distribution driver observes the queued change.

mod support;

use support::{otp_root, run_dream_escript, tempdir};

const PROBE: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   Initial = {erlang:get_node_flag(hidden), erlang:get_node_flag(listen)},\n\
    \x20   Hidden0 = erlang:set_node_flag(hidden, true),\n\
    \x20   Hidden1 = erlang:set_node_flag(hidden, false),\n\
    \x20   Listen0 = erlang:set_node_flag(listen, false),\n\
    \x20   AfterStop = {erlang:get_node_flag(hidden), erlang:get_node_flag(listen)},\n\
    \x20   Listen1 = erlang:set_node_flag(listen, true),\n\
    \x20   AfterStart = {erlang:get_node_flag(hidden), erlang:get_node_flag(listen)},\n\
    \x20   BadFlag = check(fun() -> erlang:set_node_flag(other, true) end),\n\
    \x20   BadValue = check(fun() -> erlang:set_node_flag(hidden, yes) end),\n\
    \x20   BadGet = check(fun() -> erlang:get_node_flag(other) end),\n\
    \x20   io:format(\"~0tp~n\", [{Initial, Hidden0, Hidden1, Listen0,\n\
    \x20                         AfterStop, Listen1, AfterStart, BadFlag, BadValue, BadGet}]).\n\
    check(F) ->\n\
    \x20   try F() of Value -> {unexpected, Value}\n\
    \x20   catch error:badarg -> badarg end.\n";

#[test]
fn dream_node_flag_extension_returns_previous_and_updates_readback() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("dream-node-flags");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write node-flag BEAM probe");
    let output = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(
        output.trim(),
        "{{false,true},false,true,true,{true,false},false,{true,true},badarg,badarg,badarg}",
        "DREAM node-flag extension changed its return, implication, or guard behavior"
    );
}
