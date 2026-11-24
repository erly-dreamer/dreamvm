%% bs_match_fail_restore: a FAILED sub-byte `bs_match` must leave the source
%% binary intact for the next clause.
%%
%% The OTP compiler lowers a failable sub-byte binary pattern to
%% `bs_start_match3` -> `bs_get_position` (save start pos) -> `bs_match`, with a
%% `bs_set_position` (restore) + `bs_get_tail` on the fail label. When the
%% leading literal `=:=` mismatches, control falls through to the next clause,
%% which must observe the ORIGINAL binary (position restored to the start), not
%% the post-advance remainder. Verified against OTP 29.0.1.
%%
%% Root cause class this fixture pins: the match-context state leaking the
%% advanced offset into the fall-through clause (DREAM saw `{fallthrough,0}`
%% where OTP sees `{fallthrough,1}`).
-module(bs_match_fail_restore).
-export([
    f/1,
    hpack_shape/1,
    nested/1,
    partial_then_fail/1,
    success/1,
    two_clause_size/1
]).

%% The minimal differential repro. The first clause's 3-bit literal `2#001`
%% fails to match the leading bits of <<130>> (130 = 2#10000010, top 3 bits =
%% 2#100); control must fall through with the original binary intact.
%%   f(<<130>>)            -> {fallthrough,1}   (byte_size of the ORIGINAL)
%%   f(<<2#001:3, 0:5>>)   -> matched
f(<<2#001:3, _/bitstring>>) -> matched;
f(B) when is_binary(B) -> {fallthrough, byte_size(B)}.

%% An HPACK-shaped leading-bit dispatch: several clauses each peel a different
%% leading-bit prefix off the SAME original binary. Every earlier clause that
%% fails must restore the offset so the next clause re-matches from bit 0.
%% (Models hpax/HPACK: indexed header 1xxxxxxx, literal-incremental 01xxxxxx,
%% dynamic-table-size-update 001xxxxx, literal-never-indexed 0001xxxx, else.)
hpack_shape(<<1:1, Index:7, _/bitstring>>) -> {indexed, Index};
hpack_shape(<<2#01:2, Index:6, _/bitstring>>) -> {literal_inc, Index};
hpack_shape(<<2#001:3, MaxSize:5, _/bitstring>>) -> {table_size, MaxSize};
hpack_shape(<<2#0001:4, Index:4, _/bitstring>>) -> {literal_never, Index};
hpack_shape(B) when is_binary(B) -> {fallthrough, byte_size(B)}.

%% Nested binary match: the outer clause binds a sub-byte tail, then the body
%% re-matches that tail. The first inner clause fails; the second must see the
%% intact tail. Exercises restore on a tail that is itself a BitBinary.
nested(<<Tag:3, Rest/bitstring>>) -> inner(Tag, Rest);
nested(B) when is_binary(B) -> {nomatch, byte_size(B)}.

inner(Tag, <<2#11:2, V:6>>) -> {tag, Tag, two, V};
inner(Tag, Rest) when is_bitstring(Rest) -> {tag, Tag, rest, bit_size(Rest)}.

%% A match that PARTIALLY succeeds (consumes the first field) then fails on a
%% later field. The offset advanced mid-pattern; on failure it must still be
%% restored to the clause start so the next clause sees the whole binary.
%%   partial_then_fail(<<1, 2>>) : first clause reads A=1, then requires the
%%   next 3 bits == 2#111; 2's top 3 bits are 2#000, so it fails AFTER
%%   advancing 8 bits. The fall-through must report byte_size 2, not 1.
partial_then_fail(<<_A:8, 2#111:3, _/bitstring>>) -> first;
partial_then_fail(B) when is_binary(B) -> {fallthrough, byte_size(B)}.

%% Successful sub-byte matches must stay correct (no over-restore regression).
success(<<2#001:3, Rest/bitstring>>) -> {ok, bit_size(Rest)};
success(B) when is_binary(B) -> {other, byte_size(B)}.

%% Two-clause dispatch where the failing clause has a fixed-size body that
%% leaves the offset partway, and the surviving clause inspects byte_size.
two_clause_size(<<2#001:3, _:13>>) -> exact16;
two_clause_size(B) when is_binary(B) -> {rest, byte_size(B)}.
