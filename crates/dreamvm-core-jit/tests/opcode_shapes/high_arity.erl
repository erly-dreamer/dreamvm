%% Functions whose arity pushes argument and live registers past X63. OTP allows
%% arities up to 255 and a register file of 1024 X registers.
-module(high_arity).
-export([sum/100, pass/100, last/100, call_through/0, apply_beyond_max_arg/1,
         spawn_beyond_max_arg/2, spawn_undef_reason/0,
         hibernate_beyond_max_arg/1]).

sum(A1,A2,A3,A4,A5,A6,A7,A8,A9,A10,A11,A12,A13,A14,A15,A16,A17,A18,A19,A20,A21,A22,A23,A24,A25,A26,A27,A28,A29,A30,A31,A32,A33,A34,A35,A36,A37,A38,A39,A40,A41,A42,A43,A44,A45,A46,A47,A48,A49,A50,A51,A52,A53,A54,A55,A56,A57,A58,A59,A60,A61,A62,A63,A64,A65,A66,A67,A68,A69,A70,A71,A72,A73,A74,A75,A76,A77,A78,A79,A80,A81,A82,A83,A84,A85,A86,A87,A88,A89,A90,A91,A92,A93,A94,A95,A96,A97,A98,A99,A100) ->
    A1+A2+A3+A4+A5+A6+A7+A8+A9+A10+A11+A12+A13+A14+A15+A16+A17+A18+A19+A20+A21+A22+A23+A24+A25+A26+A27+A28+A29+A30+A31+A32+A33+A34+A35+A36+A37+A38+A39+A40+A41+A42+A43+A44+A45+A46+A47+A48+A49+A50+A51+A52+A53+A54+A55+A56+A57+A58+A59+A60+A61+A62+A63+A64+A65+A66+A67+A68+A69+A70+A71+A72+A73+A74+A75+A76+A77+A78+A79+A80+A81+A82+A83+A84+A85+A86+A87+A88+A89+A90+A91+A92+A93+A94+A95+A96+A97+A98+A99+A100.

pass(A1,A2,A3,A4,A5,A6,A7,A8,A9,A10,A11,A12,A13,A14,A15,A16,A17,A18,A19,A20,A21,A22,A23,A24,A25,A26,A27,A28,A29,A30,A31,A32,A33,A34,A35,A36,A37,A38,A39,A40,A41,A42,A43,A44,A45,A46,A47,A48,A49,A50,A51,A52,A53,A54,A55,A56,A57,A58,A59,A60,A61,A62,A63,A64,A65,A66,A67,A68,A69,A70,A71,A72,A73,A74,A75,A76,A77,A78,A79,A80,A81,A82,A83,A84,A85,A86,A87,A88,A89,A90,A91,A92,A93,A94,A95,A96,A97,A98,A99,A100) ->
    sum(A1,A2,A3,A4,A5,A6,A7,A8,A9,A10,A11,A12,A13,A14,A15,A16,A17,A18,A19,A20,A21,A22,A23,A24,A25,A26,A27,A28,A29,A30,A31,A32,A33,A34,A35,A36,A37,A38,A39,A40,A41,A42,A43,A44,A45,A46,A47,A48,A49,A50,A51,A52,A53,A54,A55,A56,A57,A58,A59,A60,A61,A62,A63,A64,A65,A66,A67,A68,A69,A70,A71,A72,A73,A74,A75,A76,A77,A78,A79,A80,A81,A82,A83,A84,A85,A86,A87,A88,A89,A90,A91,A92,A93,A94,A95,A96,A97,A98,A99,A100).

last(A1,A2,A3,A4,A5,A6,A7,A8,A9,A10,A11,A12,A13,A14,A15,A16,A17,A18,A19,A20,A21,A22,A23,A24,A25,A26,A27,A28,A29,A30,A31,A32,A33,A34,A35,A36,A37,A38,A39,A40,A41,A42,A43,A44,A45,A46,A47,A48,A49,A50,A51,A52,A53,A54,A55,A56,A57,A58,A59,A60,A61,A62,A63,A64,A65,A66,A67,A68,A69,A70,A71,A72,A73,A74,A75,A76,A77,A78,A79,A80,A81,A82,A83,A84,A85,A86,A87,A88,A89,A90,A91,A92,A93,A94,A95,A96,A97,A98,A99,A100) ->
    A100.

call_through() ->
    pass(1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100).

%% erlang:apply/2,3 with more arguments than any function can take.
apply_beyond_max_arg(N) ->
    Args = lists:seq(1, N),
    Fun = fun(X) -> X end,
    {reason(fun() -> apply(?MODULE, sum, Args) end), reason(fun() -> apply(Fun, Args) end)}.

reason(Thunk) ->
    try Thunk() of
        Value -> {ok, Value}
    catch
        error:Reason when is_tuple(Reason) -> element(1, Reason);
        error:Reason -> Reason
    end.

%% spawn/3 and its variants accept an argument list of any length. The child runs
%% erlang:apply/3, so with more than 255 arguments it exits with undef, and with
%% 1024 or more with system_limit.
spawn_beyond_max_arg(How, N) ->
    Args = lists:seq(1, N),
    exit_shape(spawned(How, Args)).

spawned(monitor, Args) ->
    {Pid, Ref} = spawn_monitor(?MODULE, sum, Args),
    receive {'DOWN', Ref, process, Pid, Reason} -> Reason end;
spawned(opt_monitor, Args) ->
    {Pid, Ref} = spawn_opt(?MODULE, sum, Args, [monitor]),
    receive {'DOWN', Ref, process, Pid, Reason} -> Reason end;
spawned(link, Args) ->
    process_flag(trap_exit, true),
    Pid = spawn_link(?MODULE, sum, Args),
    receive {'EXIT', Pid, Reason} -> Reason end;
spawned(plain, Args) ->
    is_pid(spawn(?MODULE, sum, Args)).

exit_shape({undef, [{M, F, A, Info} | _]}) when is_list(A) -> {undef, M, F, length(A), Info};
exit_shape({system_limit, [{erlang, apply, [M, F, A], _} | _]}) -> {system_limit, M, F, length(A)};
exit_shape(Other) -> Other.

%% The whole exit reason of a child spawned on a missing function.
spawn_undef_reason() ->
    spawned(monitor, [a, b, c]).

%% erlang:hibernate/3 accepts one argument more than any function takes (256) and resumes
%% with erlang:apply/3, which exits with undef on waking; a longer list is system_limit.
hibernate_beyond_max_arg(N) ->
    Args = lists:seq(1, N),
    case N > 256 of
        true ->
            try erlang:hibernate(?MODULE, sum, Args) catch error:Reason -> Reason end;
        false ->
            {Pid, Ref} = spawn_monitor(fun() -> erlang:hibernate(?MODULE, sum, Args) end),
            Pid ! wake,
            receive {'DOWN', Ref, process, Pid, Reason} -> exit_shape(Reason) end
    end.
