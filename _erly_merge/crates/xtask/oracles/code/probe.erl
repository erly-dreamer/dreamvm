#!/usr/bin/env escript
%%! -noshell
%% code_probe.erl -- Erlang side of the erly-code differential oracle.
%%
%% Pins the `code:all_loaded/0`, `code:which/1`, `code:module_status/1,0`,
%% `code:get_path/0`, `code:get_mode/0`, `code:where_is_file/1`,
%% `code:is_loaded/1`, `code:purge/1`, `code:soft_purge/1`, the code-path
%% family (`add_path`, `add_patha`, `add_pathz`, `add_paths`, `add_pathsa`,
%% `add_pathsz`, `del_path`, `del_paths`, `set_path`, `replace_path`,
%% `clear_cache`), and the code-loading family (`load_file`, `load_abs`,
%% `load_binary`, `ensure_loaded`, `ensure_modules_loaded`, `delete`) BIF
%% decoders against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. The peer
%%   already has all kernel/stdlib modules loaded from boot. Before running
%%   the purge/soft_purge scenarios the probe compiles and loads a fresh
%%   ephemeral module (`oracle_eph`) on the peer so those BIFs have a real
%%   loaded module to act on. `load_binary_loaded` and `delete_true` share a
%%   third ephemeral module (`oracle_lb`), loaded via `code:load_binary/3`
%%   through the RPC path (rather than `peer:call`) so the captured reply is
%%   the real `load_binary/3` wire shape, then deleted by the `delete_true`
%%   scenario.
%%
%%   Scenarios run in a fixed order (see the input TSV) because the
%%   code-path-mutating scenarios (`add_path_added`, `del_path_deleted`,
%%   `replace_path_added`, `set_path_set`) build on each other's effects:
%%   `add_path_added` adds `/tmp` to the path; `del_path_deleted` removes it
%%   again. Module-loading scenarios never remove already-loaded modules, so
%%   they are insensitive to path-mutation order.
%%
%%   For each scenario:
%%     1. Invokes the declared BIF via rpc:call(PeerNode, ...) so the raw
%%        reply carries the rpc exception-wrapping that the erly-code
%%        decoders will see.
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:
%%     all_loaded           -- code:all_loaded/0
%%     which_present        -- code:which(kernel)      (always loaded)
%%     which_absent         -- code:which(oracle_absent_xyz)  (not loaded)
%%     which_preloaded      -- code:which(erlang)      (preloaded)
%%     module_status_loaded -- code:module_status(kernel)    (loaded)
%%     module_status_not_loaded -- code:module_status(oracle_absent_xyz)
%%     get_path             -- code:get_path/0
%%     get_mode             -- code:get_mode/0
%%     purge_no_kill        -- code:purge(oracle_eph)  (no processes; false)
%%     soft_purge_purged    -- code:soft_purge(oracle_eph2)  (true)
%%     load_binary_loaded   -- code:load_binary(oracle_lb, ..., Bin)
%%     load_file_nofile     -- code:load_file(oracle_absent_xyz)
%%     load_abs_nofile      -- code:load_abs("/definitely/absent/path_xyz")
%%     ensure_loaded_already -- code:ensure_loaded(lists) (already loaded)
%%     ensure_loaded_nofile  -- code:ensure_loaded(oracle_absent_xyz2)
%%     ensure_modules_loaded_ok -- code:ensure_modules_loaded([lists,kernel])
%%     delete_true           -- code:delete(oracle_lb) (just loaded, no old
%%                               version, so delete succeeds)
%%     add_path_added         -- code:add_pathz("/tmp")
%%     add_path_bad_directory -- code:add_pathz("/definitely/absent/dir_xyz")
%%     del_path_not_found     -- code:del_path("/definitely/absent/dir_xyz2")
%%     del_path_deleted       -- code:del_path("/tmp") (added above)
%%     replace_path_added        -- code:replace_path(tmp, "/tmp") (Name
%%                                   must equal Dir's basename-derived app
%%                                   name -- code_server.erl check_pars/2 --
%%                                   not the doc prose's looser-sounding
%%                                   description; tmp/"/tmp" matches and
%%                                   "tmp" is not currently on the path, so
%%                                   this also exercises the append-last
%%                                   fallback branch)
%%     replace_path_bad_directory -- code:replace_path(dir_xyz3,
%%                                   "/definitely/absent/dir_xyz3") (Name
%%                                   matches Dir's basename so check_pars/2
%%                                   passes; check_path/1 then fails because
%%                                   the directory does not exist)
%%     set_path_set            -- code:set_path(CurrentPath ++ ["/tmp"])
%%
%%   call_arg: the module atom name, or `-` when unused.
%%
%% OTP source: lib/kernel/src/code.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% A minimal module that can be loaded and immediately purged.
%% We load it once for `purge`, load a second copy for `soft_purge`.
eph_src(Name) ->
    "-module(" ++ atom_to_list(Name) ++ ").\n"
    "-export([noop/0]).\n"
    "noop() -> ok.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['code_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'code_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "code_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => code_oracle_peer}),
    %% Load two ephemeral modules: one for purge, one for soft_purge.
    %% oracle_lb is deliberately NOT pre-loaded here -- the
    %% `load_binary_loaded` scenario loads it via the RPC path so the
    %% captured reply is the real load_binary/3 wire shape.
    load_eph(Peer, oracle_eph),
    load_eph(Peer, oracle_eph2),
    true = peer:call(Peer, code, add_pathz, ["/tmp"]),
    Lines = read_lines(),
    lists:foreach(fun(Line) -> run_scenario(PeerNode, Line) end, Lines),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

