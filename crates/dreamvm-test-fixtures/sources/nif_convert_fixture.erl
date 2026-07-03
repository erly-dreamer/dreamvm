%% Fixture for the NIF-2 typed-conversion dogfood (dreamvm-nif).
%%
%% `echo/1` round-trips any term (encode -> VM -> decode). `make_point/2`
%% builds a map the Erlang way, so the Rust `#[derive(FromTerm)]` map decode is
%% tested against a genuine VM-constructed map (not one Rust built), and
%% `sum_point/1` consumes a Rust-encoded map to prove the map SHAPE matches
%% what Erlang expects.
-module(nif_convert_fixture).
-export([echo/1, make_point/2, sum_point/1]).

echo(X) -> X.

make_point(X, Y) -> #{x => X, y => Y}.

sum_point(#{x := X, y := Y}) -> X + Y.
