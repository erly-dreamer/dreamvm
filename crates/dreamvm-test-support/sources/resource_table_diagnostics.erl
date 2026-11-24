%% Raw native resource handles remain usable after table diagnostics.
-module(resource_table_diagnostics).
-export([main/1, run/0, persistent/0, ets/0]).

main(_) ->
    io:format("persistent|~p~n", [persistent()]),
    io:format("ets|~p~n", [ets()]).

run() -> {persistent(), ets()}.

persistent() ->
    {ok, File} = file:open("/dev/null", [raw, read, binary]),
    ok = persistent_term:put(?MODULE, File),
    Info = persistent_term:info(),
    ValidInfo = is_map(Info) andalso map_size(Info) =:= 2
        andalso maps:get(count, Info) >= 1
        andalso is_integer(maps:get(memory, Info))
        andalso maps:get(memory, Info) > 0,
    File = persistent_term:get(?MODULE),
    Before = file:position(File, cur),
    true = persistent_term:erase(?MODULE),
    After = file:position(File, cur),
    ok = file:close(File),
    {ValidInfo, Before, After}.

ets() ->
    {ok, File} = file:open("/dev/null", [raw, read, binary]),
    Table = ets:new(resource_table_diagnostics, [set]),
    true = ets:insert(Table, {descriptor, File}),
    Info = ets:info(Table, binary),
    [{descriptor, File}] = ets:lookup(Table, descriptor),
    Before = file:position(File, cur),
    true = ets:delete(Table),
    After = file:position(File, cur),
    ok = file:close(File),
    {Info, Before, After}.
