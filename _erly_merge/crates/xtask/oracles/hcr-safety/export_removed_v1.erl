%% export_removed_v1.erl -- v1 of the export-removed fixture pair.
%%
%% v1 exports f/0; v2 does not. Expected: ExportRemoved finding, Verdict::Unsafe.
-module(export_removed_v1).

-export([f/0, g/1]).

-vsn(1).

-spec f() -> ok.
f() -> ok.

-spec g(term()) -> term().
g(X) -> X.
