//! Differential: the preloaded `erts_trace_cleaner` system process and its two
//! BIFs, DREAM vs pinned OTP 29. Boot starts the cleaner; only it may send a
//! trace clean signal; a destroyed session's tracing stops at once; the
//! cleaner's round over every process and port ends with it waiting again and
//! its mailbox empty; and a later `check/0` finds no round left.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_cleaner).
-export([main/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

probe(F) ->
    try F() of V -> {ok, V}
    catch C:R:S ->
        [{M, Fn, A, Loc} | _] = S,
        {C, R, {M, Fn, if is_list(A) -> length(A); true -> A end}, Loc}
    end.

cleaner() ->
    [C] = [P || P <- processes(),
                process_info(P, initial_call) =:= {initial_call, {erts_trace_cleaner, start, 0}}],
    C.

main() ->
    C = cleaner(),
    line("system_process", erts_internal:is_system_process(C)),
    line("signal_from_other", probe(fun() -> erts_trace_cleaner:send_trace_clean_signal(self()) end)),
    line("signal_badarg_from_other", probe(fun() -> erts_trace_cleaner:send_trace_clean_signal(foo) end)),
    Me = self(),
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    Workers = [spawn(fun() -> receive go -> Me ! {hi, self()} end, receive stop -> ok end end)
               || _ <- lists:seq(1, 5)],
    S = trace:session_create(cleaner_probe, self(), []),
    5 = lists:sum([trace:process(S, W, true, [send]) || W <- Workers]),
    1 = trace:port(S, Port, true, [send]),
    line("destroy", trace:session_destroy(S)),
    line("destroy_again", trace:session_destroy(S)),
    [W ! go || W <- Workers],
    [receive {hi, W} -> ok end || W <- Workers],
    line("events_after_destroy", receive {trace, _, _, _, _} = T -> T after 200 -> none end),
    timer:sleep(200),
    line("cleaner_after_round", [element(2, process_info(C, K)) || K <- [status, message_queue_len]]),
    line("check_from_other", erts_trace_cleaner:check()),
    [W ! stop || W <- Workers],
    port_close(Port),
    halt(0).
"#;

#[test]
fn trace_cleaner_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("trace-cleaner");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_trace_cleaner", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "trace cleaner",
        &otp_root,
        &code_dir,
        &[],
        "dream_trace_cleaner:main().",
        &[],
        8,
    );
}
