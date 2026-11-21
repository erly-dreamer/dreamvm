%% BEAM steps a Rust process asks its scheduler to run in its own process, so
%% they act on that process as OTP code would. The module's other functions,
%% `start_native_child/6` and `halt_vm/1`, are native BIFs that
%% `native_children` registers.
-module('__dreamvm_host').
-export([set_trap_exit/1, raise_exit/1, stop_service/5]).

-include_lib("kernel/include/logger.hrl").

%% `process_flag(trap_exit, Enabled)` for the calling process.
set_trap_exit(Enabled) ->
    process_flag(trap_exit, Enabled).

%% Exits the calling process with `Reason`.
raise_exit(Reason) ->
    exit(Reason).

%% Ends a Rust service that stopped with `Reason` as `gen_server:terminate/10`
%% ends a gen_server once its `terminate` callback has run: unless `Reason` is
%% `normal`, `shutdown` or `{shutdown, _}`, it logs the `{gen_server,
%% terminate}` report `gen_server:error_info/7` logs, then exits with `Reason`.
%% `Name` is the registered name or the pid, `Msg` the message being handled,
%% `State` what `sys:get_state/1` shows, and `Client` the calling pid or
%% `undefined`.
stop_service(Name, Msg, State, Client, Reason) ->
    case Reason of
        normal -> ok;
        shutdown -> ok;
        {shutdown, _} -> ok;
        _ ->
            ?LOG_ERROR(#{label => {gen_server, terminate},
                         name => Name,
                         last_message => Msg,
                         state => State,
                         log => [],
                         reason => Reason,
                         client_info => client_stacktrace(Client),
                         process_label => proc_lib:get_label(self())},
                       #{domain => [otp],
                         report_cb => fun gen_server:format_log/2,
                         error_logger => #{tag => error,
                                           report_cb => fun gen_server:format_log/1}})
    end,
    exit(Reason).

%% `gen_server`'s `client_stacktrace/1`.
client_stacktrace(undefined) ->
    undefined;
client_stacktrace(From) when is_pid(From), node(From) =:= node() ->
    case process_info(From, [current_stacktrace, registered_name]) of
        undefined ->
            {From, dead};
        [{current_stacktrace, Stacktrace}, {registered_name, []}] ->
            {From, {From, Stacktrace}};
        [{current_stacktrace, Stacktrace}, {registered_name, Name}] ->
            {From, {Name, Stacktrace}}
    end;
client_stacktrace(From) when is_pid(From) ->
    {From, remote}.
