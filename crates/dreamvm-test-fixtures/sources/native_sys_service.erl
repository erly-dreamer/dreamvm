%% Ordinary OTP gen_server is the counterpart for native service sys controls.
-module(native_sys_service).
-behaviour(gen_server).
-export([start/0, roundtrip/1, run/0, held_callback/1,
         init/1, handle_call/3, handle_cast/2, handle_info/2]).

start() -> gen_server:start(?MODULE, [], []).
init([]) -> {ok, 0}.
handle_call({inspect}, _, State) -> {reply, {self(), State}, State};
handle_call({push_call}, _, State) ->
    Next = State * 10 + 1,
    {reply, {self(), Next}, Next};
handle_call({hold, Observer}, _, State) ->
    ok = held_callback(Observer),
    {reply, {self(), State}, State}.
handle_cast(cast, State) -> {noreply, State * 10 + 2}.
handle_info(info, State) -> {noreply, State * 10 + 3}.

held_callback(Observer) ->
    Observer ! {callback_entered, self()},
    receive callback_release -> ok end.

run() ->
    {ok, Pid} = start(),
    Result = roundtrip(Pid),
    ok = gen_server:stop(Pid),
    Result.

roundtrip(Pid) ->
    {Pid, 0} = gen_server:call(Pid, {inspect}),
    ok = sys:suspend(Pid, 2000),
    ok = sys:suspend(Pid, 2000),
    Request = gen_server:send_request(Pid, {push_call}),
    ok = gen_server:cast(Pid, cast),
    Pid ! info,
    {messages, Original = [{'$gen_call', _, {push_call}}, {'$gen_cast', cast}, info]} =
        process_info(Pid, messages),
    0 = sys:get_state(Pid, 2000),
    ok = status(Pid, suspended),
    %% System replies must not withdraw or relocate any ordinary message.
    {messages, Original} = process_info(Pid, messages),
    ok = sys:resume(Pid, 2000),
    {reply, {Pid, 1}} = gen_server:wait_response(Request, 2000),
    {Pid, 123} = gen_server:call(Pid, {inspect}),
    ok = status(Pid, running),
    ok = sys:resume(Pid, 2000),
    {message_queue_len, 0} = process_info(Pid, message_queue_len),
    {true, true, true}.

status(Pid, Expected) ->
    {status, Pid, {module, Module}, [Dictionary, Expected, _Parent, Debug, _Formatted]} =
        sys:get_status(Pid, 2000),
    true = is_atom(Module),
    true = is_list(Dictionary),
    true = is_list(Debug),
    ok.
