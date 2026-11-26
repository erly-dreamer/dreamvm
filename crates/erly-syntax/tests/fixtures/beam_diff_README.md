# erly-beam-diff fixtures

Real `.beam` files used by `tests/suite/beam_diff_realfixture.rs`. The
committed bytes were compiled with OTP 28 (each file's `CInf` chunk
records compiler version 9.0.4). The `mise.toml`-pinned OTP toolchain
is the regeneration target, not the producer of these captures.

## Pairs

- `diff_alpha_v1.beam` and `diff_alpha_v1_again.beam` -- the no-change
  pair. Two consecutive `erlc +debug_info` compiles of an identical
  source. Byte-identical at the IFF level; `diff_modules` against this
  pair must produce an empty diff.
- `diff_alpha_v1.beam` versus `diff_alpha_v2.beam` -- the
  intentional-surface-deltas pair. Same module name; v2 source adds an
  export (`insert/2`), adds a behaviour (`supervisor`), reorders the
  `point` record fields (`{x, y}` -> `{y, x}`), adds a callback
  (`teardown/0`), and bumps `-vsn` from `1` to `2`.

## v0.1 deferral: OTP-version-bump pair

The scope doc's "same module compiled across two OTP minor versions"
fixture is deferred. v0.1 ships with OTP 29 only on the pinned
toolchain; introducing a second OTP version into the fixture corpus
needs either a second `mise` channel or a hand-curated `compile_info`
rewrite. Recorded in the crate's open questions and tracked in
the project backlog under "Multi-toolchain fixture
regeneration".

## Source

The `diff_alpha.erl` source used to produce these fixtures is
intentionally *not* committed. Fixtures are the contract; the source
below is the manual regeneration recipe. Compile with the
`mise.toml`-pinned toolchain:

```erlang
-module(diff_alpha).
-behaviour(gen_server).

-export([start/0, lookup/1]).

-record(point, {x, y}).

-callback handle_event(term()) -> ok.

-vsn(1).

start() -> ok.
lookup(Key) -> {ok, Key}.

init(_) -> {ok, #point{x=0, y=0}}.
handle_call(_, _, S) -> {reply, ok, S}.
handle_cast(_, S) -> {noreply, S}.
```

Compile this source twice with `erlc +debug_info diff_alpha.erl`; the
two output files become `diff_alpha_v1.beam` and
`diff_alpha_v1_again.beam`. Then edit the source to:

```erlang
-module(diff_alpha).
-behaviour(gen_server).
-behaviour(supervisor).

-export([start/0, lookup/1, insert/2]).

-record(point, {y, x}).

-callback handle_event(term()) -> ok.
-callback teardown() -> ok.

-vsn(2).

start() -> ok.
lookup(Key) -> {ok, Key}.
insert(K, V) -> {ok, K, V}.

init(_) -> {ok, #point{x=0, y=0}}.
handle_call(_, _, S) -> {reply, ok, S}.
handle_cast(_, S) -> {noreply, S}.
```

Compile once more; the output is `diff_alpha_v2.beam`.
