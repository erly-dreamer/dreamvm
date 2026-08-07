%% #79 v0.7 SHIP LIST: relup restart-instruction fail-loud probe.
%%
%% DREAM has no in-process ERTS-swap mechanism, so
%% `release_handler:install_release/1` must fail loud with `{error,
%% no_erts_upgrade_path}` for a target release whose `erts_vsn` differs from
%% the one DREAM reports itself as running, and `heart:set_cmd/1` (which the
%% real, unmodified `release_handler.beam` calls for BOTH `restart_emulator`
%% and `restart_new_emulator`) must not crash with `badarg` just because
%% DREAM never runs a `heart` watchdog process. See
%% `docs/design/distribution/cluster-atomic-load.md` §3 for the decided semantics.
%%
%% `release_handler.beam` is deliberately NOT loaded in this probe -- the
%% intercepts under test fire before the real bytecode is ever reached, so
%% the ERTS-mismatch and heart cases are provable without it. The
%% unknown-Vsn case is the negative control proving the intercept does not
%% overreach: it falls through to the ordinary undef path.
-module(release_restart_intercept_test).
-export([
    install_release_bad_erts/0,
    install_release_unknown_vsn/0,
    heart_set_cmd/0,
    heart_get_cmd/0,
    heart_clear_cmd/0
]).

%% Target Vsn "2" is staged (by the Rust probe) in RELEASES with an
%% `erts_vsn` that differs from DREAM's PINNED_ERTS_VERSION.
install_release_bad_erts() ->
    release_handler:install_release("2").

%% Vsn "999" is never staged in RELEASES -- the intercept must find no
%% matching entry and fall through, landing on undef since
%% release_handler.beam is not loaded here.
install_release_unknown_vsn() ->
    release_handler:install_release("999").

heart_set_cmd() ->
    heart:set_cmd("dummy-cmd").

heart_get_cmd() ->
    heart:get_cmd().

heart_clear_cmd() ->
    heart:clear_cmd().
