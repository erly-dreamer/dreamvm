//! Differential sweep of the `binary` and `unicode` module advanced surfaces
//! vs the pinned OTP.
//!
//! Both modules use NIF-backed primitives in OTP. DREAM supplies selected
//! primitives natively and runs OTP's pure BEAM wrappers. This battery
//! drives an escript through `dreamvm escript` AND the pinned OTP `escript`, then
//! asserts line-exact equality on every probe's printed value.
//!
//! ## Surface covered
//!
//! ### binary module
//!
//! - `split/2,3`: default, `[global]`, `[trim]`, `[trim_all]`, overlapping
//!   patterns, `{scope,_}`, multi-pattern list.
//! - `match/2,3`: found, `nomatch`, `{scope,_}`, cross-window longest match.
//! - `matches/2,3`: global, multi-pattern, `{scope,_}`.
//! - `replace/3,4`: default, `[global]`, `{insert_replaced,Pos}`,
//!   `{insert_replaced,[Pos]}`, `{scope,_}`, multi-pattern, fun replacement.
//! - `part/2,3`: positive len, negative len (counts backwards), badarg.
//! - `bin_to_list/1,2,3`: full, with `{Pos,Len}`, 3-arg, negative Len, badarg,
//!   plus `erlang:binary_to_list/3` on an unaligned bitstring view and on the
//!   empty binary.
//! - `erlang:bitstring_to_list/1`: partial tail, unaligned view, badarg, and
//!   a list longer than one yielding slice.
//! - `copy/1,2` (the long copy is checked over its whole content, not a
//!   window).
//! - `encode_unsigned/1,2`; `decode_unsigned/1,2` with the default (big) and
//!   explicit big/little arities, zero, leading-zero padding, and a large
//!   bignum.
//! - `encode_hex/1,2` (uppercase + lowercase), `decode_hex/1` (mixed case, odd
//!   length badarg, non-hex badarg).
//! - `longest_common_prefix/1`, `longest_common_suffix/1` (incl. empty-list
//!   badarg).
//! - `first/1`, `last/1`, `at/2` -- valid and out-of-range badarg.
//! - `referenced_byte_size/1`: inline partial bits and retained subbinary roots.
//! - `list_to_bin/1` and `erlang:iolist_to_binary/1` (iodata).
//! - `join/2`: empty, singleton, interleaving, and invalid input.
//! - `compile_pattern/1`: shape tags `bm`/`ac` (the Resource is opaque --
//!   shape-asserted, not printed).
//! - `size/1`, `byte_size/1`, `bit_size/1`: partial-bit floor, ceiling, and
//!   exact bit count, plus tuple size and badarg.
//!
//! ### unicode module
//!
//! - `erlang:atom_to_binary/2`: UTF-8, Latin-1, and an unrepresentable atom.
//! - `characters_to_binary/1,2,3`: valid ASCII, multi-byte codepoints, mixed
//!   iolist, latin1 in, UTF-8 out, and the exact `{error,_,_}` /
//!   `{incomplete,_,_}` shapes (a known divergence-prone surface), including
//!   surrogate, negative, and bignum list elements and the nested `Rest`.
//! - `characters_to_list/1,2`: same shape families, with paired residual rows
//!   for binary tails and multi-width incomplete input.
//! - The remainders of the conversions OTP runs in `unicode.erl` (UTF-16 and
//!   UTF-32 input, output other than UTF-8): failing integers, fragments
//!   joined across binaries, and binaries longer than 8,192 bytes converted
//!   in parts, including errors in a later part.
//! - `bom_to_encoding/1` for all BOM prefixes.
//! - `encoding_to_bom/1` for `utf8`, `{utf16,big}`, `{utf16,little}`,
//!   `{utf32,big}`, `{utf32,little}`.
//! - `bin_is_7bit/1`: true, false, non-binary (OTP quirk: returns `false`).
//! - `characters_to_nfc_binary/1`, `characters_to_nfd_binary/1`,
//!   `characters_to_nfkc_binary/1`, `characters_to_nfkd_binary/1`.
//!
//! ## Running the differential
//!
//! These tests run in ordinary workspace nextest. Each run boots DREAM's full
//! OTP runtime and the pinned OTP oracle. support::Run this battery directly with:
//!
//! ```text
//! cargo nextest run -p dreamvm-cli --test dream_binary_unicode_diff
//! ```

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, otp_root, tempfile};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

/// Write a temp escript file, return its path.
fn write_escript(tag: &str, body: &str) -> TempFile {
    tempfile(&format!("binary-unicode-{tag}"), ".escript", body)
}

