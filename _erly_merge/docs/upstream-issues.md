# Upstream issues

Findings worth filing against upstream projects (OTP, rebar3, etc.)
surfaced while building erly. An entry stays here even after the
upstream issue is filed (with the link) so we keep an audit trail;
entries are pruned only when the underlying issue is fixed *and*
the fix has shipped in a release we support.

Each entry: title, project / module, found while, status, body.
Status is `noted` (not yet filed), `filed: <url>` (open upstream),
or `fixed: <release>` (merged + shipped).

Recording an entry here does **not** file it. New entries land at
`noted`, and an agent's job is to record the candidate -- not to
open an issue with the upstream project. Advancing an entry from
`noted` to `filed: <url>` (i.e. actually filing) is a maintainer
action, never an autonomous agent one.

---

## OTP `pg`: `which_groups` non-empty-groups invariant is local-only

- **Project / module:** `erlang/otp`, `lib/kernel/src/pg.erl`
- **Found while:** building `erly-pg`.
- **Status:** noted
- **Body:**

  The canonical OTP reference for `pg:which_groups/0,1` says the
  function "returns a list of all known groups." The module-level
  documentation also documents "non-existing group is considered
  empty (containing no processes)" and that groups "are
  automatically created when any process joins, and are removed
  when all processes leave the group."

  The local-node update path enforces this invariant: when a
  local process leaves a group and the membership drops to
  empty, `pg.erl` lines 478-479 do `ets:delete(Scope, Group)`.

  The non-local update path (when a remote node's update arrives
  via the data-publisher exchange) does **not** perform the
  symmetric empty check. `pg.erl` lines 518-526 unconditionally
  `ets:insert(Scope, {Group, Add ++ (All -- Remove), Local})`
  for the existing-row case, and `{Group, Add, []}` for the
  new-row case. If a remote node removes its last member of a
  group it owned exclusively, the local ETS table can transiently
  carry `{Group, [], LocalPids}` (or `{Group, [], []}`) until the
  next local-side update clears it. `which_groups` then returns
  that group with empty membership.

  Either the documentation should caveat that the non-empty
  guarantee is local-update-only and that multi-node clusters
  may transiently expose empty rows, or the non-local branch
  should perform the same empty check the local branch does.

---

## EPMD `verify_utf8` counts the tag byte in `PORT2_REQ`, giving an effective name cap of 254 chars instead of 255

- **Project / module:** `erlang/otp`, `erts/epmd/src/epmd_srv.c`
- **Found while:** building `erly-epmd` encode validation.
- **Status:** noted
- **Body:**

  The `ALIVE2_REQ` handler (`epmd_srv.c` around line 1378) passes the
  exact `namelen` to `verify_utf8`. The resulting `nsz = namelen` is
  checked against `255 < nsz`, so the effective cap is 255 chars as
  documented.

  The `PORT2_REQ` handler does `name = &buf[1]` (advances the pointer
  past the tag byte), but then calls `verify_utf8(name, bsize, 0)`
  passing `bsize`, which is the full frame body size and still includes
  the tag byte. Inside `verify_utf8` the byte count starts from zero and
  increments while scanning the UTF-8 sequence; the surplus byte causes
  it to return `nsz = namelen + 1`. The same `255 < nsz` guard then
  fires when the name is exactly 255 chars, so the effective cap for
  `PORT_PLEASE2_REQ` is 254, not 255.

  The asymmetry between the two handlers is unintentional -- both are
  documented as accepting names up to `MAXSYMLEN` chars, and there is no
  reason a name accepted by `ALIVE2_REQ` should be rejected by
  `PORT_PLEASE2_REQ`. The fix would be to pass `bsize - 1` (or
  equivalently `namelen`) to `verify_utf8` in the `PORT2_REQ` handler,
  matching the `ALIVE2_REQ` call.

  Tool builders querying epmd for a 255-char node name will receive no
  `PORT2_RESP`; the connection closes silently. The error is not
  distinguishable at the protocol level from "node not registered."

  **Recommended upstream patch:** change `verify_utf8(name, bsize, 0)`
  in the `PORT2_REQ` handler to `verify_utf8(name, bsize - 1, 0)` (or
  use `namelen` directly, as the `ALIVE2_REQ` path does).

---

## OTP `'receive'` trace: timeout-path event indistinguishable from real `timeout` consumption

