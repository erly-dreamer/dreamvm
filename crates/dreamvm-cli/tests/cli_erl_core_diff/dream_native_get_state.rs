//! `dreamvm_native:get_state/1,2` against a real `gen_server` on the `dreamvm`
//! command-line VM.
//!
//! The function is a DREAM extension, so there is no OTP counterpart to
//! compare; the probe holds it to the pinned OTP's own `sys:get_state/1` on
//! the same server and to the documented soft failures. The host-runtime test
//! `dreamvm_native_get_state` covers hand-written targets on the SDK VM.
//!
//! Skips when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use support::executable_tempfile;

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-export([init/1, handle_call/3, handle_cast/2]).

init(State) -> {ok, State}.
handle_call(slow, _From, State) -> timer:sleep(300), {reply, slow, State};
handle_call(_, _From, State) -> {reply, ok, State}.
handle_cast(_, State) -> {noreply, State}.

main(_) ->
    Pr = fun(K, V) -> io:format("~s=~w~n", [K, V]) end,
    State = #{count => 3, tags => [a, b]},
    {ok, Server} = gen_server:start(?MODULE, State, []),
    Pr("matches_sys", dreamvm_native:get_state(Server) =:= sys:get_state(Server)),
    Pr("state", dreamvm_native:get_state(Server, 1000)),
    Pr("infinity", dreamvm_native:get_state(Server, infinity)),
    %% A busy server answers system messages once its call returns.
    spawn(fun() -> gen_server:call(Server, slow) end),
    timer:sleep(50),
    Pr("busy", dreamvm_native:get_state(Server, 20)),
    timer:sleep(400),
    Pr("late_reply_dropped", receive Stray -> {stray, Stray} after 0 -> none end),
    Pr("after_busy", dreamvm_native:get_state(Server, 1000)),
    gen_server:stop(Server),
    Pr("stopped", dreamvm_native:get_state(Server, 1000)),
    Pr("self", catch_exit(fun() -> dreamvm_native:get_state(self()) end) =:=
        {calling_self, {dreamvm_native, get_state, [self()]}}),
    Pr("bad_arg", catch_error(fun() -> dreamvm_native:get_state(not_a_pid) end)),
    halt(0).

catch_exit(Fun) -> try Fun() catch exit:Reason -> Reason end.
catch_error(Fun) -> try Fun() catch error:Reason -> Reason end.
"#;

#[test]
fn get_state_reads_a_real_gen_server() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_native_get_state requires mise OTP 29.0.5");
        return;
    };
    let script = executable_tempfile("native-get-state", ".escript", PROBE);
    let out = std::process::Command::new(support::dream_bin())
        .arg("escript")
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn dreamvm escript");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines = support::tagged_lines(&stdout, '=').join("\n");
    let expected = [
        "matches_sys=true",
        "state=#{count => 3,tags => [a,b]}",
        "infinity=#{count => 3,tags => [a,b]}",
        "busy='$busy'",
        "late_reply_dropped=none",
        "after_busy=#{count => 3,tags => [a,b]}",
        "stopped=undefined",
        "self=true",
        "bad_arg=badarg",
    ]
    .join("\n");
    assert_eq!(
        lines,
        expected,
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
