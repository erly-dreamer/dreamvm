-module(xref_demo_util).
-export([double/1, triple/1, quadruple/1]).

double(X)    -> X * 2.
triple(X)    -> X * 3.
quadruple(X) -> X * 4.
