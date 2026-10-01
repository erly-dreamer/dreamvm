//! Differential coverage for `sockaddr()` validation and `socket:info/1`'s
//! `ctype`.
//!
//! ## Address validation
//!
//! `prim_socket.erl` encodes an address in Erlang before the NIF sees it, and
//! rejects it in two distinct places that report differently:
//!
//! * `enc_sockaddr/1` **throws** for a map with no `family` key, and
//!   `merge_sockaddr/2` throws for a map carrying a key the family's defaults
//!   (`?ESOCK_SOCKADDR_*_DEFAULTS`) do not define. Each `prim_socket` entry
//!   point catches that throw and answers with the reason unchanged, so
//!   `bind`, `connect`, `sendto`, and `sendmsg` all report the same term.
//!   `sendmmsg/4` is the exception: its `catch` guards only the flag encoding
//!   in its `try` expression, not the `of` body that encodes the messages, so
//!   the throw reaches the caller. A *non-map* address is `erlang:error`, not
//!   a throw, so it propagates everywhere.
//! * The NIF's own `{invalid, sockaddr}`, for an address that encoded but the
//!   host cannot use, is rendered by each entry point in its own shape:
//!   `{sockaddr, Map}` for `bind` and `sendto`, `{msg, addr, #{addr => Map}}`
//!   for `sendmsg`.
//!
//! DREAM intercepts the public entry points ahead of `enc_sockaddr`, so it
//! reproduces both halves and the split between them. It had neither: a map
//! with no `family` was read as IPv4, and IPv4 and IPv6 took any key at all,
//! so `socket:bind(S, {1,2,3})` returned `ok` after binding `0.0.0.0:0`.
//!
//! Two rows are deliberately absent from the oracle. A well-formed *native*
//! (`#{family => 2, ...}`) or `unspec` address reaches the host as a raw
//! `struct sockaddr` on OTP and this host models neither, so it stays a
//! structured `invalid` where OTP reports the host's `einval`; and
//! `connect`'s malformed-*address* row is an upstream defect (`nif_connect`
//! connects with the address a failed decode left behind), recorded in the
//! upstream registers rather than matched. Their key-validation rows *are*
//! here, because those fail before either difference is reached.
//!
//! ## `ctype`
//!
//! `esock_socket_info_ctype` reads `descP->origFD` and `descP->closeOnClose`:
//! `normal` for a socket the emulator created, `{fromfd, OrigFD}` for an
//! adoption that duplicated the caller's descriptor (`socket:open/1,2`
//! duplicates unless told otherwise), and a bare `fromfd` for one that did
//! not. DREAM answered `normal` for all three. `close` clears neither field,
//! so a closed adopted socket still reports its origin.
//! Nodup also preserves descriptor lifetime: closing the adopted handle leaves
//! the original usable, while closing the original makes endpoint and receive
//! syscalls on the adopted handle report `ebadf`.
//!
//! Maps are canonicalised before printing: DREAM orders map keys by term and
//! OTP by atom-table index, which is an ordering difference in the *printer*,
//! not in the values under test.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    p("ctype_normal", fun ctype_normal/0),
    p("ctype_accepted", fun ctype_accepted/0),
    p("ctype_fromfd_dup", fun ctype_fromfd_dup/0),
    p("ctype_fromfd_nodup", fun ctype_fromfd_nodup/0),
    p("ctype_after_close", fun ctype_after_close/0),
    p("bind_no_family", fun bind_no_family/0),
    p("bind_family_only", fun bind_family_only/0),
    p("bind_no_addr", fun bind_no_addr/0),
    p("bind_inet_extra_key", fun bind_inet_extra_key/0),
    p("bind_inet_two_extra_keys", fun bind_inet_two_extra_keys/0),
    p("bind_inet_flowinfo", fun bind_inet_flowinfo/0),
    p("bind_inet6_legal_keys", fun bind_inet6_legal_keys/0),
    p("bind_inet6_extra_key", fun bind_inet6_extra_key/0),
    p("bind_local_extra_key", fun bind_local_extra_key/0),
    p("bind_native_extra_key", fun bind_native_extra_key/0),
    p("bind_unspec_extra_key", fun bind_unspec_extra_key/0),
    p("bind_unknown_family", fun bind_unknown_family/0),
    p("bind_keys_beat_bad_addr", fun bind_keys_beat_bad_addr/0),
    p("bind_tuple", fun bind_tuple/0),
    p("bind_binary", fun bind_binary/0),
    p("connect_not_a_map", fun connect_not_a_map/0),
    p("connect_atom", fun connect_atom/0),
    p("connect_no_family", fun connect_no_family/0),
    p("connect_extra_key", fun connect_extra_key/0),
    p("sendto_not_a_map", fun sendto_not_a_map/0),
    p("sendto_no_family", fun sendto_no_family/0),
    p("sendto_extra_key", fun sendto_extra_key/0),
    p("sendto_unknown_family", fun sendto_unknown_family/0),
    p("sendto_bad_addr", fun sendto_bad_addr/0),
    p("sendmsg_no_family", fun sendmsg_no_family/0),
    p("sendmsg_extra_key", fun sendmsg_extra_key/0),
    p("sendmsg_local_extra_key", fun sendmsg_local_extra_key/0),
    p("sendmsg_unknown_family", fun sendmsg_unknown_family/0),
    p("sendmsg_bad_addr", fun sendmsg_bad_addr/0),
    p("sendmsg_not_a_map", fun sendmsg_not_a_map/0),
    p("sendmmsg_no_family", fun sendmmsg_no_family/0),
    p("sendmmsg_extra_key", fun sendmmsg_extra_key/0),
    halt(0).