/// Keep only deterministic `tag=value` lines (lines containing `=`).
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        if line.contains('=') {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn run_otp(otp_root: &Path, script: &Path) -> support::Run {
    let mut cmd = Command::new(support::tool_bin(otp_root, "escript"));
    cmd.arg(script);
    support::run_bounded(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path) -> support::Run {
    let mut cmd = Command::new(support::dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    support::run_bounded(cmd, Duration::from_secs(60))
}

// ---------------------------------------------------------------------------
// binary module battery
// ---------------------------------------------------------------------------

/// The binary module probe escript.
///
/// Each probe prints `tag=VALUE` where VALUE is the term rendered with `~0tp`.
/// Badarg probes catch the exception and print `tag=badarg`.
/// Shape probes (compile_pattern) print `tag=bm` or `tag=ac` -- the Resource
/// half is opaque so only the tag atom is compared.
const BINARY_BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    %% Helper: print tag=Value.
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    %% Helper: catch badarg, return the atom 'badarg'.
    Bg = fun(F) -> try F() catch error:badarg -> badarg end end,

    %% --- erlang size BIFs on real BEAM bitstrings ---
    Pr("size_partial_3", erlang:size(<<5:3>>)),
    Pr("size_partial_9", erlang:size(<<0:9>>)),
    Pr("size_tuple", erlang:size({a, b})),
    Pr("size_badarg", Bg(fun() -> erlang:size(42) end)),
    Pr("byte_size_partial_3", erlang:byte_size(<<5:3>>)),
    Pr("byte_size_partial_9", erlang:byte_size(<<0:9>>)),
    Pr("byte_size_badarg", Bg(fun() -> erlang:byte_size(42) end)),
    Pr("bit_size_partial_3", erlang:bit_size(<<5:3>>)),
    Pr("bit_size_partial_9", erlang:bit_size(<<0:9>>)),
    Pr("bit_size_badarg", Bg(fun() -> erlang:bit_size(42) end)),

    %% --- binary:split/{2,3} ---
    Pr("split2_plain",    binary:split(<<"the rain in Spain">>, <<"in">>)),
    Pr("split2_global",   binary:split(<<"the rain in Spain">>, <<"in">>, [global])),
    Pr("split2_trim",     binary:split(<<"aXXb">>, <<"X">>, [global, trim])),
    Pr("split2_trim_all", binary:split(<<"XXaXXbXX">>, <<"X">>, [global, trim_all])),
    Pr("split_empty_subject", binary:split(<<>>, <<"x">>)),
    Pr("split_no_match",  binary:split(<<"hello">>, <<"z">>)),
    Pr("split_multi_pat", binary:split(<<"abcde">>, [<<"b">>, <<"d">>], [global])),
    Pr("split_scope",     binary:split(<<"aabbcc">>, <<"b">>, [{scope, {1, 4}}, global])),
    %% Overlapping patterns: longest match wins (POSIX leftmost-longest).
    Pr("split_overlap",   binary:split(<<"xabcy">>, [<<"ab">>, <<"abc">>], [global])),

    %% --- binary:match/{2,3} ---
    Pr("match2_found",    binary:match(<<"abcabc">>, <<"bc">>)),
    Pr("match2_nomatch",  binary:match(<<"abcabc">>, <<"xyz">>)),
    Pr("match2_empty_sub", binary:match(<<>>, <<"a">>)),
    Pr("match3_scope",    binary:match(<<"abcabc">>, <<"bc">>, [{scope, {3, 3}}])),
    %% Pinned OTP: a negative length reverses the scope; i64::MIN is badarg.
    Pr("match3_scope_negative", binary:match(<<"hello">>, <<"l">>, [{scope, {5, -3}}])),
    Pr("match3_scope_minimum", Bg(fun() -> binary:match(<<"ab">>, <<"a">>, [{scope, {2, -9223372036854775808}}]) end)),
    Pr("match2_multi",    binary:match(<<"foobar">>, [<<"foo">>, <<"bar">>])),
    %% Both candidate matches start 39998 bytes into the subject; only the
    %% returned {Pos, Len} is observable, and it must select the longer match.
    MatchPrefix = binary:copy(<<"x">>, 39998),
    Pr("match2_cross_window_longest",
       binary:match(<<MatchPrefix/binary, "abc">>, [<<"ab">>, <<"abc">>])),

    %% --- binary:matches/{2,3} ---
    Pr("matches2",        binary:matches(<<"abcabc">>, <<"bc">>)),
    Pr("matches2_none",   binary:matches(<<"hello">>, <<"xyz">>)),
    Pr("matches2_multi",  binary:matches(<<"foobarfoo">>, [<<"foo">>, <<"bar">>])),
    Pr("matches3_scope",  binary:matches(<<"abcabc">>, <<"bc">>, [{scope, {0, 3}}])),
    %% Overlapping multi-pattern: longest match at leftmost position.
    Pr("matches_overlap", binary:matches(<<"xabcy">>, [<<"ab">>, <<"abc">>])),

    %% --- binary:replace/{3,4} ---
    Pr("replace3_basic",   binary:replace(<<"abcde">>, <<"b">>, <<"X">>)),
    Pr("replace3_nomatch", binary:replace(<<"hello">>, <<"z">>, <<"X">>)),
    Pr("replace4_global",  binary:replace(<<"ababab">>, <<"a">>, <<"X">>, [global])),
    Pr("replace4_multi",   binary:replace(<<"abcde">>, [<<"b">>, <<"d">>], <<"X">>, [global])),
    Pr("replace4_insert1", binary:replace(<<"abc">>, <<"b">>, <<"[&]">>, [{insert_replaced, 1}])),
    Pr("replace4_insert_list", binary:replace(<<"abc">>, <<"b">>, <<"123">>, [{insert_replaced, [1, 2]}])),
    Pr("replace4_global_insert", binary:replace(<<"aXbXc">>, <<"X">>, <<"-&-">>, [global, {insert_replaced, 1}])),
    Pr("replace4_scope",   binary:replace(<<"aabbcc">>, <<"b">>, <<"X">>, [{scope, {1, 4}}])),
    Pr("replace4_fun",     binary:replace(<<"abcde">>, <<"b">>, fun(M) -> <<"[", M/binary, "]">> end)),

    %% --- binary:part/{2,3} ---
    Pr("part2",          binary:part(<<"hello world">>, {4, 5})),
    Pr("part3",          binary:part(<<"hello world">>, 0, 5)),
    Pr("part_neg",       binary:part(<<"hello world">>, 11, -5)),
    Pr("part_zero_len",  binary:part(<<"hello">>, 0, 0)),
    Pr("part_badarg1",   Bg(fun() -> binary:part(<<"hello">>, {0, 100}) end)),
    Pr("part_badarg2",   Bg(fun() -> binary:part(<<"hello">>, 0, 100) end)),
    Pr("part_neg_start", Bg(fun() -> binary:part(<<"hello">>, -1, 2) end)),

    %% --- binary:bin_to_list/{1,2,3} ---
    Pr("b2l1",     binary:bin_to_list(<<"abc">>)),
    Pr("b2l2",     binary:bin_to_list(<<"abcdef">>, {2, 3})),
    Pr("b2l3",     binary:bin_to_list(<<"abcdef">>, 2, 3)),
    Pr("b2l_neg",  binary:bin_to_list(<<"abcdef">>, 5, -3)),
    Pr("b2l_zero", binary:bin_to_list(<<"hello">>, 0, 0)),
    Pr("b2l_badarg1", Bg(fun() -> binary:bin_to_list(<<"hi">>, {0, 10}) end)),
    Pr("b2l_badarg2", Bg(fun() -> binary:bin_to_list(<<"hi">>, 0, 10) end)),
    %% The two `b2l3_unaligned`/`b2l3_empty_badarg` rows call the plain
    %% `erlang:binary_to_list/3` BIF on an unaligned bitstring view and on the
    %% empty binary: the boundary underneath the `binary` wrapper, distinct
    %% from the ordinary-binary calls above.
    <<_:1, Unaligned:24/bitstring, _:7>> = <<1:1, "abc", 0:7>>,
    Pr("b2l3_unaligned", erlang:binary_to_list(Unaligned, 2, 3)),
    Pr("b2l3_empty_badarg", Bg(fun() -> erlang:binary_to_list(<<>>, 1, 1) end)),

    %% --- erlang:bitstring_to_list/1 ---
    Pr("bits_to_list_empty", erlang:bitstring_to_list(<<>>)),
    Pr("bits_to_list_tail", erlang:bitstring_to_list(<<1, 2, 3:4>>)),
    Pr("bits_to_list_straddle", erlang:bitstring_to_list(<<5:3, 200, 3:2>>)),
    <<_:1, UnalignedBits:20/bitstring, _:3>> = <<1:1, 1, 2, 3:4, 0:3>>,
    Pr("bits_to_list_unaligned", erlang:bitstring_to_list(UnalignedBits)),
    Pr("bits_to_list_badarg", Bg(fun() -> erlang:bitstring_to_list([1]) end)),
    LongBits = <<(binary:copy(<<"x">>, 5000))/binary, 5:3>>,
    LongBitsList = erlang:bitstring_to_list(LongBits),
    Pr("bits_to_list_multi_slice",
       {length(LongBitsList), hd(LongBitsList), lists:last(LongBitsList)}),
    %% Check every byte from an independent integer sequence, not the
    %% conversion under test; include an unaligned view and a partial tail.
    WindowExpected = [I band 255 || I <- lists:seq(0, 8192)],
    WindowBinary = list_to_binary(WindowExpected),
    <<_:1, WindowUnaligned:8193/binary, _:7>> = <<1:1, WindowBinary/binary, 0:7>>,
    true = erlang:bitstring_to_list(WindowBinary) =:= WindowExpected,
    true = erlang:bitstring_to_list(WindowUnaligned) =:= WindowExpected,
    true = erlang:bitstring_to_list(<<WindowUnaligned/binary, 5:3>>) =:=
           WindowExpected ++ [<<5:3>>],
    Pr("bits_to_list_full_window_graphs", true),

    %% --- binary:copy/{1,2} ---
    Pr("copy1",   binary:copy(<<"abc">>)),
    Pr("copy2_3", binary:copy(<<"ab">>, 3)),
    Pr("copy2_0", binary:copy(<<"ab">>, 0)),
    Pr("copy2_1", binary:copy(<<"ab">>, 1)),
    LongCopy = binary:copy(<<"ab">>, 25001),
    %% Check the whole copy: every 2-byte window over all 25001 repetitions
    %% must be "ab", not just one selected slice past the first window.
    CopyPairs = [binary:part(LongCopy, 2 * I, 2) || I <- lists:seq(0, 25000)],
    Pr("copy2_cross_window", {byte_size(LongCopy), lists:usort(CopyPairs), binary:part(LongCopy, 39998, 6)}),

    %% --- binary:encode_unsigned/{1,2}, decode_unsigned/{1,2} ---
    Pr("enc_u1_zero",     binary:encode_unsigned(0)),
    Pr("enc_u1_small",    binary:encode_unsigned(255)),
    Pr("enc_u1_multi",    binary:encode_unsigned(12345678)),
    Pr("enc_u_le",        binary:encode_unsigned(12345678, little)),
    Pr("enc_u_be",        binary:encode_unsigned(12345678, big)),
    Pr("enc_u_bignum",    binary:encode_unsigned(16#FFFFFFFFFFFFFF01)),
    Pr("dec_u1_zero",     binary:decode_unsigned(<<0>>)),
    Pr("dec_u1_small",    binary:decode_unsigned(<<255>>)),
    Pr("dec_u1_multi",    binary:decode_unsigned(<<0, 188, 97, 78>>)),
    Pr("dec_u_le",        binary:decode_unsigned(<<78, 97, 188, 0>>, little)),
    Pr("dec_u_be",        binary:decode_unsigned(<<0, 188, 97, 78>>, big)),
    Pr("dec_u_empty",     binary:decode_unsigned(<<>>)),
    Pr("dec_u_leading0",  binary:decode_unsigned(<<0, 0, 1>>)),
    Pr("dec_u_long_zero_prefix", binary:decode_unsigned(
        <<(binary:copy(<<0>>, 1024))/binary, 42>>)),
    UnalignedUnsignedBacking = <<7:3, 16#12:8, 16#34:8, 0:5>>,
    <<_:3, UnalignedUnsigned:16/bitstring, _/bitstring>> = UnalignedUnsignedBacking,
    Pr("dec_u_unaligned", binary:decode_unsigned(UnalignedUnsigned)),
    Pr("dec_u_bignum",    binary:decode_unsigned(<<16#FF, 16#FF, 16#FF, 16#FF, 16#FF, 16#FF, 16#FF, 16#FF>>)),

    %% --- binary:encode_hex/{1,2}, decode_hex/1 ---
    Pr("enc_hex1",        binary:encode_hex(<<"foo">>)),
    Pr("enc_hex_upper",   binary:encode_hex(<<"foo">>, uppercase)),
    Pr("enc_hex_lower",   binary:encode_hex(<<"foo">>, lowercase)),
    Pr("enc_hex_empty",   binary:encode_hex(<<>>)),
    Pr("dec_hex_upper",   binary:decode_hex(<<"666F6F">>)),
    Pr("dec_hex_lower",   binary:decode_hex(<<"666f6f">>)),
    Pr("dec_hex_mixed",   binary:decode_hex(<<"666F6f">>)),
    Pr("dec_hex_badarg_odd",  Bg(fun() -> binary:decode_hex(<<"66F">>)    end)),
    Pr("dec_hex_badarg_nohex",Bg(fun() -> binary:decode_hex(<<"66GG">>)   end)),

    %% --- binary:longest_common_prefix/1, longest_common_suffix/1 ---
    Pr("lcp_basic",   binary:longest_common_prefix([<<"abc">>, <<"abcd">>, <<"ab">>])),
    Pr("lcp_none",    binary:longest_common_prefix([<<"abc">>, <<"xyz">>])),
    Pr("lcp_single",  binary:longest_common_prefix([<<"hello">>])),
    Pr("lcp_empty_el",binary:longest_common_prefix([<<"abc">>, <<>>, <<"ab">>])),
    Pr("lcp_badarg",  Bg(fun() -> binary:longest_common_prefix([]) end)),
    Pr("lcs_basic",   binary:longest_common_suffix([<<"abcde">>, <<"bcde">>, <<"cde">>])),
    Pr("lcs_none",    binary:longest_common_suffix([<<"abc">>, <<"xyz">>])),
    Pr("lcs_single",  binary:longest_common_suffix([<<"hello">>])),
    Pr("lcs_empty_el",binary:longest_common_suffix([<<"abc">>, <<>>, <<"ab">>])),
    Pr("lcs_badarg",  Bg(fun() -> binary:longest_common_suffix([]) end)),

    %% --- binary:first/1, last/1, at/2 ---
    Pr("first_ok",    binary:first(<<"abc">>)),
    Pr("first_badarg",Bg(fun() -> binary:first(<<>>) end)),
    Pr("last_ok",     binary:last(<<"abc">>)),
    Pr("last_badarg", Bg(fun() -> binary:last(<<>>) end)),
    Pr("at_ok",       binary:at(<<"abc">>, 1)),
    Pr("at_oor",      Bg(fun() -> binary:at(<<"abc">>, 10) end)),
    Pr("at_neg",      Bg(fun() -> binary:at(<<"abc">>, -1) end)),

    %% --- binary:referenced_byte_size/1 ---
    Pr("rbs_basic",   binary:referenced_byte_size(<<"hello">>)),
    Pr("rbs_empty",   binary:referenced_byte_size(<<>>)),
    Pr("rbs_badarg",  Bg(fun() -> binary:referenced_byte_size(not_a_bin) end)),
    Backing = <<0:2048>>,
    Sub = binary:part(Backing, 8, 128),
    Pr("rbs_sub_backing", binary:referenced_byte_size(Sub)),
    SmallBits = <<1:16>>,
    <<Partial:9/bitstring, _:7>> = SmallBits,
    Pr("rbs_partial_inline", binary:referenced_byte_size(Partial)),
    <<_:1, RetainedPartial/bitstring>> = Backing,
    Pr("rbs_partial_backing", binary:referenced_byte_size(RetainedPartial)),

    %% --- binary:list_to_bin/1 ---
    Pr("l2b_basic",   binary:list_to_bin([97, 98, 99])),
    Pr("l2b_nested",  binary:list_to_bin([97, [98, <<"c">>]])),
    Pr("l2b_empty",   binary:list_to_bin([])),
    Pr("l2b_tail",    binary:list_to_bin([1|<<2>>])),
    Pr("l2b_bare",    Bg(fun() -> binary:list_to_bin(Sub) end)),
    Pr("l2b_partial", Bg(fun() -> binary:list_to_bin([Partial]) end)),
    Pr("l2b_single_same", erts_debug:same(Sub, binary:list_to_bin([Sub]))),
    Pr("l2b_single_backing", binary:referenced_byte_size(binary:list_to_bin([Sub]))),
    Pr("l2b_copy_backing", binary:referenced_byte_size(binary:list_to_bin([Sub,<<>>]))),
    Pr("erl_l2b_tail", erlang:list_to_binary([1|<<2>>])),
    Pr("erl_l2b_bare", Bg(fun() -> erlang:list_to_binary(Sub) end)),
    Pr("erl_l2b_partial", Bg(fun() -> erlang:list_to_binary([Partial]) end)),
    Pr("erl_l2b_single_same", erts_debug:same(Sub, erlang:list_to_binary([Sub]))),
    Pr("erl_i2b_bare", erlang:iolist_to_binary(<<"abc">>)),
    Pr("erl_i2b_bare_same", erts_debug:same(Sub, erlang:iolist_to_binary(Sub))),
    Pr("erl_i2b_nested", erlang:iolist_to_binary([97, [98, <<"c">>]])),
    Pr("erl_i2b_tail", erlang:iolist_to_binary([1|<<2>>])),
    Pr("erl_i2b_partial", Bg(fun() -> erlang:iolist_to_binary([Partial]) end)),
    Pr("erl_iovec_nested", erlang:iolist_to_iovec([<<1,2>>,3,<<4>>])),
    Pr("erl_iovec_empty", erlang:iolist_to_iovec([])),
    Pr("erl_iovec_bad_tail", Bg(fun() -> erlang:iolist_to_iovec([1|Partial]) end)),

    %% --- binary:compile_pattern/1: shape only (tag atom, resource is opaque) ---
    {bm, _} = binary:compile_pattern(<<"rain">>),
    Pr("cp_single_tag", bm),
    {ac, _} = binary:compile_pattern([<<"foo">>, <<"bar">>]),
    Pr("cp_multi_tag", ac),
    Pr("cp_empty_badarg", Bg(fun() -> binary:compile_pattern(<<>>) end)),
    Pr("cp_empty_list_badarg", Bg(fun() -> binary:compile_pattern([]) end)),
    Pr("cp_empty_member_badarg", Bg(fun() -> binary:compile_pattern([<<"ok">>, <<>>]) end)),

    %% --- binary:join/2 ---
    Pr("join_basic",  binary:join([<<"a">>, <<"b">>, <<"c">>], <<",">>)),
    Pr("join_empty",  binary:join([], <<",">>)),
    Pr("join_single", binary:join([<<"only">>], <<",">>)),
    Pr("join_single_same", erts_debug:same(Sub, binary:join([Sub], <<",">>))),
    Pr("join_bad_separator", Bg(fun() -> binary:join([<<"a">>], wrong) end)),
    Pr("join_bad_head", Bg(fun() -> binary:join([<<"a">>, wrong], <<",">>) end)),
    Pr("join_bad_tail", Bg(fun() -> binary:join([<<"a">> | wrong], <<",">>) end)),

    halt(0).
"#;

// ---------------------------------------------------------------------------
// unicode module battery
// ---------------------------------------------------------------------------

/// The unicode module probe escript.
const UNICODE_BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    Bg = fun(F) -> try F() catch error:badarg -> badarg end end,

    %% --- erlang:atom_to_binary/2 and its /1 BEAM wrapper ---
    Pi = binary_to_atom(<<207, 128>>, utf8),
    EAcute = binary_to_atom(<<195, 169>>, utf8),
    Pr("atb_utf8", atom_to_binary(Pi, utf8)),
    Pr("atb_unicode", atom_to_binary(Pi, unicode)),
    Pr("atb_latin1", atom_to_binary(EAcute, latin1)),
    Pr("atb_latin1_badarg", Bg(fun() -> atom_to_binary(Pi, latin1) end)),
    Pr("atb_default", atom_to_binary(Pi)),

    %% --- unicode:characters_to_binary/{1,2,3} ---
    %% Valid inputs.
    Pr("ctb1_ascii",   unicode:characters_to_binary(<<"hello">>)),
    Pr("ctb1_list",    unicode:characters_to_binary([72, 101, 108, 108, 111])),
    Pr("ctb1_utf8_2b", unicode:characters_to_binary(<<195, 169>>)),    %% U+00E9 é
    Pr("ctb1_iolist",  unicode:characters_to_binary([72, <<"ello">>])),
    Pr("ctb2_utf8",    unicode:characters_to_binary(<<"hello">>, utf8)),
    Pr("ctb2_latin1",  unicode:characters_to_binary(<<192, 193>>, latin1)),
    Pr("ctb2_unicode", unicode:characters_to_binary([16#263A], utf8)),   %% U+263A
    Pr("ctb2_bad_encoding_frame",
       (try unicode:characters_to_binary(<<"a">>, bogus)
        catch error:badarg:Stack1 -> hd(Stack1) end)),
    Pr("ctl2_bad_encoding_frame",
       (try unicode:characters_to_list(<<"a">>, bogus)
        catch error:badarg:Stack2 -> hd(Stack2) end)),
    %% The NIF returns a valid input binary itself, including a singleton
    %% binary list's head. These assert its retained backing, not just bytes.
    Source = binary:part(binary:copy(<<$A>>, 100), 10, 70),
    Pr("ctb2_binary_same", erts_debug:same(Source, unicode:characters_to_binary(Source, utf8))),
    Pr("ctb2_singleton_same", erts_debug:same(Source, unicode:characters_to_binary([Source], utf8))),
    Pr("ctb2_singleton_backing", binary:referenced_byte_size(unicode:characters_to_binary([Source], utf8))),
    Pr("ctb3_utf8utf8",unicode:characters_to_binary([72, 101, 108, 108, 111], utf8, utf8)),
    Pr("ctb3_lat_utf8",unicode:characters_to_binary(<<192, 193>>, latin1, utf8)),
    %% {error, _EncodedSoFar, Rest} for invalid UTF-8 byte.
    Pr("ctb_err_inv",  unicode:characters_to_binary(<<128>>, utf8)),
    Pr("ctb_err_seq",  unicode:characters_to_binary(<<255, 254>>, utf8)),
    Pr("ctb_err_mid",  unicode:characters_to_binary([104, <<128>>, 105], utf8)),
    Pr("ctb_err_nested_rest", unicode:characters_to_binary([[<<$a, 255, $b>>, <<$c>>], <<$d>>], utf8)),
    %% {incomplete, _EncodedSoFar, Rest} for truncated multi-byte sequence.
    Pr("ctb_inc_2b",   unicode:characters_to_binary(<<16#C3>>, utf8)),
    Pr("ctb_inc_3b",   unicode:characters_to_binary(<<16#E2, 16#82>>, utf8)),
    Pr("ctb_inc_4b",   unicode:characters_to_binary(<<16#F0, 16#9F>>, utf8)),
    %% Empty input.
    Pr("ctb_empty",    unicode:characters_to_binary(<<>>)),
    Pr("ctb_empty_list",unicode:characters_to_binary([])),
    %% Badarg for a type-wrong leaf (not chardata).
    Pr("ctb_badarg_atom",   Bg(fun() -> unicode:characters_to_binary([foo]) end)),
    Pr("ctb_badarg_tuple",  Bg(fun() -> unicode:characters_to_binary([{x}]) end)),
    %% Integers that are not code points end conversion with {error, _, Rest},
    %% Rest keeping the failing cell inside every enclosing list's tail.
    Pr("ctb_err_surrogate_list",   unicode:characters_to_binary([$a, 16#D800, $b])),
    Pr("ctb_err_surrogate_nested", unicode:characters_to_binary([$a, [$b, 16#D800], $c])),
    Pr("ctb_err_surrogate_deep",   unicode:characters_to_binary([[[16#DFFF]]])),
    Pr("ctb_err_surrogate_utf8",   unicode:characters_to_binary(<<$a, 16#ED, 16#A0, 16#80>>)),
    Pr("ctb_err_surrogate_utf32",  unicode:characters_to_binary(<<0, 0, 16#D8, 0>>, utf32)),
    Pr("ctb_err_big_pos",          unicode:characters_to_binary([1 bsl 100])),
    Pr("ctb_err_big_neg",          unicode:characters_to_binary([$a, -(1 bsl 100), $b])),
    Pr("ctb_err_negative",         unicode:characters_to_binary([$a, -1])),
    Pr("ctb_err_above_max",        unicode:characters_to_binary([16#110000])),
    Pr("ctb_err_latin1_range",     unicode:characters_to_binary([$a, 256], latin1)),
    Pr("ctb_err_bin_in_list",      unicode:characters_to_binary([$x, <<$a, 255, $b>>, $y])),
    Pr("ctb_err_bin_tail",         unicode:characters_to_binary([$x | <<$a, 255>>])),
    %% The BIF converts `[Binary]` as `Binary`: the rest is not list-wrapped.
    Pr("ctb_err_singleton",        unicode:characters_to_binary([<<$a, 255>>])),
    Pr("ctb_err_singleton_utf8",   unicode:characters_to_binary([<<$a, 226, $x>>], utf8)),
    Pr("ctb3_err_singleton",       unicode:characters_to_binary([<<$a, 255>>], utf8, utf8)),
    Pr("ctl_err_singleton",        unicode:characters_to_list([<<$a, 255>>])),
    %% A pending fragment the next element cannot complete goes in front of
    %% the rest as a two-element list.
    Pr("ctb_err_pending_bin",      unicode:characters_to_binary([<<$a, 16#C3>>, <<$b>>])),
    Pr("ctl_err_pending_bin",      unicode:characters_to_list([<<$a, 16#C3>>, <<$b>>])),
    Pr("ctb_err_pending_int",      unicode:characters_to_binary([<<$a, 16#C3>>, $b, $c])),
    Pr("ctl_err_pending_int",      unicode:characters_to_list([<<$a, 16#C3>>, $b, $c])),
    Pr("ctb_err_pending_tail",     unicode:characters_to_binary([<<$a, 16#C3>> | <<$b>>])),
    Pr("ctb_err_pending_nested",   unicode:characters_to_binary([[<<$a, 16#C3>>], <<$b>>, $z])),
    Pr("ctb_err_pending_3b",       unicode:characters_to_binary([<<$a, 16#E2>>, <<16#82, $x>>])),
    Pr("ctb_inc_split_leaves",     unicode:characters_to_binary([<<$a>>, <<16#E2>>, <<16#82>>])),
    Pr("ctl_inc_split_leaves",     unicode:characters_to_list([<<$a>>, <<16#E2, 16#82>>])),
    %% The BIFs hold any sequence cut short by the end of a binary and judge
    %% it by its bit patterns at the end of the input.
    Pr("ctb_end_bad_fragment",     unicode:characters_to_binary([<<$a>>, <<16#E2, $x>>])),
    Pr("ctb_end_overlong_lead",    unicode:characters_to_binary(<<$a, 16#C0>>)),
    Pr("ctl_end_surrogate_lead",   unicode:characters_to_list([<<$a, 16#ED, 16#A0>>])),
    Pr("ctb_held_bad_then_int",    unicode:characters_to_binary([<<$a, 16#E2, $x>>, $z])),
    Pr("ctb_held_bad_then_bin",    unicode:characters_to_binary([<<$a, 16#F5>>, <<$y, $z>>])),
    Pr("ctb3_end_surrogate_lead",  unicode:characters_to_binary([<<$a, 16#ED, 16#A0>>], utf8, utf16)),

    %% --- remainders of the conversions OTP runs in unicode.erl ---
    %% UTF-16 or UTF-32 input, or output other than UTF-8. `ml_map/3` wraps a
    %% failing integer in a list, joins a held fragment with the bytes that
    %% complete it into a binary of its own, and converts a binary longer
    %% than 8,192 bytes as parts. Large binaries print as size and hash.
    Sum = fun Sum(B) when is_binary(B), byte_size(B) > 12 ->
                  {bin, byte_size(B), erlang:phash2(B)};
              Sum([H | T]) -> [Sum(H) | Sum(T)];
              Sum(T) when is_tuple(T) -> list_to_tuple([Sum(E) || E <- tuple_to_list(T)]);
              Sum(X) -> X
          end,
    Pe = fun(Tag, F) -> Pr(Tag, Sum(Bg(F))) end,
    %% An exception prints with its top stacktrace frame: arguments, file,
    %% line, and error_info.
    Pf = fun(Tag, F) -> Pr(Tag, try Sum(F()) catch C:R:St -> {C, R, Sum(hd(St))} end) end,
    C3 = fun(D, I, O) -> fun() -> unicode:characters_to_binary(D, I, O) end end,
    C2 = fun(D, I) -> fun() -> unicode:characters_to_binary(D, I) end end,
    L2 = fun(D, I) -> fun() -> unicode:characters_to_list(D, I) end end,
    Pe("erl_int_latin1",          C3([300, 98], utf8, latin1)),
    Pe("erl_int_surrogate_utf16", C3([16#D800, 98], utf8, utf16)),
    Pf("erl_int_neg_latin1",      C3([-1, 98], unicode, latin1)),
    Pf("erl_int_negbig_latin1",   C3([-(1 bsl 70), 98], unicode, latin1)),
    Pf("erl_int_neg_latin1_resumed", C3([binary:copy(<<97>>, 200000), -1], utf8, latin1)),
    Pf("erl_int_neg_latin1_resumed_utf16",
       C3([binary:copy(<<0, 97>>, 100000), [-7]], utf16, latin1)),
    Pf("ctb3_badarg_element",     C3([foo], utf8, latin1)),
    Pf("ctb3_badarg_element_resumed", C3([binary:copy(<<97>>, 200000), foo], utf16, utf8)),
    Pf("ctb3_badarg_native_pair", C3([foo], utf8, utf8)),
    Pf("ctb3_badarg_native_resumed", C3([binary:copy(<<97>>, 200000), foo], latin1, utf8)),
    Pf("ctb3_badarg_encoding",    C3([300], utf8, bogus)),
    Pf("ctb2_badarg_utf16",       C2([foo], utf16)),
    Pf("ctl2_badarg_utf16",       L2([foo], utf16)),
    Pe("erl_int_neg_utf16",       C3([-1, 98], unicode, utf16)),
    Pe("erl_int_big_utf16",       C3([1 bsl 70, 98], unicode, utf16)),
    Pe("erl_int_nested",          C3([[97, 300], 98], unicode, latin1)),
    Pe("erl_int_improper",        C3([<<"a">>, [97, 300 | <<"x">>]], unicode, latin1)),
    Pe("erl_int_ctl2_utf16",      L2([16#110000, 98], utf16)),
    Pe("erl_int_ctb2_utf16",      C2([16#110000, 98], utf16)),
    Pe("erl_int_latin1_utf16",    C3([300, 98], latin1, utf16)),
    Pe("erl_int_latin1_latin1",   C3([97, 300], latin1, latin1)),
    Pe("erl_join_err",            C2([<<216>>, <<0, 0, 98>>], utf16)),
    Pe("erl_join_err_trailing",   C2([<<216>>, <<0, 0, 98, 0, 99>>], utf16)),
    Pe("erl_join_err_nested",     C2([<<216>>, [<<0, 0, 98>>]], utf16)),
    Pe("erl_join_ctl2",           L2([<<216>>, <<0, 0, 98>>], utf16)),
    Pe("erl_pend_int",            C2([<<216>>, 98], utf16)),
    Pe("erl_pend_int_nested",     C2([<<216>>, [98]], utf16)),
    Pe("erl_pend_int_outer",      C2([[<<216>>], 98], utf16)),
    Pe("erl_pend_big",            C2([<<216>>, 1 bsl 70], utf16)),
    Pe("erl_pend_neg_latin1",     C3([<<16#C3>>, -1], utf8, latin1)),
    Pe("erl_pend_gather_int",     C2([<<216>>, <<0>>, <<0>>, 98], utf16)),
    Pe("erl_pend_gather_end",     C2([<<216>>, <<0>>, <<0>>], utf16)),
    Pe("erl_pend_empty_int",      C2([<<216>>, [], <<>>, 98], utf16)),
    Pe("erl_pend_utf32_out",      C3([<<216>>, 98], utf16, utf32)),
    Pe("erl_utf8_gather_end",     C3([<<16#E0>>, <<16#41>>], utf8, latin1)),
    Pe("erl_utf8_join_err",       C3([<<16#E0>>, <<16#41, 16#42>>], utf8, latin1)),
    Pe("erl_utf8_join_ok",        C3([<<16#C3>>, <<16#A9, $x>>], utf8, latin1)),
    Pe("erl_utf8_join_range",     C3([<<16#E2>>, <<16#82, 16#AC>>], utf8, latin1)),
    Pe("erl_utf8_join_range_tail", C3([<<16#E2>>, <<16#82, 16#AC, $z>>, 98], utf8, latin1)),
    Pe("erl_le_chain_ok",         C2([<<0>>, <<16#D8, 0, 16#DC>>], {utf16, little})),
    Pe("erl_le_chain_err",        C2([<<0>>, <<16#D8, 0, 0>>], {utf16, little})),
    Pe("erl_utf32_join_err",      C2([<<0, 0>>, <<16#D8, 0, 1, 2>>], utf32)),
    Pe("erl_tail_join",           C2([<<216>> | <<0, 0, 98>>], utf16)),
    Pe("erl_tail_err",            C2([<<0, 97>> | <<16#DC, 0, 0, 98>>], utf16)),
    Pe("erl_tail_regather",       C2([<<216>>, <<0, 0>> | <<99>>], utf16)),
    Pe("erl_tail_regather_ok",    C2([<<216>>, <<0>> | <<16#DC, 0, 0, 98>>], utf16)),
    Pe("erl_tail_absorb",         C2([<<216>> | <<0>>], utf16)),
    Pe("erl_top_err",             C2(<<0, 97, 16#DC, 0, 0, 98>>, utf16)),
    Pe("erl_list_err",            C2([<<0, 97, 16#DC, 0, 0, 98>>, 99], utf16)),
    Pe("erl_empty_bins",          C2([<<>>, [<<>>], <<0, 97>> | <<>>], utf16)),
    Bad = fun(N, At) -> <<(binary:copy(<<"a">>, At))/binary, 255,
                          (binary:copy(<<"b">>, N - At - 1))/binary>> end,
    Pe("erl_part_err_first",      C3([Bad(9001, 1), 122], utf8, latin1)),
    Pe("erl_part_top_err_first",  C3(Bad(9001, 1), utf8, latin1)),
    Pe("erl_part_top_err_last",   C3(Bad(9001, 8500), utf8, latin1)),
    Pe("erl_part_err_last",       C3([Bad(9001, 8500), 122], utf8, latin1)),
    Pe("erl_part_err_middle",     C3([Bad(20000, 9000), 122], utf8, latin1)),
    Pe("erl_part_err_start",      C3([Bad(20000, 5), 122], utf8, latin1)),
    Pe("erl_part_tail",           C3([97 | Bad(9001, 3)], utf8, latin1)),
    Pe("erl_part_nested",         C3([[Bad(9001, 9000)], 1], utf8, latin1)),
    Pe("erl_part_ctl2_le",        L2([Bad(9001, 1), 122], {utf16, little})),
    U16 = fun(N) -> binary:copy(<<0, $a>>, N) end,
    Straddle = fun(BadAt) ->
                   B0 = <<(U16(4095))/binary, 16#D8, 0, 16#DC, 0, (U16(5902))/binary>>,
                   <<Pre:BadAt/binary, _:2/binary, Post/binary>> = B0,
                   <<Pre/binary, 16#DC, 0, Post/binary>>
               end,
    [Pe("erl_part_shift_" ++ integer_to_list(At), C2([Straddle(At), 122], utf16))
     || At <- [16384, 16388, 16390]],
    Pe("erl_part_join_err",
       C2([<<(U16(4095))/binary, 16#D8, 0, 0, $x, (U16(10))/binary>>, 122], utf16)),
    Pe("erl_part_incomplete",     C2(<<(U16(4500))/binary, 0>>, utf16)),
    Pe("erl_part_incomplete_list", C2([<<(U16(4500))/binary, 0>>], utf16)),
    Pe("erl_part_le_chain",
       C2([<<(binary:copy(<<"a", 0>>, 4095))/binary, 1, 16#D8, 0, 16#DC, $b, 0, 255>>],
          {utf16, little})),
    Pe("erl_part_utf32_err",
       C2([<<(binary:copy(<<0, 0, 0, $a>>, 3000))/binary, 0, 17, 0, 0>>, 7], utf32)),
    Pe("erl_part_ctl2_err",       L2([<<(U16(5000))/binary, 16#DC, 0, 0, 1>>, 122], utf16)),
    A8 = fun(N) -> binary:copy(<<"a">>, N) end,
    Pe("erl_part_utf8_join_then_err",
       C3([<<(A8(8191))/binary, 16#C3, 16#A9, (A8(8191))/binary, 255, "zz">>], utf8, latin1)),
    Pe("erl_part_utf8_join_range",
       C3([<<(A8(8191))/binary, 16#E2, 16#82, 16#AC, "tail">>, 9], utf8, latin1)),
    Pe("erl_part_utf8_incomplete", C3(<<(A8(8191))/binary, 16#E2, 16#82>>, utf8, latin1)),
    Pe("erl_part_utf8_gather_end", C3(<<(A8(8191))/binary, 16#E2, 16#41>>, utf8, latin1)),
    Pe("erl_part_utf8_valid",     C3([<<(A8(9000))/binary, 16#C3, 16#A9>>, <<"x">>], utf8, latin1)),
    Pe("erl_part_utf16_out",      C3([<<(A8(20000))/binary, 255>>], latin1, utf16)),

    %% --- unicode:characters_to_list/{1,2} ---
    Pr("ctl1_ascii",   unicode:characters_to_list(<<"hello">>)),
    Pr("ctl1_list",    unicode:characters_to_list([72, 101, 108, 108, 111])),
    Pr("ctl1_utf8_2b", unicode:characters_to_list(<<195, 169>>)),      %% é
    Pr("ctl1_iolist",  unicode:characters_to_list([104, <<"ello">>])),
    Pr("ctl2_utf8",    unicode:characters_to_list(<<"hello">>, utf8)),
    Pr("ctl2_latin1",  unicode:characters_to_list(<<192, 193>>, latin1)),
    Pr("ctl_err_inv",  unicode:characters_to_list(<<128>>, utf8)),
    Pr("ctl_err_bin_tail", unicode:characters_to_list([$x | <<$a, 255>>])),
    Pr("ctl_inc_2b",   unicode:characters_to_list(<<16#C3>>, utf8)),
    Pr("ctl_inc_3b",   unicode:characters_to_list(<<16#E2, 16#82>>, utf8)),
    Pr("ctl_inc_4b",   unicode:characters_to_list(<<16#F0, 16#9F>>, utf8)),
    Pr("ctl_empty",    unicode:characters_to_list(<<>>)),
    Pr("ctl_badarg_atom", Bg(fun() -> unicode:characters_to_list([foo]) end)),
    Pr("ctl_err_surrogate_list",   unicode:characters_to_list([$a, 16#D800, $b])),
    Pr("ctl_err_surrogate_utf8",   unicode:characters_to_list(<<$a, 16#ED, 16#A0, 16#80>>)),
    Pr("ctl_err_big_pos",          unicode:characters_to_list([$a, [1 bsl 100]])),
    Pr("ctl_err_big_neg",          unicode:characters_to_list([-(1 bsl 100)])),
    Pr("ctl_err_negative",         unicode:characters_to_list([[-7], $b])),

    %% --- large binary leaves (beyond one scheduling slice) ---
    Big = binary:copy(<<"a", 195, 169, 226, 130, 172, 240, 159, 152, 128>>, 30000),
    Pr("big_ctb_list", erlang:phash2(unicode:characters_to_binary([Big, $z]))),
    Pr("big_ctl", erlang:phash2(unicode:characters_to_list(Big))),
    Pr("big_ctl_latin1", erlang:phash2(unicode:characters_to_list(Big, latin1))),
    Pr("big_ctb_same", erts_debug:same(Big, unicode:characters_to_binary(Big))),
    Pr("big_ctb_singleton_same", erts_debug:same(Big, unicode:characters_to_binary([Big]))),
    Pr("big_ctb3_same", erts_debug:same(Big, unicode:characters_to_binary(Big, utf8, utf8))),
    Pr("big_ctb3_latin1", erlang:phash2(unicode:characters_to_binary(Big, latin1, unicode))),
    Pr("big_ctb_utf16", erlang:phash2(unicode:characters_to_binary(
        unicode:characters_to_binary(Big, utf8, utf16), utf16))),
    Pr("big_ctb_utf32le", erlang:phash2(unicode:characters_to_list(
        unicode:characters_to_binary(Big, utf8, {utf32, little}), {utf32, little}))),
    Cut = fun(N, Tail) -> <<(binary:copy(<<"a">>, N))/binary, Tail/binary>> end,
    [Pr("big_err_" ++ integer_to_list(N),
        {erlang:phash2(unicode:characters_to_binary(Cut(N, <<226, 130, $x, $y>>))),
         erlang:phash2(unicode:characters_to_list(Cut(N, <<240, 159, 152>>)))})
     || N <- [131065, 131066, 131067, 131068, 200000]],
    Pr("big_inc", erlang:phash2(unicode:characters_to_list(Cut(300000, <<226, 130>>)))),
    %% A scalar completed across leaves leaves the second leaf's UTF-32 units
    %% off the slice edges; `<<254,255,0>>` alone could not end the input.
    U32 = [<<0, 0, 0>>, <<0, (binary:copy(<<65, 0, 0, 0>>, 32765))/binary,
                         254, 255, 0, 0, 65, 0, 0, 0>>],
    Pr("big_utf32le_split", {erlang:phash2(unicode:characters_to_list(U32, {utf32, little})),
                             erlang:phash2(unicode:characters_to_binary(U32, {utf32, little}))}),
    Pr("big_ctb3_utf16", erlang:phash2(unicode:characters_to_binary(Big, utf8, {utf16, little}))),
    Pr("big_ctb3_utf32", erlang:phash2(unicode:characters_to_binary(
        unicode:characters_to_binary(Big, utf8, utf16), utf16, utf32))),
    Pr("big_ctb3_latin1_err", erlang:phash2(unicode:characters_to_binary(
        [Cut(200000, <<195, 169>>), <<226, 130, 172, $z>>], utf8, latin1))),
    Shifted = erts_debug:unaligned_bitstring(Big, 1),
    Pr("big_unaligned", {erlang:phash2(unicode:characters_to_binary([Shifted, $z])),
                         erlang:phash2(unicode:characters_to_list(Shifted, utf8)),
                         erlang:phash2(unicode:characters_to_binary(
                             erts_debug:unaligned_bitstring(Cut(200000, <<255, $x>>), 3)))}),

    %% --- unicode:bom_to_encoding/1 ---
    Pr("bom_utf8",     unicode:bom_to_encoding(<<239, 187, 191, 104, 105>>)),
    Pr("bom_utf16be",  unicode:bom_to_encoding(<<254, 255, 0, 65>>)),
    Pr("bom_utf16le",  unicode:bom_to_encoding(<<255, 254, 65, 0>>)),
    Pr("bom_utf32be",  unicode:bom_to_encoding(<<0, 0, 254, 255, 0, 0, 0, 65>>)),
    Pr("bom_utf32le",  unicode:bom_to_encoding(<<255, 254, 0, 0, 65, 0, 0, 0>>)),
    Pr("bom_none",     unicode:bom_to_encoding(<<"hello">>)),
    Pr("bom_empty",    unicode:bom_to_encoding(<<>>)),

    %% --- unicode:encoding_to_bom/1 ---
    Pr("enc2bom_utf8",    unicode:encoding_to_bom(utf8)),
    Pr("enc2bom_utf16be", unicode:encoding_to_bom({utf16, big})),
    Pr("enc2bom_utf16le", unicode:encoding_to_bom({utf16, little})),
    Pr("enc2bom_utf32be", unicode:encoding_to_bom({utf32, big})),
    Pr("enc2bom_utf32le", unicode:encoding_to_bom({utf32, little})),

    %% --- unicode:bin_is_7bit/1 ---
    Pr("b7bit_all7",   unicode:bin_is_7bit(<<1, 2, 127>>)),
    Pr("b7bit_has8",   unicode:bin_is_7bit(<<1, 2, 128>>)),
    Pr("b7bit_empty",  unicode:bin_is_7bit(<<>>)),
    %% Non-binary: OTP NIF returns false (not badarg) -- pin the quirk.
    Pr("b7bit_atom",   unicode:bin_is_7bit(foo)),
    Pr("b7bit_window", unicode:bin_is_7bit(<<(binary:copy(<<65>>, 40000))/binary, 128>>)),

    %% --- normalization: characters_to_nfc/nfd/nfkc/nfkd binary ---
    %% These are pure-Erlang in unicode.beam using unicode_util tables.
    %% NFC: e + combining-acute (U+0065 U+0301) -> U+00E9 (one precomposed char).
    Pr("nfc_e_acute",  unicode:characters_to_nfc_binary([16#65, 16#301])),
    %% NFD: precomposed U+00E9 -> [U+0065, U+0301].
    Pr("nfd_e_acute",  unicode:characters_to_nfd_binary(<<195, 169>>)),
    %% NFKC: Kelvin sign U+212A -> 'K' U+004B.
    Pr("nfkc_kelvin",  unicode:characters_to_nfkc_binary([16#212A])),
    %% NFKD: same.
    Pr("nfkd_kelvin",  unicode:characters_to_nfkd_binary([16#212A])),
    %% NFC on already-composed: idempotent.
    Pr("nfc_idem",     unicode:characters_to_nfc_binary(<<195, 169>>)),
    %% NFD on decomposed: idempotent.
    Pr("nfd_idem",     unicode:characters_to_nfd_binary([16#65, 16#301])),

    halt(0).
"#;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Differential binary module sweep: DREAM vs the pinned OTP.
#[test]
fn binary_module_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let script = write_escript("binary", BINARY_BATTERY);

    // OTP reference.
    let otp_run = run_otp(&otp_root, &script);
    assert!(
        !otp_run.timed_out,
        "OTP escript timed out; stderr:\n{}",
        otp_run.stderr
    );
    assert_eq!(
        otp_run.code(),
        0,
        "OTP escript failed; stderr:\n{}\nstdout:\n{}",
        otp_run.stderr,
        otp_run.stdout
    );
    let otp_lines = probe_lines(&otp_run.stdout);
    assert!(
        !otp_lines.is_empty(),
        "OTP produced no probe lines; raw stdout:\n{}",
        otp_run.stdout
    );

    // DREAM.
    let dream_run = run_dream(&otp_root, &script);
    assert!(
        !dream_run.timed_out,
        "dreamvm escript timed out; stdout:\n{}\nstderr:\n{}",
        dream_run.stdout, dream_run.stderr
    );
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr,
        dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM binary module output diverged from the pinned OTP.\n\
         --- OTP ---\n{otp_lines}\n--- DREAM ---\n{dream_lines}"
    );
}

/// Differential unicode module sweep: DREAM vs the pinned OTP.
#[test]
fn unicode_module_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let script = write_escript("unicode", UNICODE_BATTERY);

    // OTP reference.
    let otp_run = run_otp(&otp_root, &script);
    assert!(
        !otp_run.timed_out,
        "OTP escript timed out; stderr:\n{}",
        otp_run.stderr
    );
    assert_eq!(
        otp_run.code(),
        0,
        "OTP escript failed; stderr:\n{}\nstdout:\n{}",
        otp_run.stderr,
        otp_run.stdout
    );
    let otp_lines = probe_lines(&otp_run.stdout);
    assert!(
        !otp_lines.is_empty(),
        "OTP produced no probe lines; raw stdout:\n{}",
        otp_run.stdout
    );

    // DREAM.
    let dream_run = run_dream(&otp_root, &script);
    assert!(
        !dream_run.timed_out,
        "dreamvm escript timed out; stdout:\n{}\nstderr:\n{}",
        dream_run.stdout, dream_run.stderr
    );
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr,
        dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM unicode module output diverged from the pinned OTP.\n\
         --- OTP ---\n{otp_lines}\n--- DREAM ---\n{dream_lines}"
    );
}
