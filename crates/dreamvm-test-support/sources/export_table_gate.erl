%% export_table_gate: cross-module dispatch must honour the export table.
%%
%% In BEAM, a remote call (`Mod:Fun(...)` / `apply(Mod, Fun, Args)` /
%% the `call_ext` family) can only reach an EXPORTED function. A private
%% (non-exported) function has no external MFA route (locals reach it by
%% intra-module `call` or a captured fun). DREAM previously resolved every
%% cross-module MFA against the module's FULL function table, so an
%% external caller could reach a private function -- a silent BEAM-compat
%% divergence. Real Elixir hits this: `Float.round/3` is a PRIVATE helper
%% (kept alive by `Float.round/2`'s local call to it); `Float.round(x, p,
%% mode)` raises `undef` on OTP but returned a value on the pre-fix DREAM.
%%
%% The cross-module forms here are DYNAMIC (`apply(?MODULE, F, Args)` /
%% `M:F(...)` with `F`/`M` bound at runtime) so erlc cannot fold them into
%% a static intra-module `call` -- that fold is exactly what makes a
%% statically-written `?MODULE:secret(41)` reach the local function. The
%% private `secret/1` is kept in the loaded module (erlc drops a private
%% function referenced ONLY by a dynamic apply) by `pub/1`'s local call to
%% it.
%%
%% `dyn_priv/2` and `dyn_remote/2` reach the resident private `secret/1`
%% cross-module and must raise `undef` (caught -> the atom `undef`);
%% `via_export/0` reaches the EXPORTED `public/1` and returns its value.
%%
%% OTP 29.0.1 oracle (verified live, `erlc` + `erl -noshell`):
%%   dyn_priv/2   -> undef    dyn_remote/2 -> undef    via_export/0 -> 52
-module(export_table_gate).
-export([dyn_priv/2, dyn_remote/2, via_export/0, public/1]).

%% Exported: reachable cross-module.
public(N) -> N + 1.

%% Private: only reachable via intra-module `call`. Kept alive in the
%% loaded module by `keep_secret_alive/1`'s local call (erlc prunes a
%% private function referenced solely by a dynamic apply).
secret(N) -> N + 10.

keep_secret_alive(N) -> secret(N).

%% Dynamic apply/3 to the resident private `secret/1` -> undef on OTP.
dyn_priv(F, Args) ->
    try
        apply(?MODULE, F, Args),
        no_raise
    catch
        error:undef -> undef
    end.

%% Dynamic remote-call (`M:F(...)`, both runtime-bound) to the private
%% `secret/1` -> undef on OTP.
dyn_remote(M, F) ->
    try
        M:F(41),
        no_raise
    catch
        error:undef -> undef
    end.

%% Cross-module form to an EXPORTED function -> the real value (51 + 1).
%% Also the live reference that keeps `secret/1` in the module: routes
%% through `keep_secret_alive/1` so the private function survives erlc.
via_export() ->
    _ = keep_secret_alive(0),
    apply(?MODULE, public, [51]).