%% DREAM orders map keys by term and OTP by atom-table index, so a printed map
%% is not a stable oracle. Rewrite every map as a sorted key/value list, which
%% keeps every value and every key while dropping only the order.
canon(M) when is_map(M) ->
    {'#map', [{K, canon(V)} || {K, V} <- lists:sort(maps:to_list(M))]};
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(T) when is_tuple(T) -> list_to_tuple([canon(E) || E <- tuple_to_list(T)]);
canon(X) -> X.

udp() -> {ok, S} = socket:open(inet, dgram, udp), S.

bind(Addr) ->
    S = udp(),
    R = socket:bind(S, Addr),
    socket:close(S),
    canon(R).

bind6(Addr) ->
    {ok, S} = socket:open(inet6, dgram, udp),
    R = socket:bind(S, Addr),
    socket:close(S),
    canon(R).

connect(Addr) ->
    {ok, S} = socket:open(inet, stream, tcp),
    R = socket:connect(S, Addr, 500),
    socket:close(S),
    canon(R).

sendto(Addr) ->
    S = udp(),
    R = socket:sendto(S, <<"x">>, Addr),
    socket:close(S),
    canon(R).

sendmsg(Addr) ->
    S = udp(),
    R = socket:sendmsg(S, #{addr => Addr, iov => [<<"x">>]}, 1000),
    socket:close(S),
    canon(R).

sendmmsg(Addr) ->
    S = udp(),
    R = socket:sendmmsg(S, [#{addr => Addr, iov => [<<"x">>]}], [], 1000),
    socket:close(S),
    canon(R).

%% --- ctype -----------------------------------------------------------------

ctype_normal() ->
    S = udp(),
    #{ctype := C} = socket:info(S),
    socket:close(S),
    C.

ctype_accepted() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    #{ctype := Ctype} = socket:info(A),
    socket:close(A), socket:close(C), socket:close(L),
    Ctype.

%% The descriptor number differs between engines, so report whether `ctype`
%% names the *original* descriptor rather than the number itself.
ctype_fromfd_dup() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{}),
    #{ctype := C} = socket:info(S2),
    socket:close(S2), socket:close(S),
    case C of
        {fromfd, FD} -> {fromfd, original_descriptor};
        Other -> Other
    end.

ctype_fromfd_nodup() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{dup => false}),
    #{ctype := C} = socket:info(S2),
    {ok, FD} = socket:getopt(S2, {otp, fd}),
    {ok, S3} = socket:open(FD, #{dup => false}),
    ok = socket:close(S3),
    {ok, _} = socket:sockname(S),
    ok = socket:close(S),
    Endpoint = socket:sockname(S2),
    Receive = socket:recv(S2, 1, 0),
    ok = socket:close(S2),
    {C, original_survives_close, Endpoint, Receive}.

ctype_after_close() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{}),
    ok = socket:close(S2),
    #{ctype := C} = socket:info(S2),
    socket:close(S),
    case C of
        {fromfd, FD} -> {fromfd, original_descriptor};
        Other -> Other
    end.

%% --- address validation ----------------------------------------------------

bind_no_family() -> bind(#{addr => loopback, port => 0}).
bind_family_only() -> bind(#{family => inet}).

bind_no_addr() ->
    S = udp(),
    R = socket:bind(S, #{family => inet, port => 0}),
    N = case socket:sockname(S) of
            {ok, #{addr := A}} -> A;
            Other -> canon(Other)
        end,
    socket:close(S),
    {canon(R), N}.

bind_inet_extra_key() ->
    bind(#{family => inet, addr => loopback, port => 0, bogus => 1}).
bind_inet_two_extra_keys() ->
    bind(#{family => inet, addr => loopback, aaa => 1, zzz => 2}).
bind_inet_flowinfo() ->
    bind(#{family => inet, addr => loopback, port => 0, flowinfo => 0}).
bind_inet6_legal_keys() ->
    bind6(#{family => inet6, addr => loopback, port => 0, flowinfo => 0, scope_id => 0}).
bind_inet6_extra_key() ->
    bind6(#{family => inet6, addr => loopback, port => 0, path => <<"x">>}).

bind_local_extra_key() ->
    {ok, S} = socket:open(local, dgram, default),
    R = socket:bind(S, #{family => local, path => <<"/tmp/dream-sockaddr-probe">>, port => 1}),
    socket:close(S),
    canon(R).

bind_native_extra_key() -> bind(#{family => 2, addr => <<>>, port => 1}).
bind_unspec_extra_key() -> bind(#{family => unspec, addr => <<>>, port => 1}).
bind_unknown_family() -> bind(#{family => wibble, addr => loopback}).
bind_keys_beat_bad_addr() -> bind(#{family => inet, addr => not_an_addr, bogus => 1}).
bind_tuple() -> bind({1, 2, 3}).
bind_binary() -> bind(<<"x">>).

connect_not_a_map() -> connect({1, 2, 3}).
connect_atom() -> connect(notamap).
connect_no_family() -> connect(#{addr => loopback, port => 9}).
connect_extra_key() -> connect(#{family => inet, addr => loopback, port => 1, bogus => 1}).

sendto_not_a_map() -> sendto({1, 2, 3}).
sendto_no_family() -> sendto(#{addr => loopback, port => 9}).
sendto_extra_key() -> sendto(#{family => inet, addr => loopback, port => 9, bogus => 1}).
sendto_unknown_family() -> sendto(#{family => wibble, addr => loopback}).
sendto_bad_addr() -> sendto(#{family => inet, addr => not_an_addr, port => 9}).

sendmsg_no_family() -> sendmsg(#{addr => loopback, port => 9}).
sendmsg_extra_key() -> sendmsg(#{family => inet, addr => loopback, port => 9, bogus => 1}).
sendmsg_local_extra_key() -> sendmsg(#{family => local, path => <<"/tmp/nope">>, port => 1}).
sendmsg_unknown_family() -> sendmsg(#{family => wibble, addr => loopback}).
sendmsg_bad_addr() -> sendmsg(#{family => inet, addr => not_an_addr, port => 9}).
sendmsg_not_a_map() -> sendmsg({1, 2, 3}).

sendmmsg_no_family() -> sendmmsg(#{addr => loopback, port => 9}).
sendmmsg_extra_key() -> sendmmsg(#{family => inet, addr => loopback, port => 9, bogus => 1}).

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, canon(Reason)} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

#[test]
fn dream_socket_sockaddr_validation_and_ctype_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-sockaddr-ctype");
    let script = dir.join("driver.escript");
    std::fs::write(&script, DRIVER).expect("write sockaddr and ctype driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 37, "OTP probe did not complete:\n{otp}");
    assert!(
        otp_lines.iter().any(|line| line ==
            "ctype_fromfd_nodup|{fromfd,original_survives_close,{error,ebadf},{error,ebadf}}"),
        "OTP nodup descriptor lifetime probe changed:\n{otp}"
    );
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket sockaddr validation and info/1 ctype",
    );
}
