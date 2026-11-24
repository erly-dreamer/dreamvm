-module(dream_reduction_model_probe).
-export([pdict_main/0, pdict_saved_main/0, pdget1/2, pdfun/2, pdapply/2, pdget0/2,
         pdput/2, pdputfun/2, pdputapply/2, pderase0/2, pderase1/2, pdkeys0/2, pdkeys1/2, pdcycle/2,
         pdfun_loop/3, pdapply_loop/4, pdputfun_loop/3, pdputapply_loop/4]).
-export([main/0, nop/2, arith/2, guards/2, tuples/2, lists_/2, maps_/2,
         trycatch/2, guardbifs/2, tailext/2, localcall/2, extcall/2,
         funcall/2, applycall/2, bifcall/2, callee/1]).
-export([body_main/0, clockcall/2, clockfun/2,
         crccall/2, crcfun/2, crccall_loop/3, crcfun_loop/4,
         timerplain/2, timeropts/2, timer_loop/4]).
-export([send_saved_main/0, accounting_main/0, fixedcall/2, fixedfun/2, fixedapply/2,
         fixedfun_loop/3, fixedapply_loop/4,
         sendop/2, sendtwo/2, sendthree/2, sendthree_loop/3]).

-export([apply_body_main/0, apply_body_saved_main/0,
         afzero/2, amzero/2, afput/2, amput/2,
         osclock/2, osclockfun/2, osclkapply/2,
         apply_fun_loop/3, apply_mfa_loop/4]).

-export([nested_apply_main/0, nested_apply_saved_main/0, nested_apply_errors_main/0,
         nestaf/2, nestam/2, nestafput/2, nestamput/2,
         expaf/2, expam/2, expafput/2, expamput/2,
         wrapper_fun2_loop/4, wrapper_fun3_loop/5]).

-export([conversion_body_main/0, conversion_body_saved_main/0,
         bta1call/2, bta1fun/2, bta1apply/2,
         btea1call/2, btea1fun/2, btea1apply/2,
         bta2call/2, bta2apply/2,
         bta1_loop/2, btea1_loop/2, bta2_loop/2, body_fun1_loop/3]).
-export([literal_move_main/0, literal_move_saved_main/0, fileliteral/2]).
-export([tail_bif_main/0, tailbif/2, lastbif/2, tailheavy/2, tailerror/2,
         funtail/2, applytail/2, tail_mono/0, last_mono/0, tail_put/0,
         tail_error/0, fun_loop/3, apply_loop/2]).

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
    %% One Small hash adds no work beyond direct call_ext ingress.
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


%% Fixed declaration costs and successful sends retain the same slope owner.


accounting_main() ->
    [report(P, 1000) || P <- [fixedcall, fixedfun, fixedapply,
                            sendop, sendtwo, sendthree]],
    halt(0).

fixedcall(0, Acc) -> Acc;
fixedcall(N, _Acc) -> fixedcall(N - 1, erlang:monotonic_time()).

fixedfun(N, _Acc) -> fixedfun_loop(N, fun erlang:monotonic_time/0, 0).
fixedfun_loop(0, _Fun, Acc) -> Acc;
fixedfun_loop(N, Fun, _Acc) -> fixedfun_loop(N - 1, Fun, Fun()).

fixedapply(N, _Acc) -> fixedapply_loop(N, erlang, monotonic_time, 0).
fixedapply_loop(0, _Module, _Function, Acc) -> Acc;
fixedapply_loop(N, Module, Function, _Acc) ->
    fixedapply_loop(N - 1, Module, Function, apply(Module, Function, [])).

sendop(N, _Acc) -> sendop_loop(N, self()).
sendop_loop(0, _Pid) -> ok;
sendop_loop(N, Pid) -> Pid ! tick, sendop_loop(N - 1, Pid).

sendtwo(N, _Acc) -> sendtwo_loop(N, self()).
sendtwo_loop(0, _Pid) -> ok;
sendtwo_loop(N, Pid) -> erlang:send(Pid, tick), sendtwo_loop(N - 1, Pid).

