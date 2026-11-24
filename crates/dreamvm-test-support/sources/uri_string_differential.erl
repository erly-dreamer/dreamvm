%% OTP `uri_string` (RFC 3986) differential fixture.
%%
%% Drives uri_string parse/recompose/normalize/percent_decode/quote/unquote/
%% compose_query/dissect_query/transcode on DREAM through the committed
%% otp/uri_string.beam (+ its pure-Erlang deps string/unicode/binary/proplists),
%% then asserts byte/structural equality with the OTP 29.0.1 oracle.
%%
%% uri_string returns ERROR VALUES (tuples), not exceptions -- the fixture
%% returns them directly so the oracle pins the exact tuple shape.
%%
%% parse/1 returns a map; the oracle's term-notation parser has no map literal,
%% so map results are reduced to a sorted {Key, Value} list via a stable helper
%% (kv/1) that flattens the component map into an oracle-comparable proplist.
%%
%% All expected values verified against OTP 29.0.1 (mise exec -- escript);
%% recorded as `%% OTP 29.0.1:` comments below.
%%
%% OTP source: lib/stdlib/src/uri_string.erl
%%   parse/1, recompose/1, normalize/1,2, percent_decode/1, quote/1, unquote/1,
%%   compose_query/1, dissect_query/1, transcode/2 (RFC 3986 + WHATWG forms).

-module(uri_string_differential).

-export([
    parse_full/0,
    parse_rel/0,
    parse_noscheme/0,
    parse_ipv6/0,
    parse_empty/0,
    parse_mailto/0,
    parse_bad_port/0,
    parse_bin/0,
    recompose_full/0,
    recompose_partial/0,
    recompose_ipv6/0,
    normalize_dotseg/0,
    normalize_pct/0,
    percent_decode_abc/0,
    percent_decode_bad/0,
    quote_spaces/0,
    unquote_pct/0,
    compose_query_basic/0,
    dissect_query_plus/0,
    transcode_pct/0,
    percent_decode_invalid_utf8/0,
    percent_decode_euro/0,
    compose_query_latin1_byte/0,
    dissect_query_flag/0,
    normalize_host_case_bin/0
]).

%% Flatten a uri_string component map into a sorted {atom, Value} proplist so
%% the oracle (no map literal) can compare it.  Keys present only -- uri_string
%% OMITS absent components, so the key SET is itself part of the contract.
kv(M) when is_map(M) ->
    lists:sort(maps:to_list(M)).

%% ---- parse/1 ------------------------------------------------------------

%% Full URI -> all seven components present.
%% OTP 29.0.1: [{fragment,"nose"},{host,"host"},{path,"/over/there"},
%%              {port,8042},{query,"name=ferret"},{scheme,"foo"},{userinfo,"user"}]
parse_full() ->
    kv(uri_string:parse("foo://user@host:8042/over/there?name=ferret#nose")).

%% Relative ref -> only path/query/fragment present (NO scheme/host/port).
%% OTP 29.0.1: [{fragment,"f"},{path,"/path"},{query,"q"}]
parse_rel() ->
    kv(uri_string:parse("/path?q#f")).

%% Authority-only (no scheme) -> host + path present, scheme absent.
%% OTP 29.0.1: [{host,"host"},{path,"/path"}]
parse_noscheme() ->
    kv(uri_string:parse("//host/path")).

%% IPv6 literal: the brackets are STRIPPED from the host component.
%% OTP 29.0.1: [{host,"::1"},{path,"/x"},{port,80},{scheme,"http"}]
parse_ipv6() ->
    kv(uri_string:parse("http://[::1]:80/x")).

%% Empty input -> just an empty path.
%% OTP 29.0.1: [{path,[]}]
parse_empty() ->
    kv(uri_string:parse("")).

%% mailto: -> scheme + path (opaque), no authority.
%% OTP 29.0.1: [{path,"a@b.com"},{scheme,"mailto"}]
parse_mailto() ->
    kv(uri_string:parse("mailto:a@b.com")).

%% Invalid port -> ERROR VALUE tuple, not an exception.
%% OTP 29.0.1: {error,invalid_uri,":"}
parse_bad_port() ->
    uri_string:parse("http://host:notaport/").

%% Binary input -> binary component values (NOT lists).
%% OTP 29.0.1: [{host,<<"h">>},{path,<<"/p">>},{scheme,<<"http">>}]
parse_bin() ->
    kv(uri_string:parse(<<"http://h/p">>)).

