# HTTP active-mode charlist deferral -- 2026-07-11

Lane HA (task #60). The SOLE remaining open row in the off-slot cons-class
inventory from `trap-result-leak-fix-2026-07-10.md`: active-mode `{packet, http}`
(charlist, NOT `http_bin`) built its parsed `{http_request,...}` tuple -- with
its charlist string fields -- ON the reader task, off-slot, where an off-region
cons is a no-op-`Drop` leak under the C4 `unsafe-arena` flip. This lane defers
that term build to in-slot delivery, closing the class.

## Root cause -- the last off-slot cons producer

The active-mode reader task (`drain_active_frames`, `dreamvm-bif-inet`) frames the
stream and, for `{packet, http}`, called
`http_parsed_to_term(&parsed, binary=false)` THERE, on a tokio worker with no
process arena installed. `http_string` conses the URI / phrase / header charlists
via `Term::cons`; with `current_arena` null those cells take the immortal
`Box`-RAII fallback the Cheney GC never reclaims (the HTTP analogue of the
list-mode `FramedList` leak, task #47). The built tuple shipped in
`SocketMessage::Framed { http: true }`; `message_term` only `clone()`d it at
delivery, so the region-install the #47 fix added never touched the off-slot
cons. `http_bin` (binary string fields, `Arc`-boxed) was already leak-safe;
length/line binary framings likewise.

## The fix -- FramedHttp, the FramedList pattern generalized

Carry the PARSED STRUCTURE across the reader-task boundary and build the tuple
in-slot at delivery, owner `Region` installed:

1. **The parsed-HTTP data model + term build move to `dreamvm-resources`.**
   `HttpParsed` / `HttpUri` / `HttpVersion` and `http_parsed_to_term` (+ the
   `http_string` / `http_uri_term` / `http_atom` helpers) move from
   `dreamvm-bif-inet` to a new `dreamvm-resources::http_delivery` module.
   Rationale is identical to why `SocketMessage` itself lives in resources: it is
   the lowest crate the producer (`dreamvm-bif-inet`, layer 6) and the active
   delivery consumer (`dreamvm-sched`, layer 7) both depend on. The PARSER stays
   in `dreamvm-bif-inet` (`http_parser.rs`) and re-exports the moved types, so
   every in-crate caller and its tests keep resolving `crate::http_parser::
   HttpParsed` / `crate::tcp::http_parsed_to_term` unchanged. Atoms are built
   content-addressed via `erly_symbols::Atom` (ADR 0004) exactly as the K1 trap
   registry does -- no VM atom interner needed.

2. **`SocketMessage::FramedHttp { parsed: HttpParsed, binary: bool }`.** The
   reader emits it instead of building + `Framed { http: true }`. The PARSE stays
   on the reader task -- it must, to advance the shared per-descriptor
   `http_state` for the next line -- but only the TERM BUILD defers.
   `drain_where` spends it one active-mode credit like `Framed` / `FramedList`.

3. **`message_term` builds it in-slot.** The `FramedHttp` arm calls
   `http_parsed_to_term(parsed, binary)` and wraps `{http, S, Payload}`
   (`{https, ...}` for SSL). This runs inside the SAME owner-`Region`-install
   bracket in `deliver_async_io_messages` (`dreamvm-sched/src/run_loop/drain.rs`)
   that the #47 fix proved makes `FramedList` / `Datagram` list charlists
   GC-reclaimable -- so the http-mode charlist now conses in the owner's young
   region, not the immortal `Box` form.

4. **The now-dead `http` field on `Framed` is removed.** After (2) nothing
   produces `Framed { http: true }`, so `Framed` carries just the binary payload
   for length/line framings and `message_term` always wraps it `{tcp, S, _}`.
   http/http_bin route through `FramedHttp`; the http/https wrap moves there.

flip-OFF (the reference collector) is byte-identical: `Term::cons` is
allocator-backed, `set_current_arena`/region-install compile out.

## Correctness -- byte-identical to OTP 29.0.1

`crates/dreamvm-cli/tests/dream_inet_http_active_diff.rs::
active_http_delivery_matches_otp` (new). Drives active `{packet, http}` and
`{packet, http_bin}` through `dreamvm escript` and OTP `escript`, collecting the
delivered `Parsed` terms (socket handle stripped) and `~w`-formatting them, then
byte-compares. Four probes: request line with abs_path + query, a known header
(`Host`, FieldNum 14), an unknown header (FieldNum 0), end-of-headers; a status
line (`http_response`); an `absoluteURI` target (host + port + path). All four
labels byte-match OTP 29.0.1 (both VMs format through the same OTP `io_lib`, so
identical output means identical delivered terms). GREEN.

## Leak-freedom -- structural assertion (RSS bound not usable here)

**Proof used: structural + deductive, not an RSS threshold.** The bif-inet unit
test `tcp::tests::active_http_delivers_parsed_tuples` asserts every active-HTTP
delivery is the DEFERRED `SocketMessage::FramedHttp { binary: false, .. }` (the
reader did NOT build the term), and that `message_term` builds the correct
`{http, S, Payload}` from it. Composed with the owner-`Region`-install bracket in
`drain.rs` -- which the #47 leak tests
(`dream_active_list_mode_does_not_leak_across_rounds`) prove makes an in-bracket
`message_term` charlist GC-reclaimable -- this deterministically closes the leak:
the http charlist now conses in the owner region, same seam, same guarantee as
`FramedList`.

**Why not an RSS-bound regression test.** I extended
`dream_inet_recv_list_leak.rs` with an http-active round and measured it both
ways; neither cleanly separates fixed from main, so I removed it (the file is
back to its #47 state):

- `{active, true}` (eager): the bursty feeder lets the reader frame the whole
  batch before the GC-slowed receiver drains, so up to `Rounds` charlists pile
  up in the MAILBOX -- a legitimate backlog whose RSS high-water scales with
  `Rounds * size` on BOTH builds (fixed `http 30x64KiB` measured +96 MiB of
  backlog). On main this eager off-slot immortal allocation is also so heavy it
  TIMES OUT (`http 100x32KiB` > 120 s vs the fixed build's < 40 s) -- strong
  corroboration of the leak, but a timeout, not a clean slope.
- `{active, once}` + re-arm (paced, no backlog): warm->end grows ~identically on
  both builds (fixed 600/1000 rounds = 22.2 / 35.3 MiB; main = 22.4 / 34.9 MiB) --
  that ~32 KB/round is glibc-arena creep common to both, not the deferred cons.

So the bounded per-message HTTP charlist leak does not trip a stable RSS bound at
practical sizes (the brief's anticipated fallback case). The differential + the
structural assertion are the proofs; the eager-load timeout-vs-completion is
recorded as corroboration.

## Class inventory -- CLOSED

Updates `trap-result-leak-fix-2026-07-10.md` / `trap-slot-unification-2026-07-11.md`.

| producer | leak class | status |
| --- | --- | --- |
| TCP/SSL active HTTP list (`packet http`, not `http_bin`) | S1 (reader task pre-builds the tuple) | **FIXED** (`FramedHttp` + in-slot `message_term` build) |

This was the last `FOLLOW-UP` row in the active-mode / channel-delivery table.
**The off-slot cons class is now CLOSED**: every active-mode / trap-result /
channel-delivery producer either ships raw bytes / a parsed structure and conses
in-slot (`FramedList`, `FramedHttp`, port list, UDP datagram, passive recv
`trap_io_build`, pg / file / DNS spines), or is bounded/binary/atom (SAFE). The
only remaining seam flagged in those docs is Table C -- the `off_heap`
cross-sched / dying-process / cross-node copies that home into SHARED state, not
a single resuming process's region -- which is explicitly a separate seam, out
of this class.

Note: only TCP active mode ever parses `{packet, http}` -- `dreamvm-bif-ssl`'s
reader has no HTTP framing (0 references), so despite the "TCP/SSL" row label the
SSL side had no off-slot HTTP cons to close. `message_term` still wraps
`{https, ...}` by `SocketKind` for parity if an SSL HTTP path is ever added.

## Perf

No perf claim (correctness / leak-class lane). The socket recv hot path is
structurally unchanged; the http term build moved from the reader task to
`message_term` (same instruction count, now in-region). No `instructions:u` A/B
was run -- deferred to integration if a no-regression proof on the socket rows is
wanted.

## Validation

- `just gate`: fmt-check + clippy `-D warnings` (`dreamvm-resources`,
  `dreamvm-bif-inet`, `dreamvm-bif-ssl`, `dreamvm-sched --features unsafe-arena`)
  + `check-layers: ok` + 330 fixtures + trace-oracle green.
- Unit: `dreamvm-resources` 110 (incl. 3 new `http_delivery` build tests),
  `dreamvm-bif-inet` 293 (incl. the rewritten `active_http_delivers_parsed_tuples`
  + all active-framing guardrails: http parser, `http_request_sequence`,
  active line / packet2 / packet4 / sunrm / tpkt / fcgi), `dreamvm-bif-ssl` 191.
- Sched trap/delivery (unsafe-arena): `async_io_delivery`, `async_bif_trap`,
  `pending_trap_resume`, `cross_sched_process_info_resume` -- 30/30.
- Differential (`--ignored`): `active_http_delivery_matches_otp` byte-matches OTP
  29.0.1 across all four probes.
- `cargo test --workspace --no-run` (exit 0).

## Follow-ups

- **`Framed { http }` dead-field removal landed here** (the http/https wrap moved
  to `FramedHttp`) -- no follow-up owed.
- **RSS regression coverage** for the HTTP active leak is intentionally NOT
  shipped (see above); if a deterministic in-process leak assertion at the
  build site is later wanted, it needs a real `Region` (dreamvm-gc), which the
  resources unit layer cannot construct -- a sched-side test installing a region
  around `message_term(FramedHttp)` and asserting the cons is region-resident
  would be the clean home.
