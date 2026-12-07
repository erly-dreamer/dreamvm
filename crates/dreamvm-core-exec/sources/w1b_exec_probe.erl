-module(w1b_exec_probe).
%% Compiled with the pinned OTP toolchain by w1b_exec_findings.rs and run on DREAM.
-export([erlang_exports/0, load_with_file/1, load_with_bad_files/1,
         load_with_integer_list_origin/2,
         application_load/0, subtract_cases/0, subtract_large/0, wire_fun/1, wire_fun_unloaded/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

member(_, []) -> false;
member(X, [X | _]) -> true;
member(X, [_ | T]) -> member(X, T).

%% The preloaded erlang module lists every function `function_exported/3` reports.
erlang_exports() ->
    Exports = erlang:get_module_info(erlang, exports),
    Names = [{system_profile, 0}, {'--', 2}, {halt, 2}, {spawn_opt, 4},
             {process_flag, 3}, {'++', 2}, {is_integer, 3}, {send, 3}],
    lists_all(Names, Exports).

lists_all([], _) -> true;
lists_all([{F, A} | Rest], Exports) ->
    true = erlang:function_exported(erlang, F, A),
    {F, A, true} = {F, A, member({F, A}, Exports)},
    lists_all(Rest, Exports).

load_with_file(Bin) ->
    {module, w1_apply_probe} =
        code:load_binary(w1_apply_probe, "/origin/w1_apply_probe.beam", Bin),
    true.

%% `Filename` is a string or an atom. A list with a non-integer element is `{error, badarg}`;
%% a binary, an integer, or a list ending in a non-list matches no clause of `code:load_binary/3`
%% or `code:int_list/1`.
load_with_bad_files(Bin) ->
    {error, badarg} = code:load_binary(w1_apply_probe, id([a | b]), Bin),
    {error, badarg} = code:load_binary(w1_apply_probe, id([$a, b]), Bin),
    function_clause =
        badarg_of(fun() -> code:load_binary(w1_apply_probe, id(<<"/origin">>), Bin) end),
    function_clause =
        badarg_of(fun() -> code:load_binary(w1_apply_probe, id(42), Bin) end),
    function_clause =
        badarg_of(fun() -> code:load_binary(w1_apply_probe, id([$a | b]), Bin) end),
    {module, w1_apply_probe} = code:load_binary(w1_apply_probe, cover_compiled, Bin),
    true.

%% Any proper list of integers is a `Filename`, whether or not it spells a string, and
%% `init:fetch_loaded/0` reports it as given.
load_with_integer_list_origin(Bin, Which) ->
    Origin = id(origin_case(Which)),
    {module, w1_apply_probe} = code:load_binary(w1_apply_probe, Origin, Bin),
    {w1_apply_probe, Origin} = lists:keyfind(w1_apply_probe, 1, init:fetch_loaded()),
    true.

origin_case(1) -> [-1];
origin_case(2) -> [1114112];
origin_case(3) -> [9223372036854775808];
origin_case(4) -> [$a, 55296, 1114112].

application_load() ->
    ok = application:load(id(w1b_loaded_only)),
    ok = application:start(id(w1b_started)),
    true.

subtract_cases() ->
    [] = id([]) -- id([1, 2]),
    [1, 2] = id([1, 2]) -- id([]),
    [1, 2] = id([1, 2, 3, 1, 2]) -- id([3, 1, 2]),
    [b, c, a] = id([a, b, a, c, a]) -- id([a, a]),
    [2] = id([1, 2]) -- id([3, 3, 1]),
    %% Exact equality: `1` and `1.0` differ, and equal bignums and terms match.
    [1, 1] = id([1, 1.0, 1]) -- id([1.0]),
    [1.0] = id([1.0, 1]) -- id([1]),
    Big = 1 bsl 70,
    [Big] = id([Big, Big]) -- id([Big]),
    [{x, [1]}, y] = id([{x, [1]}, {x, [1]}, y]) -- id([{x, [1]}]),
    [<<"b">>, <<"a">>] = id([<<"a">>, <<"b">>, <<"a">>]) -- id([<<"a">>]),
    badarg = badarg_of(fun() -> id([1 | 2]) -- id([1]) end),
    badarg = badarg_of(fun() -> id([1]) -- id([1 | 2]) end),
    true.

badarg_of(Fun) ->
    try Fun() of
        _ -> no_error
    catch
        error:Reason -> Reason
    end.

%% Removing a long list in the opposite order is the worst case for a scan per element.
subtract_large() ->
    N = 60000,
    [] = up(N) -- down(N),
    Half = N div 2,
    Half = length(up(N) -- down(Half)),
    %% A left list of one repeated value, and a right list owing it half the time.
    Half = length(dup(N, 2) -- dup(Half, 2)),
    true.

up(N) -> up(N, []).
up(0, Acc) -> Acc;
up(N, Acc) -> up(N - 1, [N | Acc]).

down(N) -> down(1, N, []).
down(I, N, Acc) when I > N -> Acc;
down(I, N, Acc) -> down(I + 1, N, [I | Acc]).

dup(0, _) -> [];
dup(N, X) -> [X | dup(N - 1, X)].

%% A fun made by code this VM has not loaded when it decodes the term.
wire_fun(Bin) ->
    F = binary_to_term(Bin),
    receive go -> ok end,
    {one, 7, 5} = F(5),
    {name, '-make/1-fun-0-'} = erlang:fun_info(F, name),
    {w1b_fun_mod, '-make/1-fun-0-', 1} = erlang:fun_info_mfa(F),
    true.

%% A fun whose code is not loaded has no function name, only its module and arity.
wire_fun_unloaded(Bin) ->
    F = binary_to_term(Bin),
    {name, []} = erlang:fun_info(F, name),
    {w1b_fun_mod, [], 1} = erlang:fun_info_mfa(F),
    true.
