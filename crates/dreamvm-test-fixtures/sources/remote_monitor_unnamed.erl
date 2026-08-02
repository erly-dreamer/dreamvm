%% Differential oracle for monitor targets on an unnamed node.
%%
%% OTP treats an external pid differently from the {Name, RemoteNode} form
%% while distribution is not started: the pid form returns a reference and
%% immediately delivers noconnection, while the named form raises badarg.
-module(remote_monitor_unnamed).
-export([run/0]).

run() ->
    Pid = binary_to_term(<<131, 88, 119, 11, "remote@host",
                           0:32, 0:32, 0:32>>),
    Ref = monitor(process, Pid),
    PidResult =
        receive
            {'DOWN', Ref, process, Pid, noconnection} -> true
        after 0 ->
            false
        end,
    NamedResult =
        try monitor(process, {worker, 'remote@host'}) of
            _ -> false
        catch
            error:badarg -> true
        end,
    {is_reference(Ref), PidResult, NamedResult}.
