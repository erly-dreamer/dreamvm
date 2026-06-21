%% G6 advanced gen_statem probe: gen_statem:enter_loop/4,5.
%%
%% A process started by proc_lib (NOT gen_statem:start*) can become a fully
%% functional gen_statem by calling gen_statem:enter_loop/4,5. With a {local,
%% Name} server reference the loop also registers the name, so a subsequent
%% gen_statem:call/2 against the registered name is answered by the entered
%% loop. This exercises the enter_loop bootstrap path (no init/1 callback runs
%% -- the caller supplies the initial State + Data directly) and name
%% registration.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   Anonymous enter_loop  : gen_statem:call(Pid, where)  -> st_a
%%   Named enter_loop      : gen_statem:call(Name, where) -> st_a
%%
%% OTP citations:
%%   enter_loop/4,5 -- lib/stdlib/src/gen_statem.erl enter_loop clauses: takes
%%                     Module, Opts, State, Data[, ServerName]; no init/1 call;
%%                     {local, Name} registers via gen:register_name.
-module(g6_statem_adv_enter_loop).
-behaviour(gen_statem).

-export([run/0, enter_anon/1, enter_named/1]).
-export([callback_mode/0, handle_event/4, terminate/3]).

run() ->
    %% Anonymous: no registered name.
    Anon = proc_lib:spawn_link(?MODULE, enter_anon, [self()]),
    receive {ready, Anon} -> ok after 1000 -> error(anon_timeout) end,
    st_a = gen_statem:call(Anon, where),
    ok = gen_statem:stop(Anon),

    %% Named: registered as g6_enter_loop_named.
    Named = proc_lib:spawn_link(?MODULE, enter_named, [self()]),
    receive {ready, Named} -> ok after 1000 -> error(named_timeout) end,
    st_a = gen_statem:call(g6_enter_loop_named, where),
    ok = gen_statem:stop(g6_enter_loop_named),
    pass.

enter_anon(Parent) ->
    Parent ! {ready, self()},
    gen_statem:enter_loop(?MODULE, [], st_a, #{}).

enter_named(Parent) ->
    register(g6_enter_loop_named, self()),
    Parent ! {ready, self()},
    gen_statem:enter_loop(?MODULE, [], st_a, #{}, {local, g6_enter_loop_named}).

callback_mode() -> handle_event_function.

handle_event({call, From}, where, State, _Data) ->
    {keep_state_and_data, [{reply, From, State}]};
handle_event(_T, _C, _State, Data) ->
    {keep_state, Data}.

terminate(_R, _S, _D) -> ok.
