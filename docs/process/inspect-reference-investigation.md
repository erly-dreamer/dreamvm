# Inspect.Reference ArgumentError -- investigation brief

<!-- STATUS: RESOLVED -->
<!-- Production trigger (prim_tty cascade -> logger crash translator ->
     Inspect.Reference) closed by prim_tty intercept (referenced in doc as
     "07cae2d"). The ref_to_list format divergence (channel_no ordering) was
     fixed by commits "bif(#76): ref_to_list -- align with Elixir
     Inspect.Reference shape" and "bif: fix ref_to_list / pid_to_list /
     port_to_list to emit numeric channel_no". The latent codepoint-overflow
     for non-ASCII node names is a residual BEAM-compat item tracked in the
     backlog. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (production trigger + format divergence both closed)**

The production trigger was closed by the prim_tty cascade silence commit
(documented below as "07cae2d"). The underlying `ref_to_list` format
divergence (literal node name vs OTP's numeric channel_no, and ID ordering)
was subsequently fixed by commits "bif(#76): ref_to_list -- align with
Elixir Inspect.Reference shape" and "bif: fix ref_to_list / pid_to_list /
port_to_list to emit numeric channel_no". The remaining non-ASCII codepoint
overflow is a low-priority BEAM-compat residual in the backlog. No active
open work on this investigation.

---

**Date**: 2026-06-05  
**Status**: Production trigger eliminated by prim_tty fix; `ref_to_list` format divergence is v0.6-IN (no known incompatibilities goal); promote to a real backlog item.  
**Origin**: Backlog *Known issues (latent)*; task #129 (formerly #34 follow-on).

## Production trigger eliminated by 07cae2d

The original ArgumentError fired during daemon boot via this chain:

1. `standard_error_sup` starts, calls `standard_error:server/0`,
2. which calls `prim_tty:load/0`,
3. which calls `erlang:load_nif/2`,
4. which raised `error:undefined` (DREAM has no NIF runtime),
5. cascading into `gen_server:terminate` → supervisor crash report,
6. logger crash translator invoked,
7. translator tried `Inspect` on a `#Reference<...>`,
8. **`Inspect.Reference.inspect/2` raised ArgumentError**,
9. OTP's logger formatter caught the inspect failure + dropped the event.

Commit `07cae2d` (interp: silence prim_tty cascade) intercepts
`standard_error:start_link/0` → `ignore` at the dispatch layer. The
supervisor_bridge treats `ignore` as a normal shutdown; the cascade
never starts; **the logger crash translator path that invoked
`Inspect.Reference` is gone**.

Acceptance is 11/0 with no ArgumentError noise in the daemon log.

## Why `Inspect.Reference.inspect/2` could still raise

The investigation identified a real latent issue that would resurface
under different consumer paths.

### Source-level disagreement

OTP's `ref_to_list` (C, `erts/emulator/beam/erl_printf_term.c:498-506`)
emits:

```
#Ref<channel_no.id[n-1].id[n-2]...id[0]>
```

`channel_no` is a numeric identifier; IDs print in REVERSE order.

DREAM's `bif_ref_to_list_proc` (`crates/dreamvm-bif-erlang/src/process.rs:390-398`)
emits:

```
#Ref<NodeIdx.id[0].id[1]...id[n-1]>
```

`NodeIdx` is `0` for a local ref, otherwise the literal node name; IDs
print in FORWARD order. The forward-order is intentional per the inline
test (`process.rs:4076`) but diverges from OTP. The literal-node-name
choice is the load-bearing departure.

### Elixir's pattern match

`Inspect.Reference.inspect/2` (`~/github/elixir-lang/elixir/lib/elixir/lib/inspect.ex:657-661`):

```elixir
def inspect(ref, _opts) do
  [?#, ?R, ?e, ?f] ++ rest = :erlang.ref_to_list(ref)
  "#Reference" <> IO.iodata_to_binary(rest)
end
```

The `[?#, ?R, ?e, ?f] ++ rest` match peels off the `"#Ref"` prefix.
`IO.iodata_to_binary/1` then walks `rest` requiring every element to be
a byte (0-255).

### The codepoint-overflow latent

DREAM's `string_to_charlist` helper at
`crates/dreamvm-bif-erlang/src/stdlib.rs:2955-2962` builds the charlist
from `s.chars()` — each Unicode scalar becomes its codepoint:

```rust
for ch in s.chars().rev() {
    let codepoint = Term(Repr::Int(ch as i64));
    list = Term(Repr::Cons(Box::new((codepoint, list))));
}
```

If the node name contains any non-ASCII character, the codepoint exceeds
255 and `IO.iodata_to_binary` raises ArgumentError.

ASCII node names (the production case — `n1@127.0.0.1`, etc.) produce
codepoints all under 128, so the ArgumentError does NOT fire in
acceptance even though the format diverges from OTP.

## Recommended fix surface

Three options, ordered by BEAM-compat fidelity:

**Option A — adopt OTP's numeric channel format.** Compute a stable
channel number from the Ref (deterministic hash of node atom, or
canonical OTP encoding). Reverse the ID iteration order to match
OTP. Byte-compatible with Elixir's inspect pipeline. **Most
BEAM-faithful; required for full ref_to_list compatibility.**

**Option B — encode node names as UTF-8 bytes.** Replace the codepoint
list with `s.bytes()` so multi-byte chars produce sequential bytes ≤
255. Avoids the ArgumentError but keeps the literal-node-name shape;
still diverges from OTP format.

**Option C — validate node names ASCII-only at ref formatting time.**
Reject non-ASCII node names with `badarg`. Cheapest fix but rejects
otherwise-valid atoms.

## Test plan (when implementing the fix)

Differential test against OTP 28.3:

1. Create a Ref with `creation=0` and known IDs.
2. Call `erlang:ref_to_list/1` on OTP 28.3 and DREAM.
3. Assert byte-for-byte match.
4. Add a Ref-on-named-node case (registered node atom, non-`nonode@nohost`).
5. Add a non-ASCII-node-name case to pin the codepoint-overflow path.

## Why this stays open as a latent issue

The production trigger (logger crash translator → Inspect.Reference)
is closed by the prim_tty intercept. But:

- Any future user code that does `inspect(make_ref())` on a non-ASCII
  named-node Ref will hit the ArgumentError.
- The format divergence (literal node name vs OTP's channel number)
  may surface in tooling (Observer, IEx pretty-printing, log
  forwarders) that expects the canonical OTP shape.
- The fix surface is documented; promote to a real chunk when a
  consumer-path trigger reappears or when BEAM-compat coverage of
  `ref_to_list` becomes a real audit item.

## Source citations

- DREAM `bif_ref_to_list_proc`: `crates/dreamvm-bif-erlang/src/process.rs:351-399`
- DREAM `string_to_charlist`: `crates/dreamvm-bif-erlang/src/stdlib.rs:2955-2962`
- DREAM existing test (ASCII-only): `crates/dreamvm-bif-erlang/src/process.rs:4069-4076`
- Elixir `Inspect.Reference`: `lib/elixir/lib/inspect.ex:657-661`
- OTP C ref formatter: `erts/emulator/beam/erl_printf_term.c:498-506`
- OTP ID count constant: `erts/emulator/beam/erl_term.h:773` (`ERTS_REF_NUMBERS = 3`)
- Diagnostic trace: `DREAM_LOG=dreamvm_bif_erlang::ref_to_list=trace` (target migrated to `tracing` in chunk 4 of #73)
- prim_tty cascade silence: landed pre-v0.5; see
  `prim_tty:isatty/1` and the cascade-silence wiring in
  `dreamvm-bif-erlang::io_format`.
