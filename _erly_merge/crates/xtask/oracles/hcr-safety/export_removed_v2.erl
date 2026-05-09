%% export_removed_v2.erl -- v2 of the export-removed fixture pair.
%%
%% f/0 is no longer exported. Expected: ExportRemoved finding, Verdict::Unsafe.
-module(export_removed_v1).

-export([g/1]).

-vsn(2).

f() -> ok.

-spec g(term()) -> term().
g(X) -> X.
