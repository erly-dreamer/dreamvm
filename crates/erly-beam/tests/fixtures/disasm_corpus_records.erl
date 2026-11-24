-module(disasm_corpus_records).

-export([
    access_wildcard/1,
    bif3_guard/1,
    build/2,
    is_any_record/1,
    is_point_record/1,
    match_point/1,
    update/2,
    update_wildcard/2
]).

-record #point{x = 0, y = 0, tag = local}.

build(X, Y) ->
    #point{x = X, y = Y}.

update(Point, X) ->
    Point#point{x = X}.

update_wildcard(Point, X) ->
    Point#_{x = X}.

match_point(#point{x = X, y = Y}) ->
    {X, Y};
match_point(_) ->
    error.

access_wildcard(Point) ->
    Point#_.x.

is_any_record(Term) when is_record(Term) ->
    true;
is_any_record(_) ->
    false.

is_point_record(Term) when is_record(Term, ?MODULE, point) ->
    true;
is_point_record(_) ->
    false.

bif3_guard(N) when is_integer(N, 1, 10) ->
    in_range;
bif3_guard(_) ->
    out_of_range.