sendthree(N, _Acc) -> sendthree_loop(N, self(), []).
sendthree_loop(0, _Pid, _Options) -> ok;
sendthree_loop(N, Pid, Options) ->
    erlang:send(Pid, tick, Options), sendthree_loop(N - 1, Pid, Options).


%% The same sender owns its recording mode, counters and send effects.
send_saved_main() ->
    [report_saved(P, 1000) || P <- [sendop, sendtwo, sendthree]],
    halt(0).

report_saved(Probe, N) ->
    Slope = measure_saved(Probe, 2 * N) - measure_saved(Probe, N),
    io:format("~-10s-> ~p~n", [atom_to_list(Probe), Slope]).

measure_saved(Probe, N) ->
    Parent = self(),
    Pid = spawn(fun() ->
        process_flag(save_calls, 8),
        {reductions, Before} = process_info(self(), reductions),
        _ = ?MODULE:Probe(N, 0),
        {reductions, After} = process_info(self(), reductions),
        Parent ! {self(), After - Before}
    end),
    receive {Pid, D} -> D end.


%% Explicit higher declarations and a dynamic timer-options declaration.
%% Arguments enter exported loops so the compiler cannot fold their BIF calls.
body_main() ->
    [report_body_cost(P, 1000) || P <- [clockcall, clockfun, crccall, crcfun,
                                      timerplain, timeropts]],
    halt(0).

report_body_cost(Probe, N) ->
    Slope = measure_body_cost(Probe, 2 * N) - measure_body_cost(Probe, N),
    io:format("~-10s-> ~p~n", [atom_to_list(Probe), Slope]).

%% Isolate declared BIF costs from collection work. OTP erl_gc.c::gc_cost
%% charges live words / 10 plus resize words / 100, which need not cancel
%% between independent slope arms. Reserve space for these bounded bodies
%% and realize the heap floor with a full sweep before sampling reductions.
measure_body_cost(Probe, N) ->
    Parent = self(),
    Pid = spawn_opt(fun() ->
        true = erlang:garbage_collect(),
        {reductions, Before} = process_info(self(), reductions),
        _ = ?MODULE:Probe(N, 0),
        {reductions, After} = process_info(self(), reductions),
        Parent ! {self(), After - Before}
    end, [{min_heap_size, 32768}]),
    receive {Pid, D} -> D end.

clockcall(0, Acc) -> Acc;
clockcall(N, _Acc) -> clockcall(N - 1, erlang:timestamp()).
clockfun(N, _Acc) -> fixedfun_loop(N, fun erlang:timestamp/0, 0).

crccall(N, _Acc) -> crccall_loop(N, <<>>, 0).
crccall_loop(0, _Data, Acc) -> Acc;
crccall_loop(N, Data, _Acc) ->
    crccall_loop(N - 1, Data, erlang:crc32(Data)).
crcfun(N, _Acc) -> crcfun_loop(N, fun erlang:crc32/1, <<>>, 0).
crcfun_loop(0, _Fun, _Data, Acc) -> Acc;
crcfun_loop(N, Fun, Data, _Acc) -> crcfun_loop(N - 1, Fun, Data, Fun(Data)).

timerplain(N, _Acc) -> timer_loop(N, self(), [], 0).
timeropts(N, _Acc) -> timer_loop(N, self(), [{abs, false}], 0).
timer_loop(0, _Pid, _Options, Acc) -> Acc;
timer_loop(N, Pid, Options, _Acc) ->
    Ref = erlang:start_timer(60000, Pid, tick, Options),
    Left = erlang:cancel_timer(Ref),
    timer_loop(N - 1, Pid, Options, Left).


%% Dictionary bodies retain their own mutation and destination/GC owners.
%% Empty reads and idempotent Small writes isolate the fixed body declaration.
pdict_main() ->
    [report(P, 1000) || P <- [pdget1, pdfun, pdapply, pdget0, pdput,
                            pdputfun, pdputapply, pderase0, pderase1,
                            pdkeys0, pdkeys1, pdcycle]],
    halt(0).

