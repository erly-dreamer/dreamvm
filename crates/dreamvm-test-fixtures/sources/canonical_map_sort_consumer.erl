%% Real Jiffy return_maps consumer for the scheduler's source-order map path.
-module(canonical_map_sort_consumer).
-export([run/3, duplicate_control/0]).

duplicate_control() ->
    Decoded = jiffy:decode(<<"{\"duplicate\":1,\"duplicate\":2}">>,
                           [return_maps]),
    case Decoded =:= #{<<"duplicate">> => 2} of
        true -> ok;
        false -> erlang:error({duplicate_key_mismatch, Decoded})
    end.

run(Json, Expected, Repeats)
  when is_binary(Json), is_map(Expected), is_integer(Repeats), Repeats > 0 ->
    repeat_decode(Json, Expected, Repeats, 0).

repeat_decode(_Json, _Expected, 0, Digest) ->
    {ok, Digest};
repeat_decode(Json, Expected, Remaining, Digest) ->
    Decoded = jiffy:decode(Json, [return_maps]),
    case Decoded =:= Expected of
        true ->
            repeat_decode(Json, Expected, Remaining - 1,
                          Digest + map_size(Decoded));
        false ->
            erlang:error({canonical_map_mismatch, Remaining})
    end.
