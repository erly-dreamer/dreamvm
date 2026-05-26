-module(exceptions).
-export([raise_error/1, raise_throw/1, raise_exit/1, divide/2]).
raise_error(Reason) -> erlang:error(Reason).
raise_throw(Value) -> throw(Value).
raise_exit(Reason) -> erlang:exit(Reason).
divide(_A, 0) -> erlang:error(badarith);
divide(A, B) -> A div B.
