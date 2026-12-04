-module(dream_prim_tty_init_probe).
-export([main/0]).

wait_ack(Name, 0) ->
    Last = file:read_file(filename:join(os:getenv("TTY_ACK_DIR"), Name)),
    case Last of
        {ok, <<"ok">>} -> ok;
        _ -> erlang:error({ack_timeout, Name, Last})
    end;
wait_ack(Name, Left) ->
    File = filename:join(os:getenv("TTY_ACK_DIR"), Name),
    case file:read_file(File) of
        {ok, <<"ok">>} -> ok;
        _ -> timer:sleep(25), wait_ack(Name, Left - 1)
    end.

step(Name) ->
    io:format("TTY_STEP=~s~n", [Name]),
    wait_ack(Name, 200).

main() ->
    true = register(dream_prim_tty_probe, self()),
    ok = prim_tty:load(),
    %% The outer tuples and nested values must be ignored by tty_init's
    %% `input` lookup even when the option map is no longer flat.
    Ignored = maps:from_list([
        {{I, #{nested => #{I => [I]}}}, #{payload => [I]}}
        || I <- lists:seq(1, 256)]),
    Base = Ignored#{input => disabled, output => cooked, ofd => stdout},
    State0 = prim_tty:init(Base),
    step("disabled"),
    Raw = Base#{input := raw},
    State1 = prim_tty:reinit(State0, Raw),
    step("raw"),
    State2 = prim_tty:reinit(State1, Raw),
    true = State2 =:= State1,
    step("raw_again"),
    _State3 = prim_tty:reinit(State2, Raw#{input := cooked}),
    step("cooked"),
    halt(0).
