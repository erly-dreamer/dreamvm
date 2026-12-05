-module(loader_candidate_oracle).
-export([run/0, port_logger/0]).

%% The caller's current directory contains candidate_a and candidate_b.
%% OTP's init script receives their order through -pa. Code server paths and
%% erl_prim_loader paths are separate once boot has completed, so this fixture
%% does not mutate either one after admission.
run() ->
    {erl_prim_loader:get_file("payload.bin"), registered_error(), absent_error()}.

registered_error() ->
    Old = whereis(logger),
    clear_logger(),
    try
        true = register(logger, self()),
        Result = erl_prim_loader:get_file("./candidate_a"),
        Event = receive
                    {log, error, #{label := Label, report := Report},
                     #{pid := Pid, gl := GL, time := Time,
                       error_logger := ErrorLogger}} ->
                        {Label, Report, is_pid(Pid), is_pid(GL),
                         is_integer(Time), ErrorLogger}
                after 5000 ->
                    missing
                end,
        {Result, Event}
    after
        clear_logger(),
        restore_logger(Old)
    end.

absent_error() ->
    Old = whereis(logger),
    clear_logger(),
    try
        erl_prim_loader:get_file("./candidate_a")
    after
        restore_logger(Old)
    end.

port_logger() ->
    Old = whereis(logger),
    clear_logger(),
    OldTrap = process_flag(trap_exit, true),
    Result = try
        Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
        try
            true = register(logger, Port),
            File = erl_prim_loader:get_file("./candidate_a"),
            Signal = receive
                         {'EXIT', Port, badsig} -> badsig
                     after 5000 ->
                         missing
                     end,
            {File, Signal, erlang:port_info(Port) =/= undefined}
        after
            clear_logger(),
            erlang:port_close(Port)
        end
    after
        %% Covers open_port failing too, so a raised open cannot retain the
        %% trap-exit flag or the cleared logger registration.
        process_flag(trap_exit, OldTrap),
        restore_logger(Old)
    end,
    OldTrap = process_flag(trap_exit, OldTrap),
    Old = whereis(logger),
    Result.

clear_logger() ->
    case whereis(logger) of
        undefined -> ok;
        _ -> true = unregister(logger), ok
    end.

restore_logger(undefined) -> ok;
restore_logger(Old) -> true = register(logger, Old), ok.
