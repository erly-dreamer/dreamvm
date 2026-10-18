-module(dream_reduction_model_probe).
-export([main/0, nop/2, arith/2, guards/2, tuples/2, lists_/2, maps_/2,
         trycatch/2, guardbifs/2, tailext/2, localcall/2, extcall/2,
         funcall/2, applycall/2, bifcall/2, callee/1]).

%% Marginal reductions for N further loop bodies. The scaffolding cost is
%% identical in both arms and cancels.
slope(Probe, N) ->
    measure(Probe, 2 * N) - measure(Probe, N).

measure(Probe, N) ->
    Parent = self(),
    Pid = spawn(fun() ->
        {reductions, Before} = process_info(self(), reductions),
        _ = ?MODULE:Probe(N, 0),
        {reductions, After} = process_info(self(), reductions),
        Parent ! {self(), After - Before}
    end),
    receive {Pid, D} -> D end.

report(Probe, N) ->
    io:format("~-10s-> ~p~n", [atom_to_list(Probe), slope(Probe, N)]).

main() ->
    N = 1000,
    %% Bodies that add no call. OTP charges these nothing beyond the loop's
    %% own tail call, however many instructions they contain.
    [report(P, N) || P <- [nop, arith, guards, tuples, lists_, maps_,
                           trycatch, guardbifs, tailext]],
    %% Bodies that add one call and one return.
    [report(P, N) || P <- [localcall, extcall, funcall, applycall]],
    %% The documented residual: a BIF reached through call_ext.
    report(bifcall, N),
    halt(0).

%% --- bodies that add no call ------------------------------------------------

nop(0, Acc) -> Acc;
nop(N, Acc) -> nop(N - 1, Acc).

arith(0, Acc) -> Acc;
arith(N, Acc) ->
    A = Acc + 1, B = A + 2, C = B + 3, D = C + 4, E = D + 5,
    F = E - 1, G = F - 2, H = G - 3, I = H - 4, J = I - 5,
    arith(N - 1, J).

guards(0, Acc) -> Acc;
guards(N, Acc) when is_integer(N), is_integer(Acc), N > 0, Acc >= 0 ->
    guards(N - 1, Acc).

tuples(0, Acc) -> Acc;
tuples(N, Acc) ->
    T = {N, Acc, N + Acc},
    X = element(1, T),
    _ = element(2, T),
    _ = element(3, T),
    tuples(N - 1, X).

lists_(0, Acc) -> Acc;
lists_(N, Acc) ->
    L = [1, 2, 3, 4, 5, 6, 7, 8, 9, Acc],
    [P | _] = L,
    lists_(N - 1, P).

maps_(0, Acc) -> Acc;
maps_(N, Acc) ->
    _ = #{a => 1, b => 2, c => Acc},
    maps_(N - 1, Acc).

trycatch(0, Acc) -> Acc;
trycatch(N, Acc) ->
    V = try Acc + 1 catch _:_ -> 0 end,
    trycatch(N - 1, V).

%% Guard BIFs in body position: free on both engines.
guardbifs(0, Acc) -> Acc;
guardbifs(N, Acc) ->
    _ = tuple_size({a, b, c}),
    _ = byte_size(<<1, 2, 3>>),
    _ = length([1, 2, 3]),
    _ = abs(-5),
    _ = self(),
    guardbifs(N - 1, Acc).

%% A fully-qualified tail call: still one reduction, paid by the callee.
tailext(0, Acc) -> Acc;
tailext(N, Acc) -> ?MODULE:tailext(N - 1, Acc).

%% --- bodies that add one call and one return --------------------------------

localcall(0, Acc) -> Acc;
localcall(N, Acc) -> localcall(N - 1, callee(Acc)).

extcall(0, Acc) -> Acc;
extcall(N, Acc) -> extcall(N - 1, ?MODULE:callee(Acc)).

funcall(N, Acc) ->
    F = fun(X) -> X + 1 end,
    funcall_loop(N, Acc, F).

funcall_loop(0, Acc, _F) -> Acc;
funcall_loop(N, Acc, F) -> funcall_loop(N - 1, F(Acc), F).

applycall(0, Acc) -> Acc;
applycall(N, Acc) -> applycall(N - 1, apply(?MODULE, callee, [Acc])).

%% --- the documented residual ------------------------------------------------

bifcall(0, Acc) -> Acc;
bifcall(N, Acc) -> bifcall(N - 1, erlang:phash2(Acc, 16)).

%% Big enough that the SSA inliner leaves it alone, so the call survives.
callee(X) ->
    case X band 7 of
        0 -> X + 1; 1 -> X + 2; 2 -> X + 3; 3 -> X + 4;
        4 -> X + 5; 5 -> X + 6; 6 -> X + 7; _ -> X + 8
    end.
