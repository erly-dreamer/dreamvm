#!/usr/bin/env escript
%% ttb/probe.erl -- canonical-implementation probe for the
%% rizer-ttb differential oracle.
%%
%% Reads one TTB session directory path per line on stdin.
%% Drives ttb:format/1 over the session and emits one TSV line
%% per directory:
%%
%%   <basename>\tsession\t<node_count>\t<event_count>\t<sorted-hex-of-events>
%%
%% On error:
%%   <basename>\terror:<class>:<reason>

-mode(compile).

main([]) ->
    %% Silence info reports.
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(strip_eol(Line)),
            each_line()
    end.

strip_eol(L) -> string:trim(L, trailing, "\r\n").

handle("") -> ok;
handle(Path) ->
    Basename = filename:basename(Path),
    try
        probe_session(Path, Basename)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [Basename, Class, Reason])
    end.

probe_session(Path, Basename) ->
    %% Use a custom format handler that captures each event into
    %% an ETS-like accumulator, so we can hex-encode and emit a
    %% deterministic digest.
    Self = self(),
    Handler = {
        fun(_Fd, Trace, _Traci, Acc) ->
            %% Skip TTB's end-of-stream marker; it is a formatter
            %% artefact, not a real trace event, and the rizer-ttb
            %% reader does not emit it.
            case Trace of
                end_of_trace -> Acc;
                _ -> Self ! {ttb_event, Trace}, Acc
            end
        end,
        []
    },
    %% Discover .ti files to derive the node count.
    TiFiles = filelib:wildcard(filename:join(Path, "*.ti")),
    NodeCount = length(TiFiles),
    %% Redirect ttb's own formatter output to a sink file so it
    %% does not interleave with our probe TSV on stdout.
    SinkFile = "/tmp/ttb-probe-sink-" ++ integer_to_list(erlang:unique_integer([positive])),
    ttb:format(Path, [{handler, Handler}, {out, SinkFile}, {disable_sort, false}]),
    file:delete(SinkFile),
    %% Drain the message queue.
    Events = drain([]),
    Hexes = lists:sort([bin_to_hex(term_to_binary(E)) || E <- Events]),
    io:format("~s\tsession\t~b\t~b\t~s~n",
              [Basename, NodeCount, length(Events),
               string:join(Hexes, ",")]).

drain(Acc) ->
    receive
        {ttb_event, E} -> drain([E | Acc])
    after 100 ->
        lists:reverse(Acc)
    end.

bin_to_hex(B) when is_binary(B) ->
    lists:flatten([io_lib:format("~2.16.0b", [Byte])
                   || <<Byte:8>> <= B]).