- **Project / module:** `erlang/otp`, ERTS trace machinery
  (`erts/emulator/beam/emu/msg_instrs.tab`,
  `erts/emulator/beam/jit/beam_jit_common.cpp`,
  `erts/emulator/beam/erl_trace.c`)
- **Found while:** investigating a false-negative report from the
  a downstream `erly-trace-engine` Msg011 heuristic
  (send-to-receive-ratio detector).
- **Status:** noted (documentation gap candidate, not a bug)
- **Body:**

  When a process executes `receive ... after N -> ... end` and the
  timeout branch fires (no message consumed from the mailbox), ERTS
  emits a `{trace, Pid, 'receive', timeout}` event on the receive
  trace flag. The emission is the explicit
  `trace_receive(c_p, am_clock_service, am_timeout)` call at
  `msg_instrs.tab:276` (and the JIT analogue at
  `beam_jit_common.cpp:1244`).

  The trace event is **structurally identical** to a real
  consumption of the literal atom `timeout`: e.g. `Pid ! timeout`
  followed by `receive timeout -> ... end` in the receiving process
  produces the same `{trace, Pid, 'receive', timeout}` event tuple.
  Verified empirically on OTP 28.3 with two test programs (one
  exercising five timeout-path variants, one comparing the
  real-`timeout`-atom case against the after-N case): the events
  are byte-for-byte identical except for the timestamp.

  The `from` argument (`am_clock_service` for the timeout path; the
  sending pid for a real send) is *not* surfaced in the standard
  event tuple per `erl_trace.c::trace_receive` lines 850-868 (which
  documents the emitted shapes as `{trace, Pid, receive, Msg}` or
  `{trace, Pid, receive, Msg, PamResult}`). The `from` is available
  to match specs via `c_from`, so a match spec conditioning on
  `c_from == clock_service` could classify these events distinctly
  -- but only if the consumer installs such a match spec at trace
  setup.

  Code path is stable: the explicit timeout-path trace emission has
  shipped since OTP 21.0 and is present through OTP 29.0.1. Not a
  regression in OTP 28; a long-standing behaviour.

  The `erlang:trace/3` documentation describes the `'receive'` flag
  as "trace messages received by the process," which arguably should
  not include the after-N timeout path (no message is received from
  the mailbox there). The doc could clarify by either (a) excluding
  the timeout path from the description's scope, (b) explicitly
  noting that the timeout path also emits `'receive'` events with
  the literal atom `timeout` as message, or (c) recommending the
  match-spec-based disambiguation.

  **Recommended upstream patch:** documentation clarification on
  the `erlang:trace/3` page covering the `'receive'` flag. No
  behaviour change requested. Low risk; high clarity benefit for
  tool builders consuming trace events.

  **Status update (absorbed in foundation):** erly now handles the
  disambiguation at the foundation tier. `erly-trace-events`
  surfaces a typed `ReceiveMessage` enum with three variants:
  `Consumed(Term)`, `TimeoutBranch`, and `UndiscriminatedTimeoutAtom`.
  `erly-trace-blocking` installs an `erlang:trace_pattern('receive',
  [{['$1','_','_'],[],[{message,'$1'}]}], [])` match spec whenever a
  recipe enables the `'receive'` flag; the spec binds the trace-arg
  Node and emits it as the 5th element of receive trace events. The
  decoder classifies any event with `Node == atom("clock_service")
  AND Msg == atom("timeout")` as the after-N timeout-branch case
  (100% precise -- the AND-Msg condition rules out the only other
  `am_clock_service` source path, time_offset monitors at
  `erts_emulator/beam/erl_proc_sig_queue.c:2497` which emit
  `{'CHANGE', Ref, time_offset, ..., NewOffset}` messages, never
  the bare atom `timeout`).

  Traces captured *without* erly-trace-blocking's match-spec setup
  (external tools using `dbg`, `recon`, or hand-rolled
  `erlang:trace/3` calls) carry the 4-element wire shape and
  remain ambiguous when `Msg == atom("timeout")`. The typed
  `UndiscriminatedTimeoutAtom` variant makes this explicit;
  consumers apply policy.

  The OTP-side doc patch is still worth filing as a clarification
  -- this is "the erly foundation absorbs the footgun for
  consumers using our tracing path, but the underlying contract
  remains ambiguous for everyone else."

  **Reproduction:** the verification test programs are not
  committed (ephemeral artifacts under `/tmp/otp-trace-test/`).
  Trivial to reconstruct: install the bind-Node match spec and
  emit Node as PAM; after-N timeout shows `Node == clock_service`,
  all other receives show the real node atom. See
  `crates/erly-trace-events/tests/unit_tests.rs` for the typed
  decoder coverage that codifies the discriminator.

