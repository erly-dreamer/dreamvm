-module(fprof_driver).
-export([run/0, go/1, helper/1]).

%% Self-contained fprof differential driver.
%% Uses the REAL OTP fprof module: fprof:apply traces go/1 with
%% [call, return_to, ...] + the {message,{{cp,{caller}}}} local match-spec,
%% fprof:profile reads the trace, fprof:analyse writes the call-graph report.
%% Returns the deterministic per-MFA CALL COUNTS parsed from the report
%% (the CNT column); time (ACC/OWN) is volatile and dropped.
run() ->
    _ = fprof:apply(?MODULE, go, [5]),
    ok = fprof:profile(),
    Dest = "/tmp/dream_fprof_out.analysis",
    ok = fprof:analyse([{dest, Dest}, {cols, 80}]),
    {ok, Terms} = file:consult(Dest),
    Go = total_cnt(Terms, {?MODULE, go, 1}),
    Help = total_cnt(Terms, {?MODULE, helper, 1}),
    {go, Go, helper, Help}.

%% Each analysed function block is {Callers, {MFA, Cnt, Acc, Own}, Callees};
%% find ours and return its CNT (deterministic call count).
total_cnt(Terms, MFA) ->
    Rows = [ element(2, T)
             || T <- Terms,
                is_tuple(T), tuple_size(T) =:= 3,
                is_tuple(element(2, T)),
                tuple_size(element(2, T)) =:= 4,
                element(1, element(2, T)) =:= MFA ],
    case Rows of
        [{_, Cnt, _, _} | _] -> Cnt;
        [] -> 0
    end.

go(0) -> 0;
go(N) -> helper(N) + go(N - 1).

helper(X) -> X * 2.
