-module(bool_ops).
-export([all_true/0, mixed/2, nested/1]).

all_true() -> true andalso true.
mixed(A, B) -> A andalso (B orelse false).
nested(X) -> (X > 0) andalso (X < 100) andalso (X rem 2 =:= 0).