---

## Dialyzer `erl_bif_types`: `erlang:rem/2` claims `non_neg_integer()` return

- **Project / module:** `erlang/otp`, `lib/dialyzer/src/erl_bif_types.erl`
- **Found while:** building an arg-aware BIF refinement table
  on top of `erly-types`'s ctx-threaded lattice.
- **Status:** noted
- **Body:**

  Dialyzer's `erl_bif_types:type(erlang, rem, 2, ...)` classifies the
  return as `non_neg_integer()` regardless of operand types. This is
  wrong for negative dividends:

  ```
  1> -7 rem 3.
  -1
  ```

  The Erlang reference for `Operator: Integer1 rem Integer2` says
  "Integer remainder of `Integer1` divided by `Integer2`. The sign
  of the result is the same as the sign of `Integer1`." So the
  correct lattice classification is `integer()`, not
  `non_neg_integer()`.

  A prior-art hand-written override mirrored the dialyzer entry
  and inherited the bug. The `erly-types-stdlib` arg-aware table
  fixed this to `integer()`.

  This is dialyzer's bug, not OTP runtime's. Worth filing against
  the erl_bif_types module when there's an opportunity; the fix is
  one-line. The correctness improvement is independent of
  the upstream fix landing -- it just stops mirroring the buggy
  classification.

---

## OTP `erlang:process_info/2` type spec omits `time_offset` monitor tag

- **Project / module:** `erlang/otp`, `erts/preloaded/src/erlang.erl`
- **Found while:** building `erly-process-info`.
- **Status:** noted
- **Body:**

  The type spec for the `monitors` key in `erlang:process_info/2`
  (at `erlang.erl:8420-8422`) declares the monitor tag as
  `process | port`:

  ```erlang
  {monitors,
   [{process | port, Pid | {RegName, Node :: node()}}]}
  ```

  The runtime implementation in `erl_bif_info.c:1830-1838` also
  emits a third tag, `time_offset`, for processes that hold a
  `time_offset` monitor (created via
  `erlang:monitor(time_offset, clock_service)`):

  ```c
  case ERTS_MON_TYPE_TIME_OFFSET:
      m_type = am_time_offset;
      break;
  ```

  Line 1847: `t = TUPLE2(hp, m_type, pid)` produces
  `{time_offset, clock_service}` where `clock_service` is an atom.

  The spec should include `time_offset` in the tag union. The
  current spec causes Dialyzer to consider `time_offset` an
  impossible tag in code that pattern-matches on the `monitors`
  proplist value.

## OTP `inet_tls_dist:check_ip/1` uses `sockname` twice (should be `peername`)

In `lib/ssl/src/inet_tls_dist.erl::check_ip/1` (lines 717-728 at
the inspected revision), the function calls `inet:sockname(Socket)`
twice -- once intending the local IP and once intending the peer
IP. Both calls return the server's local address, so the
`mask(IP, Netmask) =:= mask(PeerIP, Netmask)` comparison is always
true. The second call should be `inet:peername(Socket)`. The
effect is that `check_ip = true` provides no actual subnet
filtering on the acceptor side; any peer can connect regardless of
subnet.

Verified at the inspected OTP revision; likely present across all
supported OTP versions. `erly-erldist-tls-blocking` implements
`check_ip` correctly (uses `peer_addr.ip()` from
`TcpListener::accept`), so the crate is not affected; this is a
report to file upstream.

## OTP `erl_internal:guard_bif/2` lists a phantom `is_integer/3`

`lib/stdlib/src/erl_internal.erl` (line 89 at the inspected revision)
contains `guard_bif(is_integer, 3) -> true;`. There is no `is_integer/3`
BIF -- `is_integer` exists only at arity 1 (a type test). The arity-3
entry reads like a long-standing typo (a sibling such as `is_record/3`
was likely intended). It is effectively harmless: no real call site
produces `is_integer/3`, and classifying such a call as a guard test
only affects guard-test detection, never runtime behaviour.

