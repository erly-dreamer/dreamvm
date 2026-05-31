# 0036: Host-crate oracle carve-out (deferred-until-harness)

Status: Accepted (amends ADR 0008)
Date: 2026-05-31

## Context

ADR 0008 declared the differential-oracle discipline as the
canonical way format and protocol crates verify their behaviour
against OTP. ADR 0010 amended this for *view* crates that select
over already-validated inputs. ADR 0016 amended this for
*adapter* crates that thread bytes through an upstream sans-io
decoder without interpreting wire format.

A third pattern has surfaced through the wave-5 / wave-7 / wave-8
host-tier buildout: **host crates** -- `erly-<capability>-host-*`
crates that *answer* OTP wire requests on the node's behalf,
backed by host-side state (a sandbox `FileRoot`, a local
membership map, a supervisor restart machine, a code_server
query handler, a global-name registry). Host crates have real
behavioural choice -- they decide replies that a real OTP `file_server`
/ `supervisor` / `code_server` would also decide -- and a faithful
oracle would pair our host against a real OTP peer issuing requests,
asserting our replies match a reference OTP host's.

That oracle shape needs a **real-OTP-as-client** fixture in
`erly-otp-harness`, the mirror of the existing real-OTP-as-server
fixture. `docs/design/06-concurrency-direction.md` names the gap:

> `erly-otp-harness` needs to gain a "real-OTP-as-client"
> fixture shape alongside its existing "real-OTP-as-server"
> shape.

The shape has not yet landed. It is a known cross-cutting
work-unit that several host crates would consume, not a
per-host-crate engineering blocker.

The host crates this affects -- in scope-doc order rather than
build order -- are `erly-code-host-core`, `erly-file-host-core`,
and `erly-supervisor-host-core` at this writing. Without an ADR,
each scope doc relitigates "is this a real deferral or is it
'no consumer yet' wearing a costume" from first principles. ADR
0010's view-crate amendment and ADR 0016's adapter-crate carve-out
are the precedents for promoting an ADR-0008-relative pattern to
the durable record; this ADR is the parallel move for host crates.

ADR 0016 is *not* the right precedent to cite, even though
several scope docs initially reached for it: ADR 0016 is scoped
to crates that thread bytes through an upstream decoder *without*
behavioural choice. Host crates have behavioural choice. The
correct framing is "deferred-with-engineering-reason against a
named upstream blocker," and this ADR is what makes that
framing principled rather than ad hoc.

## Decision

A host crate **defers its ADR-0008 differential oracle with the
real-OTP-as-client harness as the trigger** when:

1. The crate sits at the host tier (layer 8 per ADR 0031),
   answering OTP wire requests from a real OTP peer on the
   node's behalf.
2. A *faithful* oracle requires a real OTP peer issuing requests
   into our host -- the inverse of the existing real-OTP-as-server
   oracle shape, which our format and protocol crates use today.
3. Interim behavioural pinning exists and is named in the scope
   doc:
   a. **Cross-substrate state-machine tests** over the spike's
      `StubSubstrate`, covering the host's decision rules
      independent of any concrete `erly-node`.
   b. **Hand-ported truth tables** against the OTP source for
      decisions that admit one (the supervisor's
      `is_clean_shutdown` truth table is the canonical
      example).
   c. **Bridge integration tests** that drive the host against
      the concrete `erly-node-blocking` / `erly-node-tokio`
      siblings.
   d. **Codec round-trips** where the host's reply path encodes
      a value the matching `erly-<capability>` codec decodes
      (the file-host's `read_file` / `read_file_info` /
      `list_dir` round-trips are the canonical examples).
4. The deferral is recorded under the scope doc's `## Out of
   scope` -> `### Deferred (with engineering reason)` section,
   citing this ADR. The crate's `## Open questions` carries the
   trigger entry.

A host crate does **not** qualify for this carve-out when:

1. Its behaviour is fully described by an in-process state
   machine with no OTP-side reference implementation (the
   `erly-global-host-core` HashMap registry is the canonical
   example -- "ADR-0008: N/A at v0.1" is the right framing,
   not deferred-with-trigger, because there is no remote OTP
   `global_name_server` shape to differential against at the
   local-registry layer).
2. Its responsibility is wire-format encoding/decoding rather
   than wire-request answering, in which case it is a codec
   crate (`erly-<capability>`) and ADR 0008 applies directly.
3. The trigger is "no internal consumer yet" or "we will get
   to it later." Those fail the scope-and-completeness
   tool-builder test (`docs/stewardship/scope-and-completeness.md`);
   this ADR does not rescue them.