pdget1(0, Acc) -> Acc;
pdget1(N, Acc) -> pdget1(N - 1, erlang:get(Acc)).
pdfun(N, _Acc) -> pdfun_loop(N, fun erlang:get/1, 0).
pdfun_loop(0, _Fun, Acc) -> Acc;
pdfun_loop(N, Fun, Acc) -> pdfun_loop(N - 1, Fun, Fun(Acc)).
pdapply(N, Acc) -> pdapply_loop(N, erlang, get, Acc).
pdapply_loop(0, _Module, _Function, Acc) -> Acc;
pdapply_loop(N, Module, Function, Acc) ->
    pdapply_loop(N - 1, Module, Function, apply(Module, Function, [Acc])).

pdget0(0, Acc) -> Acc;
pdget0(N, _Acc) -> pdget0(N - 1, erlang:get()).
pdput(0, Acc) -> Acc;
pdput(N, _Acc) -> pdput(N - 1, erlang:put(pdict_key, 42)).
pderase0(0, Acc) -> Acc;
pderase0(N, _Acc) -> pderase0(N - 1, erlang:erase()).
pderase1(0, Acc) -> Acc;
pderase1(N, _Acc) -> pderase1(N - 1, erlang:erase(pdict_key)).
pdkeys0(0, Acc) -> Acc;
pdkeys0(N, _Acc) -> pdkeys0(N - 1, erlang:get_keys()).
pdkeys1(0, Acc) -> Acc;
pdkeys1(N, Acc) -> pdkeys1(N - 1, erlang:get_keys(Acc)).
pdcycle(0, Acc) -> Acc;
pdcycle(N, _Acc) ->
    _ = erlang:put(pdict_key, 42),
    pdcycle(N - 1, erlang:erase(pdict_key)).


pdputfun(N, _Acc) -> pdputfun_loop(N, fun erlang:put/2, 0).
pdputfun_loop(0, _Fun, Acc) -> Acc;
pdputfun_loop(N, Fun, _Acc) ->
    pdputfun_loop(N - 1, Fun, Fun(pdict_key, 42)).
pdputapply(N, Acc) -> pdputapply_loop(N, erlang, put, Acc).
pdputapply_loop(0, _Module, _Function, Acc) -> Acc;
pdputapply_loop(N, Module, Function, _Acc) ->
    pdputapply_loop(N - 1, Module, Function,
                     apply(Module, Function, [pdict_key, 42])).

pdict_saved_main() ->
    [report_saved(P, 1000) || P <- [pdget1, pdfun, pdapply, pdget0, pdput,
                                   pdputfun, pdputapply, pderase0, pderase1,
                                   pdkeys0, pdkeys1, pdcycle]],
    halt(0).


%% Runtime argument lists retain the actual apply/2 and apply/3 wrappers.
apply_body_main() ->
    [report(P, 1000) || P <- [afzero, amzero, afput, amput,
                            osclock, osclockfun, osclkapply]],
    halt(0).

apply_body_saved_main() ->
    [report_saved(P, 1000) || P <- [afzero, amzero, afput, amput,
                                  osclock, osclockfun, osclkapply]],
    halt(0).

afzero(N, _Acc) -> apply_fun_loop(N, fun erlang:monotonic_time/0, []).
amzero(N, _Acc) -> apply_mfa_loop(N, erlang, monotonic_time, []).
afput(N, _Acc) -> apply_fun_loop(N, fun erlang:put/2, [apply_key, 42]).
amput(N, _Acc) -> apply_mfa_loop(N, erlang, put, [apply_key, 42]).

apply_fun_loop(0, _Fun, _Args) -> ok;
apply_fun_loop(N, Fun, Args) ->
    apply(Fun, Args), apply_fun_loop(N - 1, Fun, Args).

apply_mfa_loop(0, _Module, _Function, _Args) -> ok;
apply_mfa_loop(N, Module, Function, Args) ->
    apply(Module, Function, Args),
    apply_mfa_loop(N - 1, Module, Function, Args).

