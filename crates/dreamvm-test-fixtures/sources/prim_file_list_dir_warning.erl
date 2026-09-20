%% Pinned-OTP differential and scheduler-order fixture for
%% prim_file:list_dir/1's undecodable-filename policy.
%%
%% OTP 29.0.5 authority:
%%   erts/preloaded/src/prim_file.erl list_dir_convert/3
%%
%% The Rust oracle stages Unix filenames with invalid UTF-8 bytes. This module
%% keeps the BEAM call real and normalizes only values which cannot be compared
%% across two VMs (pid identities and wall-clock timestamps).
-module(prim_file_list_dir_warning).
-export([
    mode_snapshot/3,
    list_all/1,
    list_tail/1,
    call_then_mark/2,
    collect/1,
    wait/0
]).

mode_snapshot(Dir, Mode, Before) ->
    Invalid = [Name || Name <- Before, is_binary(Name)],
    Valid = [Name || Name <- Before, is_list(Name)],
    Result = prim_file:list_dir(Dir),
    Warnings = case Mode of
        warning -> collect_warnings(Invalid, []);
        ignore -> [];
        error -> []
    end,
    Extra = receive
        Message -> {extra, Message}
    after 0 ->
        none
    end,
    NormalizedWarnings = [normalize_warning(Warning) || Warning <- Warnings],
    {
        Mode,
        sort(Before),
        normalize_result(Result),
        mode_matches(Mode, Result, Invalid, Valid, Warnings),
        sort(NormalizedWarnings),
        Extra =:= none
    }.

list_all(Dir) ->
    prim_file:list_dir_all(Dir).

list_tail(Dir) ->
    prim_file:list_dir(Dir).

call_then_mark(Dir, Observer) ->
    Result = prim_file:list_dir(Dir),
    Observer ! {list_dir_returned, self()},
    Result.

collect(Count) ->
    collect_fixed(Count).

collect_fixed(0) ->
    [];
collect_fixed(1) ->
    receive
        Message1 -> [Message1]
    end;
collect_fixed(2) ->
    receive
        Message1 ->
            receive
                Message2 -> [Message1, Message2]
            end
    end;
collect_fixed(3) ->
    receive
        Message1 ->
            receive
                Message2 ->
                    receive
                        Message3 -> [Message1, Message2, Message3]
                    end
            end
    end.

wait() ->
    receive
        stop -> ok
    end.

collect_warnings([], Acc) ->
    reverse(Acc);
collect_warnings([_ | Remaining], Acc) ->
    receive
        Warning -> collect_warnings(Remaining, [Warning | Acc])
    after 1000 ->
        reverse([{missing, Remaining} | Acc])
    end.

normalize_result({ok, Names}) ->
    {ok, sort(Names)};
normalize_result({error, {no_translation, RawName}}) ->
    {error, no_translation, RawName =:= RawName};
normalize_result(Other) ->
    {unexpected, Other}.

mode_matches(warning, {ok, Names}, Invalid, Valid, Warnings) ->
    sort(Names) =:= sort(Valid) andalso
        warning_names(Warnings) =:= reverse(Invalid);
mode_matches(ignore, {ok, Names}, _Invalid, Valid, []) ->
    sort(Names) =:= sort(Valid);
mode_matches(error, {error, {no_translation, RawName}}, Invalid, _Valid, []) ->
    case reverse(Invalid) of
        [Expected | _] -> RawName =:= Expected;
        [] -> false
    end;
mode_matches(_, _, _, _, _) ->
    false.

warning_names(Warnings) ->
    [RawName ||
        {log, warning, "Non-unicode filename ~p ignored\n", [RawName], _} <- Warnings].

normalize_warning(
    {log, warning, Format, [RawName],
        #{pid := Pid, gl := GroupLeader, time := Time,
          error_logger := ErrorLogger} = Metadata}
) ->
    {
        RawName,
        Format =:= "Non-unicode filename ~p ignored\n",
        Pid =:= self(),
        GroupLeader =:= GroupLeader,
        Time =:= Time,
        Metadata =:= Metadata,
        ErrorLogger =:= #{tag => warning_msg}
    };
normalize_warning(Other) ->
    {malformed, Other}.

reverse(List) ->
    reverse(List, []).

reverse([], Acc) ->
    Acc;
reverse([Head | Tail], Acc) ->
    reverse(Tail, [Head | Acc]).

sort(List) ->
    sort(List, []).

sort([], Acc) ->
    Acc;
sort([Head | Tail], Acc) ->
    sort(Tail, insert(Head, Acc)).

insert(Value, []) ->
    [Value];
insert(Value, [Head | Tail]) when Value =< Head ->
    [Value, Head | Tail];
insert(Value, [Head | Tail]) ->
    [Head | insert(Value, Tail)].