load_eph(Peer, Name) ->
    {Mod, Bin} = compile_eph(Name),
    File = filename:join("/tmp", atom_to_list(Name) ++ ".beam"),
    ok = file:write_file(File, Bin),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, File, Bin]),
    ok.

compile_eph(Name) ->
    Src = eph_src(Name),
    {ok, Toks, _} = erl_scan:string(Src),
    Forms = split_dots(Toks, [], []),
    {ok, Mod, Bin} = compile:forms(Forms, [binary]),
    {Mod, Bin}.

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif, CallArg),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_bif(PeerNode, "all_loaded", _) ->
    rpc:call(PeerNode, code, all_loaded, []);
invoke_bif(PeerNode, "which_present", _) ->
    rpc:call(PeerNode, code, which, [kernel]);
invoke_bif(PeerNode, "which_absent", _) ->
    rpc:call(PeerNode, code, which, [oracle_absent_xyz]);
invoke_bif(PeerNode, "which_preloaded", _) ->
    rpc:call(PeerNode, code, which, [erlang]);
invoke_bif(PeerNode, "where_is_file_present", _) ->
    rpc:call(PeerNode, code, where_is_file, ["code.beam"]);
invoke_bif(PeerNode, "where_is_file_absent", _) ->
    rpc:call(PeerNode, code, where_is_file, ["oracle_absent_xyz.beam"]);
invoke_bif(PeerNode, "is_loaded_file", _) ->
    rpc:call(PeerNode, code, is_loaded, [kernel]);
invoke_bif(PeerNode, "is_loaded_preloaded", _) ->
    rpc:call(PeerNode, code, is_loaded, [erlang]);
invoke_bif(PeerNode, "is_loaded_absent", _) ->
    rpc:call(PeerNode, code, is_loaded, [oracle_absent_xyz]);
invoke_bif(PeerNode, "module_status_loaded", _) ->
    rpc:call(PeerNode, code, module_status, [kernel]);
invoke_bif(PeerNode, "module_status_not_loaded", _) ->
    rpc:call(PeerNode, code, module_status, [oracle_absent_xyz]);
invoke_bif(PeerNode, "get_path", _) ->
    rpc:call(PeerNode, code, get_path, []);
invoke_bif(PeerNode, "get_mode", _) ->
    rpc:call(PeerNode, code, get_mode, []);
