%% BEAM-side contract for deferred gen_server replies.
%%
%% gen:do_call (gen.erl) tags a call that has a timeout with [alias | Mref],
%% the alias created by erlang:monitor(process, Pid, [{alias, demonitor}]).
%% On timeout it demonitors, which deactivates the alias, so a reply that
%% gen:reply/2 sends to the alias afterwards is dropped instead of reaching
%% the caller's mailbox. The host-runtime test points `prompt/1` and `late/1`
%% at a Rust typed service; `late_beam/0` runs the same contract against a
%% stock gen_server as the control.
-module(late_reply_contract).
-behaviour(gen_server).
-export([prompt/1, late/1, late_beam/0]).
-export([init/1, handle_call/3, handle_cast/2]).

%% A deferred reply within the timeout arrives.
prompt(Server) ->
    gen_server:call(Server, ask, 5000).

%% A deferred reply after the timeout is dropped.
late(Server) ->
    Result = try gen_server:call(Server, ask, 50)
             catch exit:{timeout, _} -> timeout
             end,
    timer:sleep(500),
    {Result, flush()}.

late_beam() ->
    {ok, Pid} = gen_server:start(?MODULE, [], []),
    Result = late(Pid),
    gen_server:stop(Pid),
    Result.

flush() ->
    receive Message -> [Message | flush()] after 0 -> [] end.

init([]) ->
    {ok, nostate}.

%% Answers after 200 ms from another process, like the Rust service.
handle_call(ask, From, State) ->
    spawn(fun() -> timer:sleep(200), gen_server:reply(From, 42) end),
    {noreply, State}.

handle_cast(_, State) ->
    {noreply, State}.