### Current exemplars

| Crate                          | Posture  | Interim / oracle pinning |
| ------------------------------ | -------- | ------------------------ |
| `erly-code-host-core`          | Deferred | `StubSubstrate` unit tests + bridge integration against blocking and tokio nodes. |
| `erly-file-host-core`          | Deferred | `StubSubstrate` unit tests + codec round-trip (`read_file`, `list_dir`, `read_file_info`) + posix-mapping coverage. |
| `erly-supervisor-host-core`    | Deferred | `StubSubstrate` state-machine tests + hand-ported `is_clean_shutdown` truth table + bridge integration. |
| `erly-genserver-core`          | N/A      | Callback-dispatch state machine; the wire shape (`'$gen_call'` / `'$gen_cast'` / `sys:`) is owned by `erly-node-substrate`, not deferred from this tier. Coverage: `StubSubstrate` cross-substrate tests + bridge integration. |
| `erly-global-host-core`        | N/A      | HashMap state, no wire format to differential against; cluster-wide synchronisation surface lives in a future `erly-global-distributed`. |
| `erly-io-host-core`            | Owns     | No `erly-io` codec sibling; the `{io_request, From, MRef, Request}` wire shape is host-owned. `tests/realotp.rs` in both bridge crates (blocking and tokio) IS the oracle. |
| `erly-pg-host-core`            | Owns     | ADR-0008 oracle built in `tests/oracle.rs`; OTP-29 `data_publisher` capture pinned in `tests/fixtures/pg_host_oracle.toml`. The peer-broadcast surface has a wire shape the codec doesn't own, so the oracle ships on the host. |
| `erly-erpc-host-{blocking,tokio}` | Owns  | Host-built `{Ref, return \| error \| erpc_panic, ...}` exit-reason envelope; not codec-owned. `tests/realotp.rs` in each bridge crate IS the oracle. |

The exemplar table is the audit trail. Future host crates
either match an existing posture (deferred-with-trigger, N/A,
or owns) or earn a place by naming the specific behavioural
choice.

## Trigger to remove the carve-out

When `erly-otp-harness` ships a real-OTP-as-client fixture
shape, each deferred-with-trigger host crate's scope doc
follows up by building its oracle in `tests/oracle.rs` and
removing the deferral. The cross-cutting work-unit is tracked
in `docs/process/backlog.md`.

## Consequences

- Host-crate scope docs no longer relitigate the
  oracle-or-not question from first principles. They cite this
  ADR and pick one of the three postures (deferred, owns,
  N/A).
- Reviewers arriving on a new host crate have a durable
  record to anchor "why doesn't this ship an oracle?"
  against, parallel to ADR 0010 for view crates and ADR 0016
  for adapter crates.
- ADR 0016 stops being mis-cited as the host-crate precedent.
  The mis-cite arose because hosts and adapters both wrap a
  sans-io upstream, but the test the carve-outs apply to is
  different -- "no behavioural choice" (ADR 0016) vs "no
  reference impl to test against yet" (this ADR).
- The harness gap is now visible cross-cuttingly rather than
  buried in each scope doc's deferral text. The work-unit's
  status lives in `backlog.md` so a future agent picking up
  the harness gain knows which scope docs to revisit.
- ADR 0008 stays "Accepted"; ADR 0010 and ADR 0016 stay
  "Accepted"; all three cover their original scopes unchanged.
  ADR 0008 will gain a header pointer to this ADR parallel to
  the existing pointers to ADR 0010 and ADR 0016.

## What this does not say

This ADR does not exempt host crates from per-request-shape
unit tests, from `StubSubstrate` cross-substrate coverage, or
from real-node bridge integration tests. Inheritance covers
the *committed oracle file*, not the test strategy as a whole.
Every deferred-with-trigger host still tests its own decision
rules and replies through hand-built fixtures and bridge
integration.

It does not generalise to higher-tier composition crates that
*orchestrate* hosts. A future crate that wires several hosts
into an `erly-app-control` boot path would re-evaluate against
this ADR's criterion -- if the boot orchestration adds its own
decision logic above the per-host shapes, it is no longer
covered.

It does not bar a host crate from shipping its own
differential oracle today when the wire shape is host-specific
and the codec sibling does not pin it. `erly-pg-host-core`'s
oracle is the canonical "owns" path: the OTP-29
`data_publisher` peer-broadcast surface is wire-shape the
codec sibling does not own, so the host's oracle covers it.
This ADR coexists with that path; it is the carve-out for the
deferred-until-harness slice, not a blanket deferral.