Surfaced while porting `erl_lint:is_guard_test/1` for
`erly-erl-rewrite`'s `guard.rs`, which mirrors the table faithfully and
therefore carries the same phantom entry (documented inward in
`docs/upstream-footguns.md`). A one-line OTP fix would remove or correct
the entry; we keep ours byte-faithful until upstream changes it.

## OTP `f32_to_f16`: overflow-edge off-by-one encodes large finite floats as f16 NaN instead of Inf

- **Project / module:** `erlang/otp`,
  `erts/emulator/beam/erl_bits.c` (`f32_to_f16`)
- **Found while:** a parity audit of `erly-erl-term`'s
  `<<V:16/float>>` (binary16) encoding against live OTP.
- **Status:** noted
- **Body:**

  OTP encodes a 16-bit float binary segment via the
  `FP16_FROM_FP64` macro, which is selected at **compile time**
  (`erl_bits.c:44-52`): when the toolchain's `_Float16` is
  usable (`FLOAT16_IS_CONVERTIBLE`, configure-detected at
  `configure.ac:2076`) it is a native `(_Float16) x` cast;
  otherwise it falls back to the software `f32_to_f16(float)`
  helper. Both the interpreter and *both* BeamAsm JIT backends
  route bit-syntax float puts through the same C helper
  (`erts_bs_put_float`, called at `jit/x86/instr_bs.cpp:2268`
  and `jit/arm/instr_bs.cpp:2104`), so this is a build-level
  divergence between toolchains, **not** an interpreter-vs-JIT
  one within a single build.

  The software `f32_to_f16` has an off-by-one at the overflow
  edge. After rebiasing the exponent to f16, the guard is
  `else if (exp > 0x1f)` (`erl_bits.c:465`); it should be
  `>= 0x1f`. A finite f32 whose rebiased exponent is *exactly*
  `0x1f` (true exponent 16, i.e. any value in
  `[65536, 131072)`) fails the `> 0x1f` test and falls into the
  **normal-number** path, which writes the all-ones exponent
  field (`0x1f << 10`) together with a nonzero mantissa -- an
  f16 **NaN** bit pattern. f16's largest finite is 65504, so
  every such value should overflow to `+Inf` instead. Only an
  exact power of two in that range (`65536`, mantissa zero)
  accidentally lands on `Inf`; `<<100000:16/float>>` is the
  representative failure, emitting a NaN pattern.

  A build with native `_Float16` support (the common case on
  modern x86-64/aarch64 toolchains) uses the hardware cast and
  is correct; a build without it silently produces NaN for
  these values. Two OTP builds can therefore disagree
  byte-for-byte on the same `<<V:16/float>>` expression.

  Verified by reading the source and empirically against a live
  `erl` (native-`_Float16` build) across a 58-value boundary +
  random sweep. `erly-erl-term` matches the correct IEEE 754
  round-to-nearest-ties-to-even result (finite at/above ~65520
  -> `Inf`), i.e. the native-cast behaviour, so the crate is
  not affected.

  **Recommended upstream patch:** change the overflow guard in
  `f32_to_f16` from `exp > 0x1f` to `exp >= 0x1f` (both the
  outer test at `erl_bits.c:465` and the post-rounding
  mantissa-carry test at `erl_bits.c:482`). One-line fix on the
  software-fallback path; the native path is already correct.

## OTP `erlang:process_info/2` type spec omits the `last_calls` pseudo-op atoms

- **Project / module:** `erlang/otp`,
  `erts/preloaded/src/erlang.erl`
- **Found while:** building `erly-process-info`'s `last_calls`
  decoder. (Sibling of the `time_offset` monitor-tag spec gap
  above; same "runtime emits a shape the spec forbids" pattern.)