osclock(0, Acc) -> Acc;
osclock(N, _Acc) -> osclock(N - 1, os:timestamp()).
osclockfun(N, _Acc) -> fixedfun_loop(N, fun os:timestamp/0, 0).
osclkapply(N, _Acc) -> apply_mfa_loop(N, os, timestamp, []).

%% The wrapper itself is now the runtime target, rather than a static apply
%% export. Keep both fun entry and nested argument-list expansion observable.

nested_apply_main() ->
    [report(P, 1000) || P <- [nestaf, nestam, nestafput, nestamput,
                            expaf, expam, expafput, expamput]],
    halt(0).

nested_apply_saved_main() ->
    [report_saved(P, 1000) || P <- [nestaf, nestam, nestafput, nestamput,
                                  expaf, expam, expafput, expamput]],
    halt(0).

nestaf(N, _Acc) ->
    apply_fun_loop(N, fun erlang:apply/2, [fun erlang:monotonic_time/0, []]).
nestam(N, _Acc) ->
    apply_mfa_loop(N, erlang, apply, [erlang, monotonic_time, []]).
nestafput(N, _Acc) ->
    apply_fun_loop(N, fun erlang:apply/2, [fun erlang:put/2, [nested_key, 42]]).
nestamput(N, _Acc) ->
    apply_mfa_loop(N, erlang, apply, [erlang, put, [nested_key, 42]]).
expaf(N, _Acc) ->
    wrapper_fun2_loop(N, fun erlang:apply/2, fun erlang:monotonic_time/0, []).
expam(N, _Acc) ->
    wrapper_fun3_loop(N, fun erlang:apply/3, erlang, monotonic_time, []).
expafput(N, _Acc) ->
    wrapper_fun2_loop(N, fun erlang:apply/2, fun erlang:put/2, [nested_key, 42]).
expamput(N, _Acc) ->
    wrapper_fun3_loop(N, fun erlang:apply/3, erlang, put, [nested_key, 42]).

wrapper_fun2_loop(0, _Fun, _A, _B) -> ok;
wrapper_fun2_loop(N, Fun, A, B) ->
    Fun(A, B), wrapper_fun2_loop(N - 1, Fun, A, B).

wrapper_fun3_loop(0, _Fun, _A, _B, _C) -> ok;
wrapper_fun3_loop(N, Fun, A, B, C) ->
    Fun(A, B, C), wrapper_fun3_loop(N - 1, Fun, A, B, C).

