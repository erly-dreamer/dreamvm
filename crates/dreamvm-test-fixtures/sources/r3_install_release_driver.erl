%% R3 install_release end-to-end driver: runs a real `systools:make_relup`
%% upgrade script over a live SUPERVISED gen_server on DREAM's interpreter,
%% exactly as `release_handler` does on C BEAM, and returns the gen_server's
%% before/after state so the Rust harness can differential it against C BEAM.
%%
%% This is the empirical proof for R3 (release-handling design doc, §4 R3):
%% `release_handler:install_release/1` drives a relup's per-process upgrade by
%% feeding the relup's upgrade-instruction list to
%% `release_handler_1:eval_script/5` (lib/sasl/src/release_handler_1.erl:90),
%% which interprets, in order:
%%   {load_object_code, {App, Vsn, Mods}}   read the v2 .beam from the lib dir
%%   point_of_no_return                      replace_path for the new libs
%%   {suspend,    [Mod]}                     sys:suspend/1 each supervised proc
%%   {load,       {Mod, _, _}}               code:load_binary/3 (v1 -> old)
%%   {code_change, up, [{Mod, Extra}]}       sys:change_code/4 the suspended proc
%%   {resume,     [Mod]}                     sys:resume/1
%%   {load,       ...} (sup + app callbacks) code:load_binary/3
%%
%% `eval_script/5`'s `{suspend, ...}` instruction walks
%% `release_handler_1:get_supervised_procs/0` (the Chain-A P0 magic function,
%% proven green) to find the live pids -- so the gen_server MUST be a supervised
%% child of a real OTP application booted through the application_controller.
%% This driver boots `r3_relup_app` through `application_controller:
%% start_application/2` (the B1b-proven path) so its supervision tree is live
%% and AC-tracked before the relup runs.
%%
%% run(RelupPath, LibDir) loads + starts the v1 app, increments the v1 server
%% twice (state {2, v1}), reads the committed relup with file:consult/1
%% (exercising DREAM's file I/O), runs the up-script, and reads the post-state
%% back via sys:get_state/1. The v2 code_change/3 transforms {Count, v1} into
%% {Count, v2, {OldVsn, Extra}}, so a successful upgrade is observable in the
%% returned term:
%%   {pass, PreState, PostState, EvalResult}
%% with PreState = {2, v1} and PostState = {2, v2, {"1", {extra, r3}}}.
%% Any failure (a wrong shape, a code_change that did not fire, a suspend that
%% found no procs) crashes with a badmatch the probe captures.
-module(r3_install_release_driver).
-export([run/2]).

app_resource() ->
    {application, r3_relup_app,
     [{description, "R3 relup test app"},
      {vsn, "1"},
      {modules, [r3_relup_app, r3_relup_sup, r3_relup_server]},
      {registered, [r3_relup_sup, r3_relup_server]},
      {applications, []},
      {env, []},
      {mod, {r3_relup_app, []}}]}.

run(RelupPath, LibDir) ->
    %% Boot the v1 app through the AC so r3_relup_server runs as a supervised
    %% child the suspend instruction's get_supervised_procs/0 walk can find.
    ok = application:load(app_resource()),
    ok = application_controller:start_application(r3_relup_app, permanent),

    Pid = whereis(r3_relup_server),
    true = is_pid(Pid),

    %% Drive the v1 server: count -> 2, tag still v1.
    ok = r3_relup_server:increment(Pid),
    ok = r3_relup_server:increment(Pid),
    PreState = sys:get_state(Pid),
    {2, v1} = PreState,

    %% Read the committed relup (file:consult exercises DREAM file I/O) and
    %% extract the single up-script for the "1" -> "2" upgrade.
    {ok, [{"2", [{"1", _Descr, UpScript}], _Down}]} = file:consult(RelupPath),

    %% The lib dir holding the v2 .beam set the load_object_code instruction
    %% reads. eval_script/5 needs LibDirs (for load_object_code) and NewLibs
    %% (for point_of_no_return's code:replace_path). Both reference the same dir.
    LibDirs = [{r3_relup_app, "2", LibDir}],
    NewLibs = LibDirs,

    %% Run the upgrade. release_handler_1:eval_script/5 is OTP's own low-level
    %% relup interpreter (the same one release_handler:install_release/1 calls
    %% through eval_script/1); we run it UNMODIFIED on DREAM.
    EvalResult = release_handler_1:eval_script(UpScript, [], LibDirs, NewLibs, []),
    {ok, _Unpurged} = EvalResult,

    %% Read the post-upgrade state. The v2 code_change/3 transformed the v1
    %% state {2, v1} into {2, v2, {OldVsn, Extra}}; OldVsn is the v1 module's
    %% -vsn("1"), Extra is the relup's {extra, r3}.
    PostState = sys:get_state(Pid),
    {2, v2, {"1", {extra, r3}}} = PostState,

    %% The server still answers calls after the upgrade (count carried over).
    ok = r3_relup_server:increment(Pid),
    {3, v2, {"1", {extra, r3}}} = sys:get_state(Pid),

    {pass, PreState, PostState, EvalResult}.