- **Status:** noted
- **Body:**

  The type spec for `process_info(Pid, last_calls)`
  (`erlang.erl:8412`) declares the value as:

  ```erlang
  {last_calls, false | (Calls :: [mfa()])}
  ```

  i.e. every list element is an `mfa()` 3-tuple. The runtime,
  however, also emits three **bare atoms**. The saved-call
  buffer walk in `erl_bif_info.c:2216-2226` switches on each
  entry: the sentinels `&exp_send` / `&exp_receive` /
  `&exp_timeout` produce the atoms `send` / `receive` /
  `timeout` respectively (`:2217`, `:2219`, `:2221`), and only
  the default branch produces the `{Module, Function, Arity}`
  tuple (`:2222-2226`). Any process with call saving enabled
  (`process_flag(save_calls, N)`) that has done a send, a
  receive, or hit a receive timeout since the flag was set
  yields a `last_calls` list that mixes those bare atoms with
  the MFA tuples.

  A consumer that decodes the list expecting only 3-tuples (as
  the spec licenses) fails on the whole reply the first time a
  pseudo-op atom appears. `erly-process-info` models each
  element as a union (`LastCall::{Mfa, Send, Receive, Timeout}`)
  and matches the bare atom before falling through to the MFA
  decode.

  The spec should widen `[mfa()]` to admit the three atoms, e.g.
  `[mfa() | send | 'receive' | timeout]`. Documentation-level
  fix; no behaviour change.

---

## `ei_format`: a float's exponent is folded into the value but left for the next term to rescan

- **Project / module:** `erlang/otp`,
  `lib/erl_interface/src/misc/ei_format.c`
- **Found while:** building `erly-ei-term` (the `erl_call -a` term
  dialect).
- **Status:** noted
- **Body:**

  `pdigit` (`ei_format.c:161-189`) scans an optional sign, digits,
  and at most one `.`, and stops at `e`. It then computes the value
  with `sscanf(start, "%lf", &d)` reading from the mantissa start
  over the whole remaining input. `sscanf` with `%lf` consumes a
  trailing exponent, so the value is correct -- but the call passes
  no `%n`, and `pdigit` never advances `*fmt` past the exponent it
  just consumed. The value and the cursor disagree about how much
  input the number occupied.

  At top level this is invisible in practice: `ei_x_format_wo_ver`
  returns after one term and `erl_call` ignores trailing bytes, so
  `"1.0e5"` encodes `100000.0` and the leftover `"e5"` is simply
  dropped.

  Inside a collection it is not invisible. `plist` and `ptuple`
  resume scanning at the cursor, so the exponent digits become a
  sibling element. `ei_x_format_wo_ver(&x, "[1.0e5,2]")` produces a
  `LIST_EXT` of **three** elements -- `100000.0`, `5`, `2` -- and
  `"[1.0e-5,2]"` produces `1.0e-5`, `-5`, `2`. The caller wrote two
  elements and gets three, with no error and no diagnostic. The
  fabricated element is a plausible-looking integer, so it is
  unlikely to be caught downstream.

  A minimal fix would be to have `pdigit` measure what `sscanf`
  consumed (`%n`, or a `strtod` with an end pointer) and advance the
  cursor to match.

---

## `ei_format`: the term scanner recurses per nesting level with no depth guard

- **Project / module:** `erlang/otp`,
  `lib/erl_interface/src/misc/ei_format.c`
- **Found while:** building `erly-ei-term`; the faithful Rust
  transcription inherited the same stack-overflow shape.
- **Status:** noted
- **Body:**

  `eiformat` (`ei_format.c:57`), `pformat` (`:60`), `plist` (`:61`),
  `ptuple` (`:62`), and `pmap` (`:67`) are mutually recursive, and
  none of them tracks nesting depth. `eiformat` dispatches to `plist`
  at `:85`, `ptuple` at `:95`, and `pmap` at `:113`; each of those
  calls back into `eiformat` (`:327`, `:374`, `:410`, `:421`) with
  work still to do after the call returns, so the nesting recursion
  is not in tail position and cannot be flattened by the compiler.

  Nesting depth is therefore bounded only by the C stack. A term
  string consisting of nothing but opening brackets -- for instance
  40 000 `{` characters -- exhausts it, and the process dies with no
  opportunity for the caller to recover. `ei_x_format` and
  `ei_x_format_wo_ver` are public API with an `int` error return, so
  a caller has every reason to expect a `-1` rather than a crash.

  This matters because `ei_format` is the parser behind
  `erl_call -a 'Mod Fun Args'`, so the input can arrive from a shell
  argument, a script, or anything else outside the program that links
  `libei`.

  The natural fix is the shape the BEAM's own term decoder already
  uses: `erts/emulator/beam/external.c`'s `dec_term` is iterative
  over a `WSTACK` and has no depth ceiling. A fixed depth limit would
  be the wrong fix here -- it would reject terms the rest of OTP
  accepts.

