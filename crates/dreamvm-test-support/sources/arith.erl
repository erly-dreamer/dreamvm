-module(arith).
-export([add/2, sub/2, mul/2, div_/2, rem_/2]).
add(A, B) -> A + B.
sub(A, B) -> A - B.
mul(A, B) -> A * B.
div_(A, B) -> A div B.
rem_(A, B) -> A rem B.
