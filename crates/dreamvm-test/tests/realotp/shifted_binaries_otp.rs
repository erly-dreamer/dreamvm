//! Bytecode compiled by the pinned OTP gives the same results on DREAM and on C BEAM when it
//! passes whole-byte binaries matched out at a bit offset to library functions, and for the
//! string and option arguments of the functions that read such binaries.

use dreamvm_test::{OtpOracle, OwnedTerm, Vm};

const SOURCE: &str = r#"
-module(shifted_binaries).
-export([json/1, decode_packet/1, file/2, socket/1, string_options/1,
         interface_names/0, search_options/0]).

%% `B` as a window `N` bits into a parent binary.
shift(B, N) ->
    S = byte_size(B),
    P = 8 - N,
    <<_:N, W:S/binary, _/bits>> = <<0:N, B/binary, 0:P>>,
    W.

long() -> binary:copy(<<"0123456789">>, 20).

try_call(F) ->
    try F() catch C:R -> {C, R} end.

json(N) ->
    Long = long(),
    true = binary:referenced_byte_size(shift(Long, N)) > byte_size(Long),
    [begin
         Doc = iolist_to_binary(json:encode(#{shift(S, N) => [shift(S, N), 1]})),
         {Doc, json:decode(shift(Doc, N))}
     end || S <- [<<"k">>, <<"\"", 16#20ac/utf8, "\n">>, Long]]
        ++ [try_call(fun() -> json:decode(shift(<<"[1,", 255>>, N)) end)].

decode_packet(N) ->
    Long = long(),
    Http = <<"GET /", Long/binary, " HTTP/1.1\r\nHost: a\r\n\r\n">>,
    [try_call(fun() -> erlang:decode_packet(Type, Bin, []) end)
     || {Type, Bin} <- [{2, shift(<<200:16, Long/binary, "rest">>, N)},
                        {1, shift(<<3, "abcd">>, N)},
                        {4, shift(<<9:32, 1>>, N)},
                        {raw, shift(Long, N)},
                        {line, shift(<<"one\ntwo\n">>, N)},
                        {http_bin, shift(Http, N)},
                        {raw, <<1:N>>}]].

file(Dir, N) ->
    Name = shift(<<Dir/binary, "/shifted">>, N),
    Long = long(),
    ok = file:write_file(Name, shift(Long, N)),
    {ok, Fd} = file:open(Name, [read, write, raw, binary]),
    Results = [file:pwrite(Fd, 3, shift(<<"abc">>, N)),
               file:pwrite(Fd, 100, [shift(Long, N), $! | shift(<<"tail">>, N)]),
               file:write(Fd, <<1:N>>),
               file:close(Fd),
               file:read_file(Name),
               file:delete(Name),
               file:read_file(Name)],
    Wide = binary:copy(<<16#20ac/utf8>>, 5000),
    Results ++ [prim_file:is_translatable(shift(B, N))
                || B <- [<<>>, Long, Wide, binary:part(Wide, 0, 14999), <<Wide/binary, 255>>]]
        ++ [try_call(fun() -> prim_file:is_translatable(<<1:N>>) end)].

socket(N) ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, Addr} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, Addr, 5000),
    {ok, A} = socket:accept(L, 5000),
    Small = shift(<<"small">>, N),
    Long = shift(long(), N),
    Sent = [socket:send(C, Small, 5000),
            socket:send(C, Long, 5000),
            socket:send(C, [Small, $- | Long], 5000),
            socket:sendv(C, [Small, <<"-">>, Long], 5000)],
    Received = socket:recv(A, 5 + 200 + 206 + 206, 5000),
    [socket:close(S) || S <- [A, C, L]],
    {Sent, Received}.

%% OTP reads past the end of a binary that is shorter than the option's buffer and has no NUL,
%% so every binary here has one or fills the buffer.
string_options(N) ->
    Full = binary:copy(<<"x">>, 300),
    Values = ["reno", "cubic", "lo", "", ["re", "no"], [$r, $e, $n, $o, 0, $x], [$l, $o, 0, $x],
              lists:duplicate(15, $x), lists:duplicate(16, $x),
              lists:duplicate(256, $x), lists:duplicate(257, $x),
              [$r | bad], [$r | <<"eno", 0>>], [256], [-1], reno, 5, <<1:3>>,
              <<0>>, <<"reno", 0>>, <<"cubic", 0, "junk">>, <<"lo", 0>>,
              Full, <<"reno", 0, 0:8000>>,
              shift(<<"cubic", 0>>, N), shift(<<"reno", 0, 0:8000>>, N), shift(Full, N)],
    [begin
         {ok, S} = socket:open(inet, stream, tcp),
         Result = {Value, try_call(fun() -> socket:setopt(S, Option, Value) end),
                   socket:getopt(S, Option)},
         ok = socket:close(S),
         Result
     end || Option <- [{tcp, congestion}, {socket, bindtodevice}], Value <- Values].

interface_names() ->
    [{Name, try_call(fun() -> net:if_name2index(Name) end)}
     || Name <- ["lo", ["l", "o"], [$l, $o, 0, $x], [0], "", [$l, $o | bad], [256], <<"lo">>,
                 lists:duplicate(15, $x), lists:duplicate(16, $x), lists:duplicate(17, $x)]]
        ++ [try_call(fun() -> prim_net:if_name2index(<<"lo">>) end)].

%% The option parsers ignore an improper tail after at least one option.
search_options() ->
    Scope = {scope, {0, 1}},
    [{F, Opts, try_call(fun() -> binary:F(<<"aba">>, <<"a">>, Opts) end)}
     || F <- [match, matches, split],
        Opts <- [[], [Scope], [Scope | bad], [Scope, {scope, {1, 2}} | <<>>], [Scope, bad | bad],
                 [{scope, {3, -1}} | bad], [{scope, {0, 4}} | bad], [bad | bad], bad, <<>>,
                 [global | bad], [global, trim_all, Scope | bad]]].
"#;

fn vm() -> Vm {
    let fixture = OtpOracle::compile_erl_fixture(SOURCE).expect("compile with the pinned OTP");
    // Booting `kernel` initializes `socket`.
    let mut vm = Vm::with_otp()
        .expect("pinned OTP")
        .start_application("kernel");
    vm.load_beam(&fixture.bytes).expect("load fixture");
    vm
}

fn assert_parity(vm: &Vm, function: &str, args: &[OwnedTerm]) {
    vm.assert_matches_otp("shifted_binaries", function, args)
        .unwrap_or_else(|err| panic!("{function} failed on both runtimes: {err}"));
}

#[test]
fn library_functions_read_shifted_binaries_like_otp() {
    let vm = vm();
    let dir = tempfile::tempdir().expect("tempdir");
    for shift in [1, 3, 7] {
        let shift = OwnedTerm::from_i64(shift);
        for function in ["json", "decode_packet", "socket"] {
            assert_parity(&vm, function, std::slice::from_ref(&shift));
        }
        let dir = dir.path().to_str().expect("UTF-8 temp path");
        let dir = OwnedTerm::encode(&dir).expect("encode path");
        assert_parity(&vm, "file", &[dir, shift]);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn socket_strings_and_interface_names_decode_like_otp() {
    let vm = vm();
    for shift in [1, 3, 7] {
        assert_parity(&vm, "string_options", &[OwnedTerm::from_i64(shift)]);
    }
    assert_parity(&vm, "interface_names", &[]);
}

#[test]
fn binary_search_options_ignore_an_improper_tail_like_otp() {
    assert_parity(&vm(), "search_options", &[]);
}
