//! Differential for two `gen_server`s exchanging synchronous calls and
//! asynchronous casts, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! `gen_server` is the workhorse OTP behaviour; it is *pure Erlang* bytecode
//! DREAM loads and runs on its own interpreter (no native intercept). This
//! probe stands up two independent `gen_server` instances (`A` and `B`) that
//! share one callback module and bounces a cast-driven "ping" between them:
//!
//! - `gen_server:call/2` against each server returns `pong` (the synchronous
//!   request/reply path -- monitor, send, selective-receive on the reply ref).
//! - A `{ping, Peer, N}` cast bounces A -> B -> A ... decrementing `N`, each
//!   server prepending the `N` it saw to its own log. The server that receives
//!   `N = 0` reports back to the coordinator.
//!
//! With the cast seeded at `N = 6` starting on A, the bounce lands the `0` on A
//! again, so A's log is `[6,4,2,0]` and B's is `[5,3,1]` -- deterministic. The
//! only pid-valued datum (which server finished) is reduced to a boolean
//! (`Who =:= A`) before printing, so nothing needs masking.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// The callback module lives in the escript itself (its synthetic module name,
/// reachable via `?MODULE`); `-export` makes the `gen_server` callbacks
/// dispatchable. The coordinator seeds the bounce and collects each server's
/// log through a final synchronous call, so the assertion sees only stable
/// integers and a boolean.
const PINGPONG_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([init/1, handle_call/3, handle_cast/2, handle_info/2]).

main(_) ->
    {ok, A} = gen_server:start(?MODULE, self(), []),
    {ok, B} = gen_server:start(?MODULE, self(), []),
    io:format("call_a|~p~n", [gen_server:call(A, ping)]),
    io:format("call_b|~p~n", [gen_server:call(B, ping)]),
    gen_server:cast(A, {ping, B, 6}),
    receive
        {finished, Who} ->
            io:format("finished_is_a|~p~n", [Who =:= A]),
            io:format("a_log|~w~n", [gen_server:call(A, get_log)]),
            io:format("b_log|~w~n", [gen_server:call(B, get_log)])
    after 5000 -> io:format("pingpong|timeout~n", []) end,
    gen_server:stop(A), gen_server:stop(B),
    halt(0).

init(Coord) -> {ok, #{coord => Coord, log => []}}.

handle_call(ping, _From, S) -> {reply, pong, S};
handle_call(get_log, _From, S = #{log := L}) -> {reply, lists:reverse(L), S}.

handle_cast({ping, _Peer, 0}, S = #{coord := C, log := L}) ->
    C ! {finished, self()},
    {noreply, S#{log := [0 | L]}};
handle_cast({ping, Peer, N}, S = #{log := L}) ->
    gen_server:cast(Peer, {ping, self(), N - 1}),
    {noreply, S#{log := [N | L]}}.

handle_info(_, S) -> {noreply, S}.
"#;

/// Two `gen_server`s exchanging calls and a cast-driven ping-pong must produce
/// the same call replies, the same finishing server, and the same per-server
/// log ordering on DREAM as on the pinned OTP.
#[test]
fn gen_server_pingpong_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("gen-server-pingpong", ".escript", PINGPONG_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the ping-pong (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "call_a|pong",
            "call_b|pong",
            "finished_is_a|true",
            "a_log|[6,4,2,0]",
            "b_log|[5,3,1]",
        ],
        "sanity: pinned OTP gen_server ping-pong baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM gen_server ping-pong diverged from the pinned OTP (call reply + cast bounce ordering)",
    );
}
