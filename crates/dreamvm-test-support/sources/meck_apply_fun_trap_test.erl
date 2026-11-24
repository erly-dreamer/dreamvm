%% meck/proper apply_fun trap+resume (#183/#132).
%%
%% meck and property-test frameworks build FUNs dynamically and apply them via
%% `apply/2`, `erlang:apply/3`, or a direct `Fun(Args)`. A mocked fun (or the
%% gen_server it delegates to) frequently BLOCKS in a `receive`. The applied
%% fun must SUSPEND on the empty mailbox and RESUME with its captured env +
%% X-registers intact when the message arrives -- identical to a direct-call
%% trap+resume. The fun-apply is just a call shape; a trap inside it is a plain
%% call-frame suspend, not a special case.
%%
%% Handshake: each worker sends `entered` to the parent from INSIDE the applied
%% fun, immediately before the `receive`. A send does not yield, so the worker
%% reaches the `receive` and traps on the empty mailbox before the parent's
%% reply is enqueued; the parent blocks on `entered` until the worker is about
%% to park. This makes the SUSPEND deterministic (not a timing coincidence).
%%
%% Every applied fun captures `Base` (or another free var), so a correct result
%% also proves the fun ENV survived the trap.
%%
%% OTP 29.0.1 oracle (verified live, erlc + erl -noshell):
%%   apply2_receive/0       -> 108
%%   direct_receive/0       -> 108
%%   apply3_to_fun_receive/0-> 108
%%   nested_apply_receive/0 -> 108
%%   meck_style_dynamic/0   -> 42
%%   multi_resume/0         -> 15
-module(meck_apply_fun_trap_test).
-export([apply2_receive/0, direct_receive/0, apply3_to_fun_receive/0,
         nested_apply_receive/0, meck_style_dynamic/0, multi_resume/0]).
-export([run/1]).

%% apply/2 of a dynamically-built fun that traps in `receive`, capturing Base.
apply2_receive() ->
    Parent = self(),
    Base = 100,
    TrapFun = fun() ->
        Parent ! entered,
        receive {go, V} -> Base + V end
    end,
    Worker = spawn(fun() -> Parent ! {result, apply(TrapFun, [])} end),
    receive entered -> ok end,
    Worker ! {go, 8},
    receive {result, R} -> R after 5000 -> timeout end.

%% Direct `Fun()` application (call_fun2 path) -- the control: apply/2 must
%% match this.
direct_receive() ->
    Parent = self(),
    Base = 100,
    TrapFun = fun() ->
        Parent ! entered,
        receive {go, V} -> Base + V end
    end,
    Worker = spawn(fun() -> Parent ! {result, TrapFun()} end),
    receive entered -> ok end,
    Worker ! {go, 8},
    receive {result, R} -> R after 5000 -> timeout end.

%% erlang:apply/3 (MFA) reaching a fun-apply that traps: apply(?MODULE, run, [F]).
apply3_to_fun_receive() ->
    Parent = self(),
    Base = 100,
    TrapFun = fun() ->
        Parent ! entered,
        receive {go, V} -> Base + V end
    end,
    Worker = spawn(fun() ->
        Parent ! {result, erlang:apply(?MODULE, run, [TrapFun])}
    end),
    receive entered -> ok end,
    Worker ! {go, 8},
    receive {result, R} -> R after 5000 -> timeout end.

run(F) -> F().

%% apply/2 of a fun that itself apply/2's the inner trapping fun: two normal
%% call frames must survive the trap.
nested_apply_receive() ->
    Parent = self(),
    Base = 100,
    Inner = fun() ->
        Parent ! entered,
        receive {go, V} -> Base + V end
    end,
    Outer = fun() -> apply(Inner, []) end,
    Worker = spawn(fun() -> Parent ! {result, apply(Outer, [])} end),
    receive entered -> ok end,
    Worker ! {go, 8},
    receive {result, R} -> R after 5000 -> timeout end.

%% meck-style dynamic dispatch: a list of {Key, Fun} expectations (built at
%% runtime), matched by a runtime key, then applied. The matched fun traps in
%% `receive` and computes from the delivered arg -- the exact meck mock shape.
meck_style_dynamic() ->
    Parent = self(),
    Expectations = [
        {add, fun() -> Parent ! entered, receive {arg, X} -> X + 1 end end},
        {mul, fun() -> Parent ! entered, receive {arg, X} -> X * 7 end end}
    ],
    Key = mul,
    {Key, Mock} = lists:keyfind(Key, 1, Expectations),
    Worker = spawn(fun() -> Parent ! {result, apply(Mock, [])} end),
    receive entered -> ok end,
    Worker ! {arg, 6},
    receive {result, R} -> R after 5000 -> timeout end.

%% The applied fun traps TWICE (two sequential receives), accumulating across
%% both suspend/resume cycles through the same applied-fun frame.
multi_resume() ->
    Parent = self(),
    TrapFun = fun() ->
        Parent ! entered,
        A = receive {a, Av} -> Av end,
        Parent ! got_a,
        B = receive {b, Bv} -> Bv end,
        A + B
    end,
    Worker = spawn(fun() -> Parent ! {result, apply(TrapFun, [])} end),
    receive entered -> ok end,
    Worker ! {a, 10},
    receive got_a -> ok end,
    Worker ! {b, 5},
    receive {result, R} -> R after 5000 -> timeout end.
