-module(cpc_self_probe).
-export([run/1]).
run(New) ->
    {module, ?MODULE} = code:load_binary(?MODULE, "v2", New),
    Sync = erlang:check_process_code(self(), ?MODULE),
    Ref = make_ref(),
    async = erlang:check_process_code(self(), ?MODULE, [{async, Ref}]),
    Async = receive {check_process_code, Ref, Result} -> Result after 5000 -> timeout end,
    {Sync, Async, marker}.
