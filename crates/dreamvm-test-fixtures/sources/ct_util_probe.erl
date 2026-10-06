%% Common Test startup primitives on the actual OTP wrappers.
%% Validate timestamp and boot-header shapes, the bytecode suffix, and
%% formatted raw-file output. Raw descriptors are not io device processes.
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
    %% init:script_id/0 returns the actual boot header name and version.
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

%% B4: formatted output through a raw prim_file descriptor.
%%
%% OTP io:request/3 accepts a PID or registered device name, not a raw
%% file_descriptor tuple. Format to iodata and pass it to prim_file:write/2.
%% The separate file-device probe covers io:format/3 with file:open/2.
test_b4_io_format_prim_file_fd() ->
    TmpFile = "/tmp/dream_ct_b4_probe.txt",
    _ = prim_file:delete(TmpFile),
    {ok, Fd} = prim_file:open(TmpFile, [write]),
    try io:format(Fd, "unexpected raw-device output", []) of
        _ -> error(raw_descriptor_accepted_as_io_device)
    catch
        error:function_clause -> ok
    end,
    ok = prim_file:write(Fd, io_lib:format("hello ~s~n", ["world"])),
    ok = prim_file:close(Fd),
    {ok, <<"hello world\n">>} = prim_file:read_file(TmpFile),
    _ = prim_file:delete(TmpFile),
    ok.

