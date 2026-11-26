%% Fixture for the NIF-2 typed-conversion dogfood (dreamvm-nif).
%%
%% `echo/1` round-trips any term (encode -> VM -> decode). `make_point/2`
%% builds a map the Erlang way, so the Rust `#[derive(FromTerm)]` map decode is
%% tested against a genuine VM-constructed map (not one Rust built), and
%% `sum_point/1` consumes a Rust-encoded map whose `x` and `y` keys the Erlang
%% map pattern requires (extra keys are tolerated), proving the Rust encode
%% emits both required fields. `pairs/0` returns a VM-built LIST of `{Int, Binary}`
%% tuples so the Rust side decodes it as `Vec<(i64, String)>` -- the container
%% codec (v0.8 B2) against a genuine VM-constructed proper list, not one Rust
%% built.
-module(nif_convert_fixture).
-export([echo/1, make_point/2, sum_point/1, pairs/0]).

echo(X) -> X.

make_point(X, Y) -> #{x => X, y => Y}.

sum_point(#{x := X, y := Y}) -> X + Y.

pairs() -> [{1, <<"one">>}, {2, <<"two">>}, {3, <<"three">>}].