%% ---- recompose/1 (map -> URI string) ------------------------------------

%% OTP 29.0.1: "http://h/p?a=b"
recompose_full() ->
    uri_string:recompose(#{scheme => "http", host => "h", path => "/p", query => "a=b"}).

%% Partial map -> path + fragment.  OTP 29.0.1: "/p#f"
recompose_partial() ->
    uri_string:recompose(#{path => "/p", fragment => "f"}).

%% A host that ALREADY contains brackets is treated as a literal reg-name and
%% percent-encoded -- NOT re-bracketed.  OTP 29.0.1: "http://%5B%3A%3A1%5D:80"
recompose_ipv6() ->
    uri_string:recompose(#{scheme => "http", host => "[::1]", port => 80, path => ""}).

%% ---- normalize/1 --------------------------------------------------------

%% Dot-segment removal + scheme/host lowercasing + default-port drop (RFC 3986
%% 6.2.2).  OTP 29.0.1: "http://example.com/a/c"
normalize_dotseg() ->
    uri_string:normalize("http://EXAMPLE.com:80/a/./b/../c").

%% Percent-decode of an unreserved char (~ = %7E).
%% OTP 29.0.1: "http://h/~user"
normalize_pct() ->
    uri_string:normalize("http://h/%7Euser").

%% ---- percent_decode/1 (OTP 23+) -----------------------------------------

%% OTP 29.0.1: "ABC"
percent_decode_abc() ->
    uri_string:percent_decode("%41%42%43").

%% Malformed percent-encoding -> ERROR VALUE tuple.
%% OTP 29.0.1: {error,invalid_percent_encoding,<<"%zz">>}
percent_decode_bad() ->
    uri_string:percent_decode("%zz").

%% ---- quote / unquote (OTP 25+) ------------------------------------------

%% OTP 29.0.1: "a%20b%2Fc"
quote_spaces() ->
    uri_string:quote("a b/c").

%% OTP 29.0.1: "a b"
unquote_pct() ->
    uri_string:unquote("a%20b").

%% ---- compose_query / dissect_query (form-urlencoded) --------------------

%% Space -> '+' in form-urlencoded.  OTP 29.0.1: "a=b+c&x=1"
compose_query_basic() ->
    uri_string:compose_query([{"a", "b c"}, {"x", "1"}]).

%% '+' decodes back to space.  OTP 29.0.1: [{"q","a b"}]
dissect_query_plus() ->
    uri_string:dissect_query("q=a+b").

%% ---- transcode/2 --------------------------------------------------------

%% OTP 29.0.1: "%C3%A9"
transcode_pct() ->
    uri_string:transcode("%C3%A9", [{in_encoding, utf8}, {out_encoding, utf8}]).

%% ---- additional percent_decode / compose_query / dissect_query / normalize ----

%% Invalid UTF-8 sequence after percent-decoding.
%% OTP 29.0.1: {error,invalid_utf8,<<233>>}
percent_decode_invalid_utf8() ->
    uri_string:percent_decode("%E9").

%% Euro sign as percent-encoded UTF-8 bytes (U+20AC = 0xE2 0x82 0xAC).
%% OTP 29.0.1: [8364]
percent_decode_euro() ->
    uri_string:percent_decode("%e2%82%ac").

%% compose_query with a value containing two latin-1 bytes (0xC3, 0xA9).
%% OTP treats the input as a codepoint list: 0xC3=195, 0xA9=169.  Each is
%% > 127, so compose_query percent-encodes them as UTF-8 -- the double-encode
%% you see below is correct OTP 29 behaviour.
%% OTP 29.0.1: [107,61,118,97,108,37,67,51,37,56,51,37,67,50,37,65,57]
%%             i.e. "k=val%C3%83%C2%A9"
compose_query_latin1_byte() ->
    uri_string:compose_query([{"k", "val\xc3\xa9"}]).

%% dissect_query on a bare flag (no '=' sign).
%% OTP 29.0.1: [{"flag",true}]
dissect_query_flag() ->
    uri_string:dissect_query("flag").

%% normalize/1 on a binary URI: uppercase host + default port removal.
%% OTP 29.0.1: <<"http://host/path">>
normalize_host_case_bin() ->
    uri_string:normalize(<<"http://HOST:80/path">>).
