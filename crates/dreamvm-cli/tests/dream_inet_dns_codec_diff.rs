//! Byte-level differential for the DNS message codec (`inet_dns:encode/1` +
//! `inet_dns:decode/1`) and the `inet_res` resolver query path, DREAM vs OTP
//! 29.0.1.
//!
//! ## What this guards
//!
//! `inet_dns` and `inet_res` are pure-Erlang OTP modules: DREAM ships no native
//! intercept for them, it loads the real `.beam` bytecode and runs it on its own
//! interpreter. The DNS *wire codec* is therefore a byte-comparable, fully
//! deterministic surface -- no live nameserver needed:
//!
//! - **encode**: build a `#dns_rec{}` via the public `inet_dns:make_*` API,
//!   `encode/1` it, and hex the wire bytes. Covers the header flags, the
//!   QTYPE/QCLASS, DNS *name compression* (the pointer encoder), an A-record
//!   answer RDATA, and the EDNS0 OPT pseudo-record.
//! - **decode**: feed *canned* wire bytes (built from RFC layouts) to
//!   `decode/1` and render the parsed records via the accessor API. Covers every
//!   RR type DREAM's consumers see (a / aaaa / cname / mx / ns / soa / txt / srv
//!   / ptr / caa / naptr / ds / dnskey / rrsig / uri / loc), name-compression
//!   *pointer following* (incl. pointer-to-pointer and a self-referential loop),
//!   the EDNS0 OPT additional record (with options + ext_rcode/version), the
//!   mDNS unicast-response/cache-flush class bit (`decode/2` Mdns true/false),
//!   multi-string and empty TXT, and malformed inputs (truncated RDATA, bad
//!   pointer loop, empty buffer) which must produce the *same* `{error, _}` /
//!   raised `function_clause` as OTP.
//! - **round-trip**: decode then re-encode; the bytes must be stable.
//!
//! ## The bug this caught (traced this sweep)
//!
//! `inet_res:resolve/lookup` opens its query socket via `gen_udp:open(-1, ...)`
//! (`inet_res.erl:1147`). Port `-1` is OTP's internal sentinel for a bound port
//! with stronger source-port randomization; DREAM's `gen_udp:open` BIF rejected
//! it with `badarg`, so *every* `inet_res:resolve` / `lookup` crashed before
//! sending a single packet (`{caught, error, badarg}` from `udp_connect_fam/4`).
//! OTP returns `{error, econnrefused}` (resolve) / `[]` (lookup) against a dead
//! server. Fixed in `dreamvm-bif-inet` (`parse_bind_port`: `-1` -> ephemeral
//! bind). The `resolver_query_path_matches_otp` test guards the fix end-to-end:
//! a resolve/lookup against a closed localhost port, plus a *live* round-trip
//! against an in-process canned-answer UDP DNS server (exercising the full
//! resolve -> UDP send -> `inet_dns:decode` pipeline).
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed (CI without
//! `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The DNS codec probe: `inet_dns:encode/1` (hex bytes) and `decode/1` on a
/// battery of canned wire messages. Every printed `Label=...` line is byte- or
/// shape-exact and must match between DREAM and OTP.
const CODEC_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    enc("enc_query_a",
        inet_dns:make_msg(
          [{header, inet_dns:make_header(
                      [{id,16#1234},{qr,false},{opcode,query},{rd,true}])},
           {qdlist, [inet_dns:make_dns_query(
                       [{domain,"example.com"},{type,a},{class,in}])]}])),
    enc("enc_query_mx",
        inet_dns:make_msg(
          [{header, inet_dns:make_header([{id,16#abcd},{rd,true}])},
           {qdlist, [inet_dns:make_dns_query(
                       [{domain,"mail.example.com"},{type,mx},{class,in}])]}])),
    enc("enc_query_aaaa",
        inet_dns:make_msg(
          [{header, inet_dns:make_header([{id,1},{rd,true}])},
           {qdlist, [inet_dns:make_dns_query(
                       [{domain,"ipv6.example.com"},{type,aaaa},{class,in}])]}])),
    enc("enc_two_q_compress",
        inet_dns:make_msg(
          [{header, inet_dns:make_header([{id,2},{rd,true}])},
           {qdlist, [inet_dns:make_dns_query([{domain,"a.example.com"},{type,a},{class,in}]),
                     inet_dns:make_dns_query([{domain,"b.example.com"},{type,a},{class,in}])]}])),
    enc("enc_answer_a",
        inet_dns:make_msg(
          [{header, inet_dns:make_header([{id,3},{qr,true},{aa,true},{rd,true},{ra,true}])},
           {qdlist, [inet_dns:make_dns_query([{domain,"example.com"},{type,a},{class,in}])]},
           {anlist, [inet_dns:make_rr([{domain,"example.com"},{type,a},{class,in},
                                       {ttl,3600},{data,{93,184,216,34}}])]}])),
    enc("enc_edns_opt",
        inet_dns:make_msg(
          [{header, inet_dns:make_header([{id,4},{rd,true}])},
           {qdlist, [inet_dns:make_dns_query([{domain,"example.com"},{type,a},{class,in}])]},
           {arlist, [inet_dns:make_rr([{type,opt},{domain,"."},{udp_payload_size,4096},
                                       {ext_rcode,0},{version,0},{do,true},{data,[]}])]}])),

    dec("dec_query_a", q_a()),
    dec("dec_response_a", resp_a()),
    dec("dec_response_cname_a", resp_cname_a()),
    dec("dec_response_mx", resp_mx()),
    dec("dec_response_aaaa", resp_aaaa()),
    dec("dec_response_ns", resp_ns()),
    dec("dec_response_soa", resp_soa()),
    dec("dec_response_txt", resp_txt()),
    dec("dec_response_srv", resp_srv()),
    dec("dec_response_ptr", resp_ptr()),
    dec("dec_response_caa", resp_caa()),
    dec("dec_response_naptr", resp_naptr()),
    dec("dec_response_edns", resp_edns()),
    dec("dec_ptr_chain", ptr_chain()),
    dec("dec_ds_raw", ds_raw()),
    dec("dec_dnskey_raw", dnskey_raw()),
    dec("dec_rrsig_raw", rrsig_raw()),
    dec("dec_uri", uri_rec()),
    dec("dec_loc", loc_rec()),
    dec("dec_txt_multi", txt_multi()),
    dec("dec_txt_empty", txt_empty()),
    dec("dec_mdns_cacheflush", mdns_flush()),
    dec("dec_opt_with_rdata", opt_rdata()),
    dec("dec_opt_extrcode_ver", opt_extrcode()),
    dec("dec_truncated_rdata", truncated()),
    dec("dec_bad_ptr_loop", bad_ptr_loop()),
    dec("dec_empty", <<>>),
    dec("dec_header_only", <<1:16, 16#8180:16, 0:16,0:16,0:16,0:16>>),
    dec("dec_nxdomain_rcode", nxdomain()),
    dec2("dec2_mdns_false", mdns_flush(), false),
    dec2("dec2_mdns_true", mdns_flush(), true),
    roundtrip("rt_response_a", resp_a()),
    roundtrip("rt_response_mx", resp_mx()),
    halt(0).

enc(Label, Msg) ->
    R = try iolist_to_binary(inet_dns:encode(Msg)) catch C:E:_ -> {caught,C,E} end,
    case R of
        B when is_binary(B) -> io:format("~s=~s~n",[Label, hexstr(B)]);
        Other -> io:format("~s=~p~n",[Label, Other])
    end.
dec(Label, Bin) ->
    R = try inet_dns:decode(Bin) catch C:E:_ -> {caught,C,E} end,
    io:format("~s=~p~n",[Label, normalize(R)]).
dec2(Label, Bin, Mdns) ->
    R = try inet_dns:decode(Bin, Mdns) catch C:E:_ -> {caught,C,E} end,
    io:format("~s=~p~n",[Label, normalize(R)]).
roundtrip(Label, Bin) ->
    R = try {ok, Rec} = inet_dns:decode(Bin), iolist_to_binary(inet_dns:encode(Rec))
        catch C:E:_ -> {caught,C,E} end,
    case R of
        B when is_binary(B) -> io:format("~s=~s~n",[Label, hexstr(B)]);
        Other -> io:format("~s=~p~n",[Label, Other])
    end.

normalize({ok, Rec}) -> {ok, rec_to_pl(Rec)};
normalize(Other) -> Other.
rec_to_pl(Rec) ->
    H = inet_dns:msg(Rec, header),
    {dns_rec, {header, hd_to_pl(H)},
     {qdlist, [q_to_pl(Q) || Q <- inet_dns:msg(Rec, qdlist)]},
     {anlist, [rr_to_pl(R) || R <- inet_dns:msg(Rec, anlist)]},
     {nslist, [rr_to_pl(R) || R <- inet_dns:msg(Rec, nslist)]},
     {arlist, [rr_to_pl(R) || R <- inet_dns:msg(Rec, arlist)]}}.
hd_to_pl(H) ->
    [{id, inet_dns:header(H,id)},{qr, inet_dns:header(H,qr)},
     {opcode, inet_dns:header(H,opcode)},{aa, inet_dns:header(H,aa)},
     {tc, inet_dns:header(H,tc)},{rd, inet_dns:header(H,rd)},
     {ra, inet_dns:header(H,ra)},{rcode, inet_dns:header(H,rcode)}].
q_to_pl(Q) ->
    [{domain, inet_dns:dns_query(Q,domain)},{type, inet_dns:dns_query(Q,type)},
     {class, inet_dns:dns_query(Q,class)}].
rr_to_pl(RR) ->
    case inet_dns:rr(RR, type) of
        opt -> [{rr_type,opt},{type,opt},
                {udp_payload_size, inet_dns:rr(RR,udp_payload_size)},
                {ext_rcode, inet_dns:rr(RR,ext_rcode)},
                {version, inet_dns:rr(RR,version)},
                {do, inet_dns:rr(RR,do)},{data, inet_dns:rr(RR,data)}];
        T -> [{domain, inet_dns:rr(RR,domain)},{type,T},
              {class, inet_dns:rr(RR,class)},{ttl, inet_dns:rr(RR,ttl)},
              {data, inet_dns:rr(RR,data)}]
    end.
hexstr(B) -> [ hexd(X) || <<X>> <= B ].
hexd(X) -> io_lib:format("~2.16.0b",[X]).

hdr(Id,Flags,QD,AN,NS,AR) -> <<Id:16,Flags:16,QD:16,AN:16,NS:16,AR:16>>.
ex_com() -> <<7,"example",3,"com",0>>.

q_a() -> <<(hdr(16#1234,16#0100,1,0,0,0))/binary, (ex_com())/binary, 1:16, 1:16>>.
resp_a() ->
    Q = <<(ex_com())/binary, 1:16, 1:16>>,
    A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 93,184,216,34>>,
    <<(hdr(16#1234,16#8180,1,1,0,0))/binary, Q/binary, A/binary>>.
resp_cname_a() ->
    Q = <<3,"www",7,"example",3,"com",0, 1:16, 1:16>>,
    Cn = <<16#C00C:16, 5:16, 1:16, 300:32, 2:16, 16#C010:16>>,
    A  = <<16#C010:16, 1:16, 1:16, 3600:32, 4:16, 93,184,216,34>>,
    <<(hdr(1,16#8180,1,2,0,0))/binary, Q/binary, Cn/binary, A/binary>>.
resp_mx() ->
    Q = <<(ex_com())/binary, 15:16, 1:16>>,
    Rd = <<10:16, 4,"mail",16#C00C:16>>,
    Mx = <<16#C00C:16, 15:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(2,16#8180,1,1,0,0))/binary, Q/binary, Mx/binary>>.
resp_aaaa() ->
    Q = <<(ex_com())/binary, 28:16, 1:16>>,
    Addr = <<16#2606,16#2800,16#0220,16#0001,16#0248,16#1893,16#25c8,16#1946>>,
    Aaaa = <<16#C00C:16, 28:16, 1:16, 3600:32, 16:16, Addr/binary>>,
    <<(hdr(3,16#8180,1,1,0,0))/binary, Q/binary, Aaaa/binary>>.
resp_ns() ->
    Q = <<(ex_com())/binary, 2:16, 1:16>>,
    Rd = <<1,"a",3,"iana",3,"org",0>>,
    Ns = <<16#C00C:16, 2:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(4,16#8180,1,1,0,0))/binary, Q/binary, Ns/binary>>.
resp_soa() ->
    Q = <<(ex_com())/binary, 6:16, 1:16>>,
    Mname = <<3,"ns1",16#C00C:16>>,
    Rname = <<5,"admin",16#C00C:16>>,
    Rd = <<Mname/binary, Rname/binary, 2024010101:32, 7200:32, 3600:32, 1209600:32, 3600:32>>,
    Soa = <<16#C00C:16, 6:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(5,16#8180,1,1,0,0))/binary, Q/binary, Soa/binary>>.
resp_txt() ->
    Q = <<(ex_com())/binary, 16:16, 1:16>>,
    Rd = <<5,"hello",6,"world!">>,
    Txt = <<16#C00C:16, 16:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(6,16#8180,1,1,0,0))/binary, Q/binary, Txt/binary>>.
resp_srv() ->
    Q = <<4,"_sip",4,"_tcp",7,"example",3,"com",0, 33:16, 1:16>>,
    Rd = <<10:16, 60:16, 5060:16, 3,"sip",16#C011:16>>,
    Srv = <<16#C00C:16, 33:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(7,16#8180,1,1,0,0))/binary, Q/binary, Srv/binary>>.
resp_ptr() ->
    Name = <<1,"1",1,"0",1,"0",3,"127",7,"in-addr",4,"arpa",0>>,
    Q = <<Name/binary, 12:16, 1:16>>,
    Rd = <<9,"localhost",0>>,
    Ptr = <<16#C00C:16, 12:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(8,16#8180,1,1,0,0))/binary, Q/binary, Ptr/binary>>.
resp_caa() ->
    Q = <<(ex_com())/binary, 257:16, 1:16>>,
    Rd = <<0, 5,"issue", "letsencrypt.org">>,
    Caa = <<16#C00C:16, 257:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(9,16#8180,1,1,0,0))/binary, Q/binary, Caa/binary>>.
resp_naptr() ->
    Q = <<(ex_com())/binary, 35:16, 1:16>>,
    Repl = <<4,"_sip",4,"_udp",16#C00C:16>>,
    Rd = <<100:16, 10:16, 1,"S", 7,"SIP+D2U", 0, Repl/binary>>,
    Naptr = <<16#C00C:16, 35:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(10,16#8180,1,1,0,0))/binary, Q/binary, Naptr/binary>>.
resp_edns() ->
    Q = <<(ex_com())/binary, 1:16, 1:16>>,
    A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 1,2,3,4>>,
    Opt = <<0, 41:16, 4096:16, 0,0, 16#8000:16, 0:16>>,
    <<(hdr(11,16#8180,1,1,0,1))/binary, Q/binary, A/binary, Opt/binary>>.
ptr_chain() ->
    Q = <<3,"foo",7,"example",3,"com",0, 12:16, 1:16>>,
    Rd = <<3,"bar",16#C010:16>>,
    Ptr = <<16#C00C:16, 12:16, 1:16, 100:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(1,16#8180,1,1,0,0))/binary, Q/binary, Ptr/binary>>.
ds_raw() ->
    Q = <<(ex_com())/binary, 43:16, 1:16>>,
    Rd = <<12345:16, 8, 2, 16#0123456789abcdef:64>>,
    Ds = <<16#C00C:16, 43:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(3,16#8180,1,1,0,0))/binary, Q/binary, Ds/binary>>.
dnskey_raw() ->
    Q = <<(ex_com())/binary, 48:16, 1:16>>,
    Rd = <<256:16, 3, 8, 16#deadbeef:32>>,
    Dk = <<16#C00C:16, 48:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(4,16#8180,1,1,0,0))/binary, Q/binary, Dk/binary>>.
rrsig_raw() ->
    Q = <<(ex_com())/binary, 46:16, 1:16>>,
    Rd = <<1:16, 8, 2, 3600:32, 1700000000:32, 1690000000:32, 12345:16,
           (ex_com())/binary, 16#aabbccdd:32>>,
    Rs = <<16#C00C:16, 46:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(5,16#8180,1,1,0,0))/binary, Q/binary, Rs/binary>>.
uri_rec() ->
    Q = <<(ex_com())/binary, 256:16, 1:16>>,
    Rd = <<10:16, 1:16, "https://example.com/">>,
    U = <<16#C00C:16, 256:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(6,16#8180,1,1,0,0))/binary, Q/binary, U/binary>>.
loc_rec() ->
    Q = <<(ex_com())/binary, 29:16, 1:16>>,
    Rd = <<0, 16#12, 16#13, 16#13, 16#8b0d588c:32, 16#7f128a04:32, 16#00989680:32>>,
    L = <<16#C00C:16, 29:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(7,16#8180,1,1,0,0))/binary, Q/binary, L/binary>>.
txt_multi() ->
    Q = <<(ex_com())/binary, 16:16, 1:16>>,
    Rd = <<3,"abc", 0, 4,"defg">>,
    T = <<16#C00C:16, 16:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(8,16#8180,1,1,0,0))/binary, Q/binary, T/binary>>.
txt_empty() ->
    Q = <<(ex_com())/binary, 16:16, 1:16>>,
    Rd = <<0>>,
    T = <<16#C00C:16, 16:16, 1:16, 3600:32, (byte_size(Rd)):16, Rd/binary>>,
    <<(hdr(9,16#8180,1,1,0,0))/binary, Q/binary, T/binary>>.
mdns_flush() ->
    Q = <<(ex_com())/binary, 1:16, 16#8001:16>>,
    A = <<16#C00C:16, 1:16, 16#8001:16, 120:32, 4:16, 10,0,0,1>>,
    <<(hdr(0,16#8400,1,1,0,0))/binary, Q/binary, A/binary>>.
opt_rdata() ->
    Q = <<(ex_com())/binary, 1:16, 1:16>>,
    A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 1,2,3,4>>,
    OptRd = <<3:16, 4:16, "abcd">>,
    Opt = <<0, 41:16, 1232:16, 0,0, 0:16, (byte_size(OptRd)):16, OptRd/binary>>,
    <<(hdr(10,16#8180,1,1,0,1))/binary, Q/binary, A/binary, Opt/binary>>.
opt_extrcode() ->
    Q = <<(ex_com())/binary, 1:16, 1:16>>,
    A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 1,2,3,4>>,
    Opt = <<0, 41:16, 512:16, 1, 0, 0:16, 0:16>>,
    <<(hdr(11,16#8180,1,1,0,1))/binary, Q/binary, A/binary, Opt/binary>>.
truncated() ->
    Q = <<(ex_com())/binary, 1:16, 1:16>>,
    A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 1,2>>,
    <<(hdr(12,16#8180,1,1,0,0))/binary, Q/binary, A/binary>>.
bad_ptr_loop() ->
    <<(hdr(13,16#8180,1,0,0,0))/binary, 16#C00C:16, 1:16, 1:16>>.
nxdomain() ->
    Q = <<3,"nope",7,"example",3,"com",0, 1:16, 1:16>>,
    <<(hdr(14,16#8183,1,0,0,0))/binary, Q/binary>>.
"#;

/// The resolver query-path probe: `inet_res:resolve` / `lookup` against a dead
/// localhost port (`{error, econnrefused}` / `[]`) and a *live* round-trip
/// against an in-process canned-answer UDP DNS server. Guards the
/// `gen_udp:open(-1, _)` bind-sentinel fix end to end.
const RESOLVER_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("resolve_refused", fun() ->
        inet_res:resolve("example.com", in, a,
            [{nameservers,[{{127,0,0,1}, 65000}]},{timeout,200},{retry,1}], 300)
    end),
    p("lookup_refused", fun() ->
        inet_res:lookup("example.com", in, a,
            [{nameservers,[{{127,0,0,1}, 65000}]},{timeout,200},{retry,1}], 300)
    end),
    live(),
    halt(0).

p(Label, F) ->
    R = try F() catch C:E -> {caught,C,E} end,
    io:format("~s=~p~n",[Label, R]).

live() ->
    {ok, Srv} = gen_udp:open(0, [binary, {active,false}, {ip,{127,0,0,1}}]),
    {ok, Port} = inet:port(Srv),
    spawn(fun() -> server_loop(Srv) end),
    NS = [{{127,0,0,1}, Port}],
    R = try inet_res:resolve("example.com", in, a,
              [{nameservers,NS},{timeout,1000},{retry,1}], 2000)
        catch C:E -> {caught,C,E} end,
    io:format("live_resolve=~p~n",[normalize(R)]).

server_loop(Srv) ->
    case gen_udp:recv(Srv, 0, 3000) of
        {ok, {IP, P, ReqBin}} ->
            <<Id:16, _/binary>> = ReqBin,
            Q = <<7,"example",3,"com",0, 1:16, 1:16>>,
            A = <<16#C00C:16, 1:16, 1:16, 3600:32, 4:16, 93,184,216,34>>,
            Resp = <<Id:16, 16#8180:16, 1:16, 1:16, 0:16, 0:16, Q/binary, A/binary>>,
            gen_udp:send(Srv, IP, P, Resp);
        _ -> ok
    end.

normalize({ok, Rec}) ->
    {ok, {anlist, [ {inet_dns:rr(R,type), inet_dns:rr(R,data)}
                    || R <- inet_dns:msg(Rec, anlist) ]}};
normalize(Other) -> Other.
"#;

/// Materialize a probe escript to a unique temp path, mode 0755.
fn write_probe(tag: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-inet-dns-{tag}-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Keep only the `label=...` result lines, joining the continuation lines of a
/// pretty-printed multi-line term back onto their label so each record is one
/// comparable string. Lines that do not start a `label=` record are appended
/// (whitespace-collapsed) to the current record.
fn flat_records(stdout: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(stdout);
    let mut out: Vec<String> = Vec::new();
    let starts_record = |l: &str| {
        l.find('=')
            .map(|i| {
                !l[..i].is_empty()
                    && l[..i]
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            })
            .unwrap_or(false)
    };
    for line in text.lines() {
        if starts_record(line) {
            out.push(line.to_string());
        } else if let Some(last) = out.last_mut() {
            last.push(' ');
            last.push_str(line.trim());
        }
    }
    // Collapse runs of spaces so OTP's and DREAM's pretty-printer indentation
    // (which differs) does not register as a difference.
    out.into_iter()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn run_otp(otp_root: &Path, script: &Path) -> Vec<String> {
    let out = Command::new(otp_escript(otp_root))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    flat_records(&out.stdout)
}

fn run_dream(otp_root: &Path, script: &Path) -> Vec<String> {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    flat_records(&out.stdout)
}

/// The DNS message codec (`inet_dns:encode/1` + `decode/1`) must be byte- and
/// shape-identical on DREAM and OTP 29.0.1 across the full RR-type battery, name
/// compression (incl. pointer-to-pointer and a self-referential loop), the EDNS0
/// OPT pseudo-record, the mDNS class bit, and malformed inputs.
#[test]
fn dns_codec_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dns_codec_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("codec", CODEC_PROBE);
    let otp = run_otp(&otp_root, &script);
    let dream = run_dream(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    // Sanity: OTP actually produced every label (the codec ran, not an empty
    // skip). 6 encode + 31 decode + 2 round-trip records.
    assert_eq!(
        otp.len(),
        39,
        "sanity: OTP 29.0.1 DNS codec baseline label count changed:\n{otp:#?}"
    );
    // A couple of load-bearing exact values, so a wholesale rename of the probe
    // cannot silently weaken the test.
    assert!(
        otp.iter()
            .any(|l| l == "enc_query_a=123401000001000000000000076578616d706c6503636f6d0000010001"),
        "sanity: OTP encode of the example.com A query changed:\n{otp:#?}"
    );

    assert_eq!(
        dream, otp,
        "DREAM DNS codec diverged from OTP 29.0.1 (inet_dns:encode/1 + decode/1)"
    );
}

/// `inet_res:resolve` / `lookup` must reach the wire and behave like OTP: a dead
/// localhost port yields `{error, econnrefused}` / `[]`, and a live canned-answer
/// server yields the decoded A record. Before the `gen_udp:open(-1, _)` bind
/// sentinel was accepted, every resolver query crashed `{caught, error, badarg}`
/// in `udp_connect_fam/4` before sending a packet.
#[test]
fn resolver_query_path_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: resolver_query_path_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("resolver", RESOLVER_PROBE);
    let otp = run_otp(&otp_root, &script);
    let dream = run_dream(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        otp,
        vec![
            "resolve_refused={error,econnrefused}",
            "lookup_refused=[]",
            "live_resolve={ok,{anlist,[{a,{93,184,216,34}}]}}",
        ],
        "sanity: OTP 29.0.1 inet_res baseline changed:\n{otp:#?}"
    );

    assert_eq!(
        dream, otp,
        "DREAM inet_res resolver query path diverged from OTP 29.0.1 \
         (the gen_udp:open(-1, _) bind sentinel must open an ephemeral socket, \
         not raise badarg)"
    );
}
