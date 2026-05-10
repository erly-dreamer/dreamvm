-module(xref_demo_dep).
-export([run/0, legacy/0]).
-deprecated([{legacy, 0}]).

run()    -> ok.
legacy() -> ok.
