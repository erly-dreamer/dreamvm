-module(guards).
-export([is_int/1, is_atom_/1, classify/1]).
is_int(X) -> is_integer(X).
is_atom_(X) -> is_atom(X).
classify(X) when is_integer(X) -> integer;
classify(X) when is_atom(X) -> atom;
classify(_) -> other.
