-module(receive_foreign_skip_driver).
-export([run/0]).

run() ->
    Parent = self(),
    Target = spawn(fun() ->
        Parent ! ready,
        receive stop -> ok end
    end),
    receive ready -> ok end,
    Target ! target_first,
    Target ! target_second,
    self() ! first,
    self() ! second,
    self() ! third,
    Result = receive_foreign_skip_probe:run(Target),
    After = process_info(self(), messages),
    TargetAfter = process_info(Target, messages),
    Target ! stop,
    {Result, After, TargetAfter}.