---

## Gleam `gleam-core` 1.16.0 does not compile against `ecow` 0.3, which its own `ecow = "0"` requirement allows

- **Project / module:** `gleam-lang/gleam`, `compiler-core`
- **Found while:** wiring `gleam-core` in as the differential
  oracle for `erly-gleam-cache` after Gleam 1.16.0 moved the
  module-cache format from Cap'n Proto to `bincode` + `serde`.
- **Status:** noted
- **Body:**

  `compiler-core/Cargo.toml` declares `ecow = { workspace = true,
  features = ["serde"] }` against a workspace requirement of
  `ecow = "0"`. Cargo reads `"0"` as `^0`, which admits both the
  0.2 and 0.3 compatibility ranges, and the checked-in
  `Cargo.lock` resolves 0.2.6.

  Any consumer that depends on `gleam-core` without that lockfile
  -- a git dependency, or a fresh `cargo build` in a tree whose
  lock is regenerated -- resolves `ecow` 0.3.0 and fails to
  compile with six `E0282` / `E0283` type-annotation errors. The
  first is `compiler-core/src/javascript/expression.rs:202`:

  ```rust
  if function_name.as_ref() == name {
  ```

  `ecow` 0.3 added `PartialEq<EcoString>` impls for `str`, `&str`,
  and `String`, so the target type of `as_ref()` is no longer
  inferable.

  This is a genuine defect rather than a surprising-but-correct
  behaviour: the declared requirement admits a version the crate
  does not build against, and the published `Cargo.lock` is the
  only thing hiding it. `gleam-core` is not published to
  crates.io, so the lockfile is always present for the compiler's
  own build -- which is presumably why it has gone unnoticed.

  Either the requirement should be tightened to `ecow = "0.2"`, or
  the ambiguous comparisons should be annotated. erly works around
  it by pinning `ecow` to 0.2.6 in the workspace lockfile; see
  `docs/crates/erly-gleam-cache.md`.

---

## Gleam emits an unescaped `-module` attribute, so a module named after an Erlang reserved word generates uncompilable Erlang

- **Project / module:** `gleam-lang/gleam`, `compiler-core`
- **Found while:** building the `gen-gleam-module-oracle`
  differential for `erly-symbols`' Gleam module-name mangling.
- **Status:** noted
- **Body:**

  Gleam derives a module's Erlang name with
  `module_erlang_name/1` (`compiler-core/src/build.rs:414`), which
  is `gleam_name.replace("/", "@")` and nothing else. The Erlang
  code generator writes the module attribute straight from it:
  `module_document/3` builds `"-module(" ++ module.erlang_name()
  ++ ")."` at `compiler-core/src/erlang.rs:162-165`, where
  `erlang_name` is `Module::erlang_name`
  (`compiler-core/src/ast.rs:67`).

  That path never reaches `escape_atom_string/1`
  (`compiler-core/src/erlang.rs:668`), which every *other* atom in
  the generated source goes through and which quotes anything in
  `is_erlang_reserved_word/1`
  (`compiler-core/src/erlang.rs:3154`). Remote calls do escape --
  `module_fn_with_arguments/4`
  (`compiler-core/src/erlang.rs:2136`) wraps the same string in
  `atom_string` -- so the two sites disagree.

  A Gleam module whose name is a single segment that happens to be
  an Erlang reserved word therefore compiles to Erlang that erlc
  refuses. `src/div.gleam` in a project produces:

  ```erlang
  -module(div).
  ```

  and `gleam build` fails with

  ```text
  div.erl:1:9: syntax error before: 'div'
  div.erl:4:2: no module definition
  ```

  Reproduced on Gleam 1.16.0 / OTP 29 with `div`, `after`,
  `receive`, `cond`, `rem`, `band`, and `query`. None of these is a
  Gleam keyword, so `validate_module_name/1`
  (`compiler-core/src/analyse.rs:1741`) -- which rejects *Gleam*
  keyword segments -- lets them through, and
  `is_gleam_path/2` (`compiler-core/src/build/package_loader.rs:1780`)
  accepts the file name. Multi-segment names are unaffected:
  `helper/div` mangles to `helper@div`, which is not a reserved
  word.

  This is a genuine defect rather than surprising-but-correct
  behaviour: the compiler accepts the module, reports no
  diagnostic against it, and emits source that cannot be
  assembled. The fix is presumably to route the module attribute
  through `escape_atom_string` as the call sites already do, or to
  reject the name during analysis with a diagnostic pointing at
  the collision.

  erly is unaffected -- `ModuleRef::write_erlang_atom_form` quotes
  on the joined atom, so it renders `'div'` -- but the shape
  cannot be carried in the `gen-gleam-module-oracle` corpus,
  because no such Gleam project builds. See
  `docs/crates/erly-symbols.md`.

