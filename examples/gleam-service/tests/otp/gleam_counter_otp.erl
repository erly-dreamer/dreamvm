-module(gleam_counter_otp).
-behaviour(gen_server).
-export([start_link/0, init/1, handle_call/3, handle_cast/2]).
start_link() -> gen_server:start_link({local, gleam_counter}, ?MODULE, 0, []).
init(Count) ->
    process_flag(trap_exit, true),
    {ok, Count}.
handle_call({add, Amount}, _From, Count) ->
    Next = Count + Amount,
    {reply, {snapshot, self(), Next}, Next}.
handle_cast(_Message, Count) -> {noreply, Count}.
