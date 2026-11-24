%% Fixture for bs_match tail sizes that outrun a machine word.
%%
%% The compact-term u tag is arbitrary precision, and a bs_match command-list
%% size is copied from the source pattern. A tail of 2^64 bits therefore
%% compiles to {ensure_exactly, 18446744073709551624}, an operand needing nine
%% value bytes.
%%
%% C BEAM loads this module. beam_file.c retags the out-of-word operand TAG_o,
%% and ops.tab rewrites bs_test_tail2 with TAG_o to the fail jump. The clause
%% simply never matches. This is the huge_tail shape from OTP's
%% bs_match_tail_SUITE, reduced to integer input and output entry points for a
%% differential oracle.
-module(bs_match_huge_tail).
-export([
    hit_4097/1,
    miss_4097/1,
    miss_2pow31/1,
    miss_2pow63/1,
    miss_2pow64/1
]).

hit_4097(B) -> m_4097(id(<<B:8, 0:16#1001>>)).

miss_4097(B) -> m_4097(id(<<B:8, 0:10>>)).

miss_2pow31(B) -> m_2pow31(id(<<B:8, 0:100>>)).

miss_2pow63(B) -> m_2pow63(id(<<B:8, 0:100>>)).

miss_2pow64(B) -> m_2pow64(id(<<B:8, 0:200>>)).

m_4097(<<B:8, _:16#1001>>) -> B.

m_2pow31(<<B:8, _:16#8000_0000>>) -> B.

m_2pow63(<<B:8, _:16#8000_0000_0000_0000>>) -> B.

m_2pow64(<<B:8, _:16#1_0000_0000_0000_0000>>) -> B.

id(I) -> I.
