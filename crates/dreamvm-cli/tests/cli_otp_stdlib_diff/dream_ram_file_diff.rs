//! Differential: the linked-in `ram_file_drv` driver, DREAM vs pinned OTP 29.
//!
//! `file:open(Data, [ram, ...])` and the `ram_file` module drive an in-memory
//! file through `erlang:open_port({spawn, "ram_file_drv"}, Opts)` and a binary
//! `port_command/2` protocol whose replies arrive as
//! `{Port, {data, [Code | Rest]}}`. One probe exercises, on both runtimes:
//! read, write, `pread`/`pwrite` (single and vector), `position` in every
//! `whence`, `truncate`, `get_size`, `get_file`, `sync`, `datasync`, `advise`,
//! `allocate`, binary and list modes, read-only and write-only permission
//! errors, iolist and invalid data, the `ram_file` API directly, a port whose
//! owner dies, and a 64 KiB file. The pinned driver has no compress,
//! uncompress, uuencode or uudecode commands (they are commented out in
//! `ram_file_drv.c`), and `ram_file:read_line/1` is undefined there too; the
//! probe records both as `undef` verdicts. A second probe sends raw commands
//! over `port_command/2` to ports opened by `{spawn, Name}` and
//! `{spawn_driver, Name}`.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_ram_probe).
-export([main/0, raw/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

%% Raw `port_command/2` traffic, including ports opened in list mode and by
%% driver name alone.
raw() ->
    P = erlang:open_port({spawn, "ram_file_drv"}, []),
    line("raw_name", erlang:port_info(P, name)),
    line("raw_open", cmd(P, <<1, 3:32, "abcdef">>)),
    line("raw_read", cmd(P, <<2, 4:32>>)),
    line("raw_read_rest", cmd(P, <<2, 100:32>>)),
    line("raw_read_eof", cmd(P, <<2, 1:32>>)),
    line("raw_lseek_set", cmd(P, <<3, 1:32, 0:32>>)),
    line("raw_lseek_end", cmd(P, <<3, -2:32/signed, 2:32>>)),
    line("raw_lseek_bad_whence", cmd(P, <<3, 0:32, 9:32>>)),
    line("raw_lseek_negative", cmd(P, <<3, -100:32/signed, 1:32>>)),
    line("raw_write", cmd(P, <<4, "XY">>)),
    line("raw_get", cmd(P, <<30>>)),
    line("raw_size", cmd(P, <<37>>)),
    line("raw_pread", cmd(P, <<17, 1:32, 3:32>>)),
    line("raw_pread_neg", cmd(P, <<17, -1:32/signed, 3:32>>)),
    line("raw_pwrite", cmd(P, <<18, 8:32, "Z">>)),
    line("raw_get_after_pwrite", cmd(P, <<30>>)),
    line("raw_truncate", cmd(P, <<14>>)),
    line("raw_fsync", cmd(P, <<9>>)),
    line("raw_fdatasync", cmd(P, <<19>>)),
    line("raw_advise", cmd(P, <<38, 0:64, 0:64, 0:32>>)),
    line("raw_allocate", cmd(P, <<39, 0:64, 10:64>>)),
    line("raw_control", guarded(fun() -> erlang:port_control(P, 1, <<>>) end)),
    line("raw_call", guarded(fun() -> erlang:port_call(P, 1, <<>>) end)),
    line("raw_command_not_iodata", guarded(fun() -> erlang:port_command(P, atom) end)),
    line("raw_close", erlang:port_close(P)),
    line("raw_command_closed", guarded(fun() -> erlang:port_command(P, <<30>>) end)),
    line("raw_info_closed", erlang:port_info(P)),
    Q = erlang:open_port({spawn_driver, "ram_file_drv"}, [binary]),
    line("driver_open", cmd(Q, <<1, 3:32, "xyz">>)),
    line("driver_get", cmd(Q, <<30>>)),
    line("driver_name", erlang:port_info(Q, name)),
    true = erlang:port_close(Q),
    R = erlang:open_port({spawn, "ram_file_drv with arguments"}, [binary]),
    line("spawn_with_args", cmd(R, <<1, 1:32, "q">>)),
    line("spawn_with_args_name", erlang:port_info(R, name)),
    true = erlang:port_close(R),
    line("no_such_driver", guarded(fun() -> erlang:open_port({spawn_driver, "no_such_drv"}, []) end)),
    line("both_flags", guarded(fun() ->
        S = erlang:open_port({spawn, "ram_file_drv"}, [binary, eof]),
        erlang:port_close(S), ok end)),
    halt(0).

cmd(Port, Data) ->
    try erlang:port_command(Port, Data) of
        true ->
            receive
                {Port, {data, Reply}} -> Reply
            after 1000 -> no_reply
            end
    catch
        C:E -> {C, E}
    end.

main() ->
    %% binary mode, read/write
    {ok, F} = file:open(<<"hello world">>, [ram, binary, read, write]),
    line("read5", file:read(F, 5)),
    line("pos_cur", file:position(F, cur)),
    line("read_rest", file:read(F, 100)),
    line("read_eof", file:read(F, 1)),
    line("pos_bof", file:position(F, bof)),
    line("write", file:write(F, <<"HELLO">>)),
    line("get_size", ram_file:get_size(F)),
    line("pread", file:pread(F, 6, 5)),
    line("pread_multi", file:pread(F, [{0, 3}, {6, 5}, {100, 1}])),
    line("pwrite", file:pwrite(F, 6, <<"WORLD">>)),
    line("pwrite_multi", file:pwrite(F, [{0, <<"J">>}, {11, <<"!!">>}])),
    line("get_file", ram_file:get_file(F)),
    line("pos_eof", file:position(F, eof)),
    line("pos_neg", file:position(F, {eof, -3})),
    line("pos_bad", file:position(F, {bof, -1})),
    line("truncate", file:truncate(F)),
    line("get_after_truncate", ram_file:get_file(F)),
    line("size_after_truncate", ram_file:get_size(F)),
    line("write_past_end", begin file:position(F, 20), file:write(F, <<"X">>) end),
    line("grown", ram_file:get_file(F)),
    line("sync", file:sync(F)),
    line("datasync", file:datasync(F)),
    line("advise", file:advise(F, 0, 0, normal)),
    line("allocate", file:allocate(F, 0, 100)),
    line("close", file:close(F)),
    line("close_again", guarded(fun() -> file:close(F) end)),
    line("read_closed", guarded(fun() -> file:read(F, 1) end)),
    %% list mode
    {ok, L} = file:open("list data", [ram, read, write]),
    line("list_read", file:read(L, 4)),
    line("list_read_line", guarded(fun() -> file:read_line(L) end)),
    line("list_write", file:write(L, "tail")),
    line("list_get", ram_file:get_file(L)),
    ok = file:close(L),
    %% read-only and write-only modes
    {ok, R} = file:open(<<"readonly">>, [ram, binary, read]),
    line("ro_write", file:write(R, <<"x">>)),
    line("ro_truncate", file:truncate(R)),
    line("ro_read", file:read(R, 4)),
    ok = file:close(R),
    {ok, W} = file:open(<<"writeonly">>, [ram, binary, write]),
    line("wo_read", file:read(W, 4)),
    line("wo_write", file:write(W, <<"abc">>)),
    line("wo_get", ram_file:get_file(W)),
    ok = file:close(W),
    %% read_line and raw lines
    {ok, T} = file:open(<<"line1\nline2\r\nline3">>, [ram, binary, read]),
    line("lines", guarded(fun() -> [file:read_line(T), file:read_line(T)] end)),
    ok = file:close(T),
    %% iolist and unicode data
    {ok, U} = file:open([<<"ab">>, "cd", [$e]], [ram, binary, read]),
    line("iolist", file:read(U, 10)),
    ok = file:close(U),
    %% invalid arguments
    line("bad_data", guarded(fun() -> file:open(atom, [ram, read]) end)),
    line("bad_data_int", guarded(fun() -> file:open(5, [ram, read]) end)),
    line("bad_read_size", guarded(fun() -> {ok, B} = file:open(<<"x">>, [ram, binary, read]), file:read(B, -1) end)),
    %% ram_file direct API
    {ok, D} = ram_file:open(<<"direct">>, [binary, read, write]),
    line("direct_read", ram_file:read(D, 3)),
    line("direct_position", ram_file:position(D, eof)),
    line("direct_pread", ram_file:pread(D, 0, 6)),
    line("direct_ipread", guarded(fun() -> ram_file:ipread_s32bu_p32bu(D, 0, 4) end)),
    line("direct_close", ram_file:close(D)),
    %% the owner dying closes the port
    Self = self(),
    Pid = spawn(fun() ->
        {ok, X} = file:open(<<"tmp">>, [ram, binary, read]),
        Self ! {port, element(3, X)},
        receive stop -> ok end
    end),
    Port = receive {port, P} -> P end,
    line("port_alive", erlang:port_info(Port, name)),
    exit(Pid, kill),
    timer:sleep(100),
    line("port_after_owner_exit", erlang:port_info(Port)),
    %% large file
    Big = binary:copy(<<"0123456789abcdef">>, 4096),
    {ok, G} = file:open(Big, [ram, binary, read, write]),
    line("big_size", ram_file:get_size(G)),
    line("big_read", byte_size(element(2, file:read(G, 100000)))),
    line("big_pread_end", file:pread(G, byte_size(Big) - 4, 8)),
    ok = file:close(G),
    halt(0).
"#;

fn compare(label: &str, entry: &str, min_lines: usize) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("ram-file-drv");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_ram_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        &[],
        &format!("dream_ram_probe:{entry}()."),
        &[],
        min_lines,
    );
}

#[test]
fn ram_file_module_api_matches_pinned_otp() {
    compare("ram_file API", "main", 50);
}

#[test]
fn raw_driver_command_protocol_matches_pinned_otp() {
    compare("ram_file_drv raw protocol", "raw", 30);
}