%% Retain the caught class, reason and original top caller frames. The same
%% committed bytes define source locations on both engines.
apply_error(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        Class:Reason:Stack ->
            {Class, Reason, [{M, F, A} || {M, F, A, _} <- lists:sublist(Stack, 2)]}
    end.

nested_apply_errors_main() ->
    Cases = [
        {export_badfun, fun() ->
            wrapper_fun2_loop(1, fun erlang:apply/2, not_a_fun, [])
        end},
        {export_badarity, fun() ->
            wrapper_fun2_loop(1, fun erlang:apply/2, fun erlang:self/0, [extra])
        end},
        {export_badlist, fun() ->
            wrapper_fun2_loop(1, fun erlang:apply/2, fun erlang:self/0, [extra | bad_tail])
        end},
        {export_badmodule, fun() ->
            wrapper_fun3_loop(1, fun erlang:apply/3, 42, self, [])
        end},
        {nested_badlist, fun() ->
            apply_fun_loop(1, fun erlang:apply/2, [fun erlang:self/0, bad_list])
        end},
        {nested_badfunction, fun() ->
            apply_mfa_loop(1, erlang, apply, [erlang, 42, []])
        end}],
    [io:format("~s -> ~0p~n", [Label, apply_error(Fun)]) || {Label, Fun} <- Cases],
    halt(0).

%% The one-argument exports are real Erlang wrappers around the two-argument
%% emulator operation. Retain runtime binaries and callable identities so the
%% compiler cannot substitute the observed atom or remove argument checking.
conversion_body_main() ->
    [report(P, 1000) || P <- [bta1call, bta1fun, bta1apply,
                            btea1call, btea1fun, btea1apply, bta2call, bta2apply]],
    halt(0).

conversion_body_saved_main() ->
    [report_saved(P, 1000) || P <- [bta1call, bta1fun, bta1apply,
                                  btea1call, btea1fun, btea1apply, bta2call, bta2apply]],
    halt(0).

bta1call(N, _Acc) -> bta1_loop(N, <<"erlang">>).
bta1fun(N, _Acc) -> body_fun1_loop(N, fun erlang:binary_to_atom/1, <<"erlang">>).
bta1apply(N, _Acc) -> apply_mfa_loop(N, erlang, binary_to_atom, [<<"erlang">>]).
btea1call(N, _Acc) -> btea1_loop(N, <<"erlang">>).
btea1fun(N, _Acc) -> body_fun1_loop(N, fun erlang:binary_to_existing_atom/1, <<"erlang">>).
btea1apply(N, _Acc) -> apply_mfa_loop(N, erlang, binary_to_existing_atom, [<<"erlang">>]).
bta2call(N, _Acc) -> bta2_loop(N, <<"erlang">>).
bta2apply(N, _Acc) -> apply_mfa_loop(N, erlang, binary_to_atom, [<<"erlang">>, utf8]).

bta1_loop(0, _Bin) -> ok;
bta1_loop(N, Bin) ->
    _ = binary_to_atom(Bin), bta1_loop(N - 1, Bin).

btea1_loop(0, _Bin) -> ok;
btea1_loop(N, Bin) ->
    binary_to_existing_atom(Bin), btea1_loop(N - 1, Bin).

bta2_loop(0, _Bin) -> ok;
bta2_loop(N, Bin) ->
    _ = binary_to_atom(Bin, utf8), bta2_loop(N - 1, Bin).

body_fun1_loop(0, _Fun, _Arg) -> ok;
body_fun1_loop(N, Fun, Arg) ->
    Fun(Arg), body_fun1_loop(N - 1, Fun, Arg).

%% The loaded file body returns its literal with a Move followed by Return.
%% Keep its real call, literal admission and return in each measured body.
literal_move_main() ->
    report(fileliteral, 1000),
    halt(0).

literal_move_saved_main() ->
    report_saved(fileliteral, 1000),
    halt(0).

fileliteral(0, Acc) -> Acc;
fileliteral(N, _Acc) ->
    "bad argument" = file:format_error(badarg),
    fileliteral(N - 1, 0).

%% A BIF a function reaches by a tail call (call_ext_only, call_ext_last):
%% the loader expands it into the BIF call and then the function's return
%% (ops.tab), so it costs the BIF's entry and the return. A heavy BIF pays
%% no entry, and an exception BIF never returns.
tail_bif_main() ->
    [report(P, 1000) || P <- [tailbif, lastbif, tailheavy, tailerror,
                            funtail, applytail]],
    halt(0).

tail_mono() -> erlang:monotonic_time().
last_mono() -> _ = erlang:monotonic_time(), erlang:monotonic_time().
tail_put() -> put(dream_reduction_model_key, 1).
tail_error() -> error(dream_reduction_model).

tailbif(0, Acc) -> Acc;
tailbif(N, _Acc) -> tailbif(N - 1, tail_mono()).

lastbif(0, Acc) -> Acc;
lastbif(N, _Acc) -> lastbif(N - 1, last_mono()).

tailheavy(0, Acc) -> Acc;
tailheavy(N, _Acc) -> tailheavy(N - 1, tail_put()).

tailerror(0, Acc) -> Acc;
tailerror(N, _Acc) -> tailerror(N - 1, try tail_error() catch error:R -> R end).

funtail(N, _Acc) -> fun_loop(N, fun() -> erlang:monotonic_time() end, 0).
fun_loop(0, _F, Acc) -> Acc;
fun_loop(N, F, _Acc) -> fun_loop(N - 1, F, F()).

applytail(N, _Acc) -> apply_loop(N, 0).
apply_loop(0, Acc) -> Acc;
apply_loop(N, _Acc) -> apply_loop(N - 1, apply(?MODULE, tail_mono, [])).
