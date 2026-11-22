//! Differential: a spawned process inherits its parent's group leader.
//!
//! `erl_process.c::erl_create_process` copies `parent->group_leader` into
//! every local child, whichever spawn BIF created it. DREAM used to leave the
//! child without one, so `group_leader()` in the child answered `user` and its
//! I/O bypassed the parent's leader; the interactive shell, which reads input
//! from a spawned process, crash-looped on `{error, enotsup}`.
//!
//! The probe installs a fresh group leader, spawns through every local spawn
//! BIF (and a grandchild), and reports whether each child sees it. It also
//! checks that a child's `io:format/2` reaches that leader. It runs on one
//! and four schedulers against the pinned OTP.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = r#"
S = self(),
G = spawn(fun Leader() ->
        receive
            {io_request, From, Ref, Req} ->
                S ! {io_seen, Req},
                From ! {io_reply, Ref, ok},
                Leader()
        end
    end),
group_leader(G, self()),
Report = fun(Tag) -> S ! {Tag, group_leader() =:= G} end,
spawn(fun() -> Report(spawn) end),
spawn_link(fun() -> Report(spawn_link) end),
{_, _} = spawn_monitor(fun() -> Report(spawn_monitor) end),
spawn_opt(fun() -> Report(spawn_opt) end, []),
spawn(erlang, apply, [fun() -> Report(spawn_3) end, []]),
spawn_opt(erlang, apply, [fun() -> Report(spawn_opt_4) end, []], [link]),
spawn_request(fun() -> Report(spawn_request) end, [{reply, no}]),
spawn(fun() -> spawn(fun() -> Report(grandchild) end) end),
spawn(fun() -> io:format("hello~n") end),
Tags = [spawn, spawn_link, spawn_monitor, spawn_opt, spawn_3, spawn_opt_4,
        spawn_request, grandchild],
Results = [receive {T, Same} -> {T, Same} after 5000 -> {T, timeout} end || T <- Tags],
Io = receive {io_seen, {put_chars, _, _, _, _}} -> reached_leader;
             {io_seen, {put_chars, _, _}} -> reached_leader
     after 5000 -> missing end,
io:format(standard_error, "~p~n", [{Results, Io}]),
halt().
"#;

fn run(command: &mut Command, schedulers: &str) -> String {
    let out = command
        .args([schedulers, "-noshell", "-eval", PROBE])
        .output()
        .expect("spawn erl");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn spawned_processes_inherit_the_group_leader_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    for schedulers in ["+S1", "+S4"] {
        let otp = run(&mut Command::new(tool_bin(&otp_root, "erl")), schedulers);
        assert!(
            otp.contains("{spawn,true}") && otp.contains("reached_leader"),
            "OTP oracle drifted ({schedulers}):\n{otp}"
        );
        let dream = run(Command::new(dream_bin()).arg("erl"), schedulers);
        assert_eq!(dream, otp, "DREAM diverges from OTP ({schedulers})");
    }
}