invoke_bif(PeerNode, "get_object_code_present", _) ->
    rpc:call(PeerNode, code, get_object_code, [oracle_eph]);
invoke_bif(PeerNode, "get_object_code_absent", _) ->
    rpc:call(PeerNode, code, get_object_code, [oracle_absent_xyz]);
invoke_bif(PeerNode, "atomic_load_empty", _) ->
    rpc:call(PeerNode, code, atomic_load, [[]]);
invoke_bif(PeerNode, "atomic_load_nofile", _) ->
    rpc:call(PeerNode, code, atomic_load, [[oracle_absent_atomic]]);
invoke_bif(PeerNode, "get_doc_empty_sources", _) ->
    rpc:call(PeerNode, code, get_doc, [code, #{sources => []}]);
invoke_bif(PeerNode, "get_doc_absent", _) ->
    rpc:call(PeerNode, code, get_doc, [oracle_absent_xyz]);
invoke_bif(PeerNode, "modified_modules", _) ->
    rpc:call(PeerNode, code, modified_modules, []);
invoke_bif(PeerNode, "get_debug_info_none", _) ->
    rpc:call(PeerNode, code, get_debug_info, [code]);
invoke_bif(PeerNode, "module_md5", _) ->
    {_Mod, Bin} = compile_eph(oracle_md5),
    rpc:call(PeerNode, code, module_md5, [Bin]);
invoke_bif(PeerNode, "get_chunk_present", _) ->
    {_Mod, Bin} = compile_eph(oracle_chunk),
    rpc:call(PeerNode, code, get_chunk, [Bin, "AtU8"]);
invoke_bif(PeerNode, "get_chunk_absent", _) ->
    {_Mod, Bin} = compile_eph(oracle_chunk_absent),
    rpc:call(PeerNode, code, get_chunk, [Bin, "ZZZZ"]);
invoke_bif(PeerNode, "add_paths_default", _) ->
    rpc:call(PeerNode, code, add_paths,
             [["/definitely/absent/bulk_paths_default"]]);
invoke_bif(PeerNode, "add_paths_cache", _) ->
    rpc:call(PeerNode, code, add_paths,
             [["/definitely/absent/bulk_paths_cache"], cache]);
invoke_bif(PeerNode, "add_pathsa_default", _) ->
    rpc:call(PeerNode, code, add_pathsa,
             [["/definitely/absent/bulk_pathsa_default"]]);
invoke_bif(PeerNode, "add_pathsa_nocache", _) ->
    rpc:call(PeerNode, code, add_pathsa,
             [["/definitely/absent/bulk_pathsa_nocache"], nocache]);
invoke_bif(PeerNode, "add_pathsz_default", _) ->
    rpc:call(PeerNode, code, add_pathsz,
             [["/definitely/absent/bulk_pathsz_default"]]);
invoke_bif(PeerNode, "add_pathsz_cache", _) ->
    rpc:call(PeerNode, code, add_pathsz,
             [["/definitely/absent/bulk_pathsz_cache"], cache]);
invoke_bif(PeerNode, "del_paths_mixed", _) ->
    rpc:call(PeerNode, code, del_paths,
             [[oracle_absent_xyz, "/definitely/absent/bulk_del_paths"]]);
invoke_bif(PeerNode, "clear_cache", _) ->
    rpc:call(PeerNode, code, clear_cache, []);
invoke_bif(PeerNode, "purge_no_kill", _) ->
    %% oracle_eph was loaded once; no processes run it. purge returns false
    %% (no processes killed). The module has no old-code slot at this point
    %% so purge is a no-op that returns false.
    rpc:call(PeerNode, code, purge, [oracle_eph]);
invoke_bif(PeerNode, "soft_purge_purged", _) ->
    %% oracle_eph2 was loaded once; no processes run it. soft_purge returns
    %% true (purged, no blocking processes).
    rpc:call(PeerNode, code, soft_purge, [oracle_eph2]);
invoke_bif(PeerNode, "load_binary_loaded", _) ->
    %% Compile oracle_lb locally (the escript node has the compiler; the
    %% peer does not need it) and ship the binary over RPC, mirroring how a
    %% real erly-code-blocking caller would load a module from Rust.
    {Mod, Bin} = compile_eph(oracle_lb),
    rpc:call(PeerNode, code, load_binary, [Mod, "oracle_lb.beam", Bin]);
invoke_bif(PeerNode, "load_file_nofile", _) ->
    rpc:call(PeerNode, code, load_file, [oracle_absent_xyz]);
invoke_bif(PeerNode, "load_abs_nofile", _) ->
    rpc:call(PeerNode, code, load_abs, ["/definitely/absent/path_xyz"]);
invoke_bif(PeerNode, "ensure_loaded_already", _) ->
    rpc:call(PeerNode, code, ensure_loaded, [lists]);
invoke_bif(PeerNode, "ensure_loaded_nofile", _) ->
    rpc:call(PeerNode, code, ensure_loaded, [oracle_absent_xyz2]);
invoke_bif(PeerNode, "ensure_modules_loaded_ok", _) ->
    rpc:call(PeerNode, code, ensure_modules_loaded, [[lists, kernel]]);
invoke_bif(PeerNode, "delete_true", _) ->
    %% oracle_lb was just loaded by load_binary_loaded, above, with no old
    %% version -- delete/1 succeeds and returns true.
    rpc:call(PeerNode, code, delete, [oracle_lb]);
invoke_bif(PeerNode, "add_path_added", _) ->
    rpc:call(PeerNode, code, add_pathz, ["/tmp"]);
invoke_bif(PeerNode, "add_path_bad_directory", _) ->
    rpc:call(PeerNode, code, add_pathz, ["/definitely/absent/dir_xyz"]);
invoke_bif(PeerNode, "del_path_not_found", _) ->
    rpc:call(PeerNode, code, del_path, ["/definitely/absent/dir_xyz2"]);
invoke_bif(PeerNode, "del_path_deleted", _) ->
    %% Removes the "/tmp" entry added by add_path_added, above.
    rpc:call(PeerNode, code, del_path, ["/tmp"]);
invoke_bif(PeerNode, "replace_path_added", _) ->
    %% code_server.erl's check_pars/2 requires Name to equal the app name
    %% code_server:get_name/1 derives from Dir's basename ("tmp" for
    %% "/tmp"), regardless of whether Name is currently on the path -- NOT
    %% "any Name is accepted and the entry is appended if absent" as the
    %% doc prose alone might suggest. "tmp" was removed from the path by
    %% del_path_deleted, above, so this also exercises the append-last
    %% fallback clause (replace_path1/7's base case).
    rpc:call(PeerNode, code, replace_path, [tmp, "/tmp"]);
invoke_bif(PeerNode, "replace_path_bad_directory", _) ->
    %% dir_xyz3 matches get_name("/definitely/absent/dir_xyz3") = "dir_xyz3",
    %% so check_pars/2 passes and check_path/1 is reached; the directory
    %% does not exist so it returns {error, bad_directory}, not bad_name.
    rpc:call(PeerNode, code, replace_path,
              [dir_xyz3, "/definitely/absent/dir_xyz3"]);
invoke_bif(PeerNode, "set_path_set", _) ->
    CurrentPath = rpc:call(PeerNode, code, get_path, []),
    rpc:call(PeerNode, code, set_path, [CurrentPath ++ ["/tmp"]]).

%% -- Module compilation helpers --------------------------------------------

split_dots([], _Cur, Acc) ->
    [begin {ok, F} = erl_parse:parse_form(T), F end || T <- lists:reverse(Acc)];
split_dots([{dot, _} = D | R], Cur, Acc) ->
    split_dots(R, [], [lists:reverse([D | Cur]) | Acc]);
split_dots([T | R], Cur, Acc) ->
    split_dots(R, [T | Cur], Acc).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
