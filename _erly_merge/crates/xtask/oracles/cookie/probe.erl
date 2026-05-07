#!/usr/bin/env escript
%%! -noshell

%% Cookie validation probe.
%%
%% Reads file paths from stdin (one per line) and runs OTP's exact
%% read_cookie/1 + check_attributes/4 + check_cookie/2 + check_cookie1/2
%% logic on each. The OTP source is `lib/kernel/src/auth.erl` lines
%% 479-538; the body of these functions is copied here verbatim so the
%% oracle is genuinely OTP-equivalent rather than an OTP-rule
%% reimplementation. When OTP changes the rules a regeneration cycle
%% pulls in the new behaviour.
%%
%% Output per input line: one of
%%   ok:<hex of validated body>
%%   error:not_regular_file:<type-atom>
%%   error:bad_perms
%%   error:empty
%%   error:bad_chars
%%   error:io:<reason-atom>

-include_lib("kernel/include/file.hrl").

main(_) ->
    Lines = read_lines(),
    lists:foreach(fun process/1, Lines).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        Line -> [string:trim(Line) | read_lines()]
    end.

process(Path) ->
    Outcome = read_cookie(Path),
    io:format("~s~n", [render(Outcome)]).

%% --- copied from auth.erl, with verdict tagging instead of
%% --- error-string formatting.

read_cookie(Name) ->
    case file:raw_read_file_info(Name) of
        {ok, #file_info {type=Type, mode=Mode, size=Size}} ->
            case check_attributes(Type, Mode, os:type()) of
                ok -> read_cookie(Name, Size);
                Error -> Error
            end;
        {error, Reason} ->
            {error, {io, Reason}}
    end.

read_cookie(Name, Size) ->
    case file:open(Name, [raw, read]) of
        {ok, File} ->
            case file:read(File, Size) of
                {ok, List} ->
                    ok = file:close(File),
                    check_cookie(List, []);
                {error, Reason} ->
                    {error, {io, Reason}}
            end;
        {error, Reason} ->
            {error, {io, Reason}}
    end.

%% Verbatim from auth.erl::check_attributes/4 with verdict tags.
check_attributes(Type, _Mode, _Os) when Type =/= regular ->
    {error, {not_regular_file, Type}};
check_attributes(_Type, Mode, {unix, _}) when (Mode band 8#077) =/= 0 ->
    {error, bad_perms};
check_attributes(_Type, _Mode, _Os) ->
    ok.

check_cookie([Letter|Rest], Result) when $\s =< Letter, Letter =< $~ ->
    check_cookie(Rest, [Letter|Result]);
check_cookie([X|Rest], Result) ->
    check_cookie1([X|Rest], Result);
check_cookie([], Result) ->
    check_cookie1([], Result).

check_cookie1([$\n|Rest], Result) ->
    check_cookie1(Rest, Result);
check_cookie1([$\r|Rest], Result) ->
    check_cookie1(Rest, Result);
check_cookie1([$\s|Rest], Result) ->
    check_cookie1(Rest, Result);
check_cookie1([_|_], _Result) ->
    {error, bad_chars};
check_cookie1([], []) ->
    {error, empty};
check_cookie1([], Result) ->
    {ok, lists:reverse(Result)}.

%% --- output rendering.

render({ok, Body}) ->
    "ok:" ++ bin_to_hex(list_to_binary(Body));
render({error, {not_regular_file, Type}}) ->
    "error:not_regular_file:" ++ atom_to_list(Type);
render({error, bad_perms}) ->
    "error:bad_perms";
render({error, empty}) ->
    "error:empty";
render({error, bad_chars}) ->
    "error:bad_chars";
render({error, {io, Reason}}) ->
    "error:io:" ++ atom_to_list(Reason).

bin_to_hex(Bin) ->
    [hex_byte(B) || <<B>> <= Bin].

hex_byte(B) ->
    [hex_nibble(B bsr 4), hex_nibble(B band 16#0F)].

hex_nibble(N) when N < 10 -> N + $0;
hex_nibble(N) -> N - 10 + $a.
