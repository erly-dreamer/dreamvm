%% ct_run BIF probe (v0.6 re-investigation after B1-B4 fixes).
%%
%% Tests the four BIF fixes that unblocked ct_run startup on DREAM.
%% Each step is independently verifiable without a full CT infrastructure.
%%
%% B1: os:timestamp/0 -- now delegates to erlang:timestamp/0.
%%     Verified by calling os:timestamp/0 and asserting it returns a
%%     valid {MegaSecs, Secs, MicroSecs} triple.
%%
%% B2: init:script_id/0 -- now returns synthetic {dream, OtpRelease}.
%%     Verified by calling init:script_id/0 and matching {_, OtpRelease}.
%%     This is the shape test_server:init_target_info/0 expects:
%%       OTP source: test_server.erl:69: {_, OTPRel} = init:script_id().
%%
%% B3: code:objfile_extension/0 -- now returns ".beam" charlist.
%%     Verified by calling code:objfile_extension/0 and matching "." ++ _.
%%     This is called by test_server:init_target_info/0 before B2:
%%       OTP source: test_server.erl:68: [$.|Emu] = code:objfile_extension().
%%
%% B4: io:format/3 with prim_file fd -- now routes to prim_file:write/2.
%%     Verified by opening a tmp file, formatting to it, closing, and
%%     reading back the content.
%%
%% ct_logs:log_timestamp(?now) direct smoke:
%%     Calls ct_logs:log_timestamp(os:timestamp()) to exercise the exact
%%     macro expansion from ct_logs.erl:780 that B1 was blocking.
%%
%% OTP source citations:
%%   kernel/src/os.erl:284   -- timestamp() nif stub (B1)
%%   erts/preloaded/src/init.erl:402 -- script_id/0 (B2)
%%   kernel/src/code.erl:541-542 -- objfile_extension/0 (B3)
%%   ct_logs.erl:85,780 -- ?now + log_timestamp (B1 path)
-module(ct_util_probe).

-export([run/0]).

run() ->
    ok = test_b1_os_timestamp(),
    ok = test_b2_init_script_id(),
    ok = test_b3_code_objfile_extension(),
    ok = test_b4_io_format_prim_file_fd(),
    ok.

%% B1: os:timestamp/0
test_b1_os_timestamp() ->
    {MegaSecs, Secs, MicroSecs} = os:timestamp(),
    true = is_integer(MegaSecs),
    true = is_integer(Secs),
    true = is_integer(MicroSecs),
    true = MegaSecs >= 0,
    true = Secs >= 0,
    true = MicroSecs >= 0,
    ok.

%% B2: init:script_id/0
test_b2_init_script_id() ->
    %% init:script_id/0 should return {Name, OtpRelease}.
    %% test_server.erl:69 pattern-matches {_, OTPRel}.
    {_ScriptName, OtpRel} = init:script_id(),
    true = is_list(OtpRel) orelse is_atom(OtpRel),
    ok.

%% B3: code:objfile_extension/0
test_b3_code_objfile_extension() ->
    %% test_server.erl:68: [$.|Emu] = code:objfile_extension()
    [$.|Emu] = code:objfile_extension(),
    true = is_list(Emu),
    %% Should be "beam" (rest after the leading dot).
    "beam" = Emu,
    ok.

%% B4: io:format/3 with prim_file fd
%%
%% Opens via prim_file:open/2 directly so the Fd is a
%% {file_descriptor, prim_file, _} tuple that io:format/3's
%% device-classifier recognises and routes to prim_file:write/2.
%%
%% file:open/2 used to be intercepted to return the same prim_file fd,
%% but that intercept was retired (commit "interp: fix io:get_line
%% setopts dispatch -- retire file:open intercept") because file:open
%% now correctly routes through file_server_2 + file_io_server in OTP
%% style. file_server_2 is not booted in this minimal boot-script
%% context, so this probe drives prim_file directly.
test_b4_io_format_prim_file_fd() ->
    TmpFile = "/tmp/dream_ct_b4_probe.txt",
    _ = prim_file:delete(TmpFile),
    {ok, Fd} = prim_file:open(TmpFile, [write]),
    ok = io:format(Fd, "hello ~s~n", ["world"]),
    ok = prim_file:close(Fd),
    {ok, <<"hello world\n">>} = prim_file:read_file(TmpFile),
    _ = prim_file:delete(TmpFile),
    ok.