---

## Gleam `hexpm`: the version lexer tokenises `or` and `and` inside identifiers, so `1.0.0-orange` fails to parse

- **Project / module:** `gleam-lang/gleam`, `hexpm` (vendored in
  the Gleam repo), `hexpm/src/version/lexer.rs`
- **Found while:** writing `erly-gleam-cache`'s wire-compatible
  `Version` parser against hexpm's grammar.
- **Status:** noted
- **Body:**

  `Lexer::next` (`hexpm/src/version/lexer.rs:209-258`) tries a
  two-character lookahead *before* it reaches the branch that
  scans an identifier component. Among the two-character forms it
  recognises are the requirement connectives:

  ```rust
  ('o', 'r') => Some(Or),
  ('a', 'n') => {
      self.step_n(2);
      return Some(self.and(start));
  }
  ```

  Nothing anchors either pair to a token boundary. Any `or` or
  `an` anywhere in the input is consumed as a connective, so a
  pre-release identifier that merely starts with one is
  mis-tokenised. `hexpm::Version::parse("1.0.0-orange")` returns
  `UnexpectedToken("or")` rather than a version with the
  pre-release identifier `orange`.

  Semver's grammar admits any dot-separated alphanumeric-and-
  hyphen identifier in the pre-release, and Hex's own version
  documentation says the same, so this rejects strings the format
  allows -- and, because the same lexer serves both `Version` and
  `Range`, it rejects them in dependency requirements too. Any
  package whose pre-release or build-metadata identifier starts
  with `or` or `an` (`-orange`, `-android`, `-analysis`,
  `-orion`) is unusable from Gleam.

  The fix is for the connective branch to require a token
  boundary -- scan the identifier first and match the completed
  word, or check that the character after the pair is not a
  component character.

  `erly-gleam-cache` deliberately does *not* replicate this.
  Replicating it would reject strings semver allows, which is the
  opposite of the wire-compatibility the crate is after; the
  divergence is written down in
  `crates/erly-gleam-cache/src/version.rs` (module docs, "Two
  deliberate divergences") and in
  `docs/crates/erly-gleam-cache.md`.

---

## OTP `erl_scan`: `?NAMECHAR`'s Latin-1 half is unreachable, so `1ß` scans while `1a` is an error

- **Project / module:** `erlang/otp`,
  `lib/stdlib/src/erl_scan.erl`
- **Found while:** matching `erly-erl-term`'s number-literal
  termination rule to `erl_scan`.
- **Status:** noted
- **Body:**

  `?NAMECHAR` (`erl_scan.erl:454-462`) decides where a number
  literal is allowed to end -- `scan_number`, `scan_based_num`,
  `scan_fraction` and `scan_based_fraction` each refuse a literal
  that runs straight into one. The macro reads as a union of the
  ASCII name characters and the Latin-1 letters:

  ```erlang
  -define(NAMECHAR(C),
          (is_integer(C) andalso
           (C >= $a andalso C =< $z orelse
            C >= $A andalso C =< $Z orelse
            C =:= $_ orelse
            C >= $0 andalso C =< $9 orelse
            C =:= $@ orelse
            C >= $ß andalso C =< $ÿ andalso C =/= $÷ andalso
            C >= $À andalso C =< $Þ andalso C =/= $×))).
  ```

  The last two lines are one `andalso` chain, not two
  `orelse`-joined ranges. Satisfying it requires `C >= 223`
  *and* `C =< 222`, so no character does, and the Latin-1 half of
  the macro is dead code. The two ranges are also the wrong way
  round for a reader scanning quickly: `$ß`..`$ÿ` is the
  lowercase block and `$À`..`$Þ` the uppercase one, and the
  exclusions (`$÷`, `$×`) belong to the range each is written
  next to.

  The observable effect is that number termination is ASCII-only
  while atom and variable continuation is not. `1a` is
  `{illegal,integer}`, but `1ß` scans as the integer `1` followed
  by the atom `ß` -- even though `aß` is a single atom, so `ß` is
  a name character everywhere else in the scanner. Verified
  against OTP 29.0.1.

  Whether the intended reading (Latin-1 letters terminate a
  number too) can now be restored is a compatibility question for
  OTP: `1ß` currently scans, and making it an error would reject
  source that compiles today. At minimum the macro should say
  which behaviour is intended rather than leaving a guard that
  cannot fire.

  `erly-erl-term` matches the behaviour, not the apparent intent:
  `is_name_char` (`crates/erly-erl-term/src/tokenize.rs`) is
  ASCII-only, with the reasoning recorded at the definition.

---

## OTP `msacc`: `msacc_state()` declares `gc_fullsweep`, but the emulator emits `gc_full`

- **Project / module:** `erlang/otp`,
  `lib/runtime_tools/src/msacc.erl` and
  `erts/emulator/beam/erl_msacc.h`
- **Found while:** building `erly-msacc`'s state decoder.
- **Status:** noted
- **Body:**

  `msacc.erl:141-143` declares

  ```erlang
  -type msacc_state() :: alloc | aux | bif | busy_wait | check_io |
                         emulator | ets | gc | gc_fullsweep | nif |
                         other | port | send | sleep | timers.
  ```

  The emulator's atom table has no `gc_fullsweep`. The
  corresponding entry in `erts_msacc_states[]`
  (`erts/emulator/beam/erl_msacc.h:119`, in the 15-entry static
  table beginning at line 110) is `"gc_full"`, and that is the atom
  that reaches a caller of
  `erlang:statistics(microstate_accounting)`. Every other name in
  the spec matches the table exactly; this is the only one that
  does not.

  So `gc_fullsweep` is a declared type member that no runtime value
  can ever satisfy, and `gc_full` -- a value the runtime does
  produce -- is outside the declared type. Dialyzer-visible in both
  directions.

  The fix is presumably to rename the spec member to `gc_full`,
  since the emulator's atom is what crosses the boundary and
  renaming that would be a breaking change for every existing
  consumer.

  erly decodes the wire atom and is unaffected:
  `crates/erly-msacc/src/parse.rs:209-210` maps `"gc_full"` onto
  `MsaccState::GcFullsweep` with the divergence recorded in a
  comment.

---

## OTP `msacc`: `msacc:stats(type, Stats)` returns maps that violate its own declared return type

- **Project / module:** `erlang/otp`,
  `lib/runtime_tools/src/msacc.erl`
- **Found while:** building `erly-msacc`'s thread-map decoder.
- **Status:** noted
- **Body:**

  `msacc_data_thread()` (lines 100-102) and `msacc_stats_thread()`
  (lines 111-115) both declare `id` as a **required** key --
  `id := msacc_id()`, with `:=` rather than `=>`, so a map lacking
  it does not match the type.

  `msacc:stats(type, Stats)` (lines 361-362) folds threads by type
  through `merge_threads/2`, and both of that function's
  accumulate-new-type branches strip the key:
  `maps:remove(id, M0#{ threads => 1 })` at line 443 for the
  `msacc_stats` shape, and `maps:remove(id, M0)` at line 469 for
  the `msacc_data` shape. Stripping it is the right behaviour --
  the fold merges N threads of one type into one map, and no single
  `id` describes the result -- but the return type says otherwise.

  `stats/2`'s own spec is written in terms of `msacc_data()` /
  `msacc_stats()`, i.e. lists of those thread maps, so an ordinary
  documented call returns a value its declared return type rejects.
  The module's own examples use this call: line 245 shows
  `msacc:print(msacc:stats(type, msacc:stats(runtime,
  msacc:stats())))`.

  Either `id` should be optional (`id => msacc_id()`) in the two
  thread-map types, or `stats/2` needs a distinct return type for
  the `type` fold.

  This is not merely cosmetic for a consumer outside Erlang. erly
  models `id` as `Option<u32>`
  (`crates/erly-msacc/src/types.rs:58`) precisely because the key
  is absent on this path, and `erly-msacc`'s decoder rejects
  unknown thread-map keys (`crates/erly-msacc/src/parse.rs:93`) on
  the strength of the key set being closed and stable -- which it
  is, but as measured against what the runtime emits, not against
  what the spec declares.
