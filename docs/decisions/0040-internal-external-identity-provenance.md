# 0040: Internal and external identity provenance

Status: Accepted
Date: 2026-07-22

Amends: ADR 0004 and ADR 0013's pid, port, and reference representation
assumptions.

Relates to: ADR 0004 (canonical identity lives in `erly-symbols`), ADR 0008
(differential testing), ADR 0013 (narrow `Term` representation), ADR 0014
(multiple VMs and schedulers), ADR 0025 (Rust-native NIF boundary), and ADR
0029 (Rust/BEAM interop ownership).

## Context

Before this decision, DREAM stored a pid, port, or reference as a transparent
wrapper over its complete `erly-symbols` value. Locally minted identities
commonly began as `nonode@nohost` with creation `0`. Distribution and
`term_to_binary` then tried to recognize those values and recursively rewrite
them to the registered node name and live creation. Inbound distribution
performed the reverse rewrite.

That value heuristic cannot distinguish these two terms:

- an identity minted by this VM before it received a distributed node name;
- an external identity whose real wire value happens to be
  `nonode@nohost`/creation `0`.

It also loses the source VM when two DREAM VMs in one host process mint the
same visible fields, duplicates recursive whole-term walks, and leaves
different entry points with different coverage. The distribution walker covers
pid, port, and reference values recursively, while the BIF-side ordinary ETF
rewrite has historically covered only part of that set. Fun init-pid anchors
and nested identities make a value-pattern fix particularly fragile.

This is not only a `LOCAL_EXT` problem. Ordinary ETF, distribution, local term
minting, retained Rustler `LocalPid` values, magic references, fun init-pid
anchors, and cross-VM delivery all need to know whether node identity is
implicit in the source VM or already explicit in the canonical value.

### OTP evidence

OTP represents provenance rather than inferring it from node text:

- `erts/emulator/beam/erl_term.h` defines internal pids and ports as immediate
  values whose node is `erts_this_node`, internal references as reference
  things whose node is likewise `erts_this_node`, and external pid, port, and
  reference values as `ExternalThing` records carrying an `ErlNode`.
- `erts/emulator/beam/external.c` selects `enc_internal_pid` or
  `enc_external_pid` from the stored representation. The corresponding port
  and reference branches make the same internal/external choice. They do not
  recognize a local value by comparing its node name with a sentinel.
- `dec_is_this_node`, `dec_pid`, and the port/reference decode branches in
  `external.c` internalize only an exact current node-name and creation match.
  The same node name with a stale creation stays external. Exact-current
  internal forms are also checked against the internal pid, port, and
  reference bounds before construction.
- `erts_cmp_compound` in `erts/emulator/beam/utils.c` compares the resolved
  node identity and numeric identity fields across internal and external
  representations. The representation tag is storage provenance, not a new
  BEAM term-order category.
- `setnode_2` and `set_node_not_alive` in
  `erts/emulator/beam/dist.c` call `erts_set_this_node` to replace the current
  node first with a registered name/creation and later with
  `nonode@nohost`/creation `0`. `erts_set_this_node` in
  `erts/emulator/beam/erl_node_tables.c` replaces the process-wide
  `erts_this_node` entry. Internal terms therefore follow a mutable emulator
  node identity; they are not permanently bound to the first distribution
  incarnation.
- `setnode_2` also refuses to reuse a live external `(node name, creation)`.
  It raises a requested creation below `4` to `4`, consults the node table, and
  increments until the pair has no referenced `ErlNode`. Activation therefore
  cannot make a retained external identity equal to a newly internal one.

A pinned-OTP 29.0.1 probe retained one pid and reference while running
`net_kernel:start`, `net_kernel:stop`, and a second `net_kernel:start` under a
different name. `node(Pid)` and `node(Ref)` changed
`nonode@nohost -> first-name -> nonode@nohost -> second-name`, while both
`phash2` values remained unchanged. A second probe decoded the first
incarnation's encoded pid after stop, then restarted the same node name: OTP
bumped the creation because that external identity still existed, the retained
internal pid resolved to the new creation, and the old external pid remained
unequal. The domain lifecycle below preserves those observations.

The probe also exposed an OTP edge that DREAM must measure before choosing a
collection policy. Build a two-key flat map and ETS `ordered_set` while the
internal pid at `nonode@nohost` sorts after an external `mnode` pid, then start
the node as `anode` so that relation reverses. On pinned OTP:

- the flat map keeps its old `maps:to_list/1` order and both `maps:find/2`
  calls succeed, but rebuilding the same pairs in their retained list order
  produces a map that is neither `=:=` nor `==` to the original; and
- the `ordered_set` keeps its old traversal order, lookup of the internal key
  succeeds, and lookup of the external key returns `[]` even though that row
  still appears in `ets:tab2list/1`.

That is pinned-OTP behavior, not permission to silently repair the collections
in DREAM. Differential probes must first fix the exact map, ETS, registry, and
Mnesia observations that pure BEAM code can see. Only then may an
implementation slice choose its internal data-structure policy, and any
intentional resilience divergence must be called out rather than described as
parity.

The DREAM implementation need not copy OTP's pointer layouts. It does need the
same distinction and boundary behavior, including the surprising collection
behavior until an explicit compatibility decision says otherwise.

## Decision

### Canonical value and DREAM representation stay separate

`erly-symbols` remains the only home of the canonical value types. DREAM does
not add provenance to `erly_symbols::Pid`, `Port`, or `Ref`, and does not fork
those identities into an erly-side parallel hierarchy.

The `dreamvm-term` wrappers gain a private representation equivalent to:

```text
Pid  = Internal { domain: VmIdentityDomain, id, serial }
     | External { value: erly_symbols::Pid, lease: ExternalNodeLease }

Port = Internal { domain: VmIdentityDomain, id }
     | External { value: erly_symbols::Port, lease: ExternalNodeLease }

Ref  = Internal { domain: VmIdentityDomain, ids, encoded_len }
     | External { value: erly_symbols::Ref, lease: ExternalNodeLease }
```

This is a conceptual contract, not a requirement to expose these exact enum
variants publicly. The wrappers continue to project a canonical
`erly-symbols` value whenever a caller needs a portable value. Internal storage
uses the domain to resolve the implicit node and creation; external storage
already owns the complete canonical value. The shared lease records only that
the external node/creation is live; it is private representation metadata and
does not alter the canonical value.

Provenance does not participate as an extra field in BEAM exact equality,
ordering, hashing, display, or wire encoding. Those operations use the
resolved BEAM identity. Same-domain internal comparisons may use the compact
numeric fields as an optimization. Cross-representation and cross-domain
comparisons resolve the canonical node identity first. Hash implementations
must preserve Rust's `Eq`/`Hash` law and OTP's stable hash across distribution
restart without adding the domain allocation's address, an opaque domain
number, or the mutable local node name/creation. Pid hashes therefore derive
from id/serial, port hashes from id, and reference hashes from their normalized
id words; unequal nodes or creations may collide. A wrapper's
internal/external arm is never a term-order tie-break.

### `VmIdentityDomain` is a VM-lifetime capability

`dreamvm-term` owns a cloneable `VmIdentityDomain` handle shared by every
scheduler, process table, port table, node service, and native boundary in one
VM. The source-ownership token has active VM/emulator lifetime, not listener or
distribution-incarnation lifetime; its small Terminal projection lease may
outlive the VM when retained values do.

The domain provides:

- an opaque source-ownership identity for same-VM validation and fast paths;
- an atomically observed current wire node name and creation used to project
  internal identities;
- exact-current classification for decoded canonical identities; and
- explicit internal pid, port, and reference construction.

Distribution activation uses an identity-neutral, process-wide live-creation
registry in `dreamvm-term`. Context-free External wrapper construction and
every VM domain use that registry, so a raw decoded value participates even if
it existed before a VM. The registry never selects a current VM or grants local
routing authority. Before binding
`Distributed { node, creation }`, it applies OTP's rule: raise requested
creations below `4` to `4`, then increment until no live External identity and
no other live domain retains that exact `(node, creation)`. Pids, ports,
references, source-erased fun init-pid anchors, and live distribution peer/node
entries all hold the same external-node lease. Releasing one value cannot free
the pair while another carrier still refers to it. Activation publishes the chosen
collision-free state atomically with the lease; it never exposes the requested
colliding creation transiently.

The lifecycle and collision registry cover active and Terminal VM domains,
established distribution connections, and every Internal/External identity
carrier. Each `PeerConnection` retains one lease for its peer's exact pair,
whether it is standalone or stored by a client, server, or node pool. Pids,
ports, references, and source-erased fun init-pid anchors retain the same lease
through their private wrappers, so a pair cannot be reused while any carrier
still makes it observable.

A new domain begins in the non-distributed state and projects
`nonode@nohost`/creation `0`. The VM-wide distribution lifecycle may move it to
`Distributed { node, creation }`, back to non-distributed after the old
distribution incarnation is fully down, and later to another distributed
name/creation. Existing Internal terms follow that current state dynamically,
exactly as OTP internal terms follow `erts_this_node`. An External term keeps
the node and creation it decoded; it does not follow the domain and therefore
remains stale after a restart.

The transition is one atomic state change, so an encoder cannot observe a node
name from one incarnation and a creation from another. Rebinding is serialized
with distribution teardown: old peers, links, monitors, aliases, cached
controls, and ingress work are closed or quarantined before the domain leaves
their incarnation. A listener-only close/detach does not change the domain
while existing peers can still send. DREAM's current low-level
`stop_listening` clears a heuristic `registered_identity` while leaving peers
alive; migration must separate that listener operation from the full
distribution-stop transition rather than copying that behavior into the
domain. Re-listening with a new creation while old peers remain is rejected or
first performs the complete node-down cleanup.

Before distribution activation, and while fully stopped, a domain has no
portable cross-VM ownership claim beyond its non-distributed VM. Cross-VM
ingress of an Internal identity in that state is rejected rather than rebound
to the destination or guessed from `nonode@nohost`.

Internal identity ordering can change relative to retained External identities
when the local node name/creation changes. OTP's flat-map and ETS
`ordered_set` results above show that “keep every ordered collection correct”
would overstate parity and could hide a deliberate semantic change. DREAM must
land differential probes before representation work, preserve the pinned
observable result by default, and document any resilience-motivated deviation
through the normal compatibility process. Independently of collection
posture, no cache may turn an old External value into the new incarnation.

### Construction and decoding are explicit

Local minting constructs `Internal` values directly. This includes:

- process pids and port-table allocations;
- `make_ref`, monitor, timer, alias, socket/request, and other VM reference
  sources;
- magic/resource references; and
- the init-pid provenance anchor stored in local fun values.

The allocators in `VmIdentityDomain` preserve OTP's numeric representation:
counter bits 0 through 17 occupy reference word zero, bits 18 through 31
occupy word one outside its thread and marker fields, and bits 32 through 63
occupy word two. Timer scheduler ids and magic/resource markers use OTP's
reserved word-one fields without replacing counter bits.

Artifact literals, generic canonical conversions, and raw format decoding have
no owning VM and therefore construct `External` values unless the caller
supplies an explicit VM-bound classifier.

The raw `dreamvm-etf` decode APIs remain deterministic and context-free. They
decode pid, port, and reference identities as `External`. For a
`NEW_FUN_EXT` creator they first validate the pid, then discard its numeric
identity as OTP does, retaining only an External node-incarnation anchor with
init numbers `(0, 0)`. VM-bound decode entry points add an
identity-classification policy beside their existing atom/export policies.
They convert an exact current `(node name, creation)` to `Internal`; a foreign
node or stale creation remains `External`. A decoded local fun then retains the
receiving VM's Internal init-pid anchor regardless of the valid wire creator.
If an exact-current identity exceeds OTP's internal numeric limits, decoding
fails as malformed rather than silently retaining it as external.

The same policy applies to both the direct codec and the generic
`erly_etf::Term` conversion path. `LOCAL_EXT` may build on it later, but
ordinary ETF identity classification lands first and remains independently
testable.

Exact-current classification is only for context-free bytes or canonical erly
values whose source representation is unknown. A boundary that already knows
the value came from another `VmIdentityDomain` must not run that classifier.

### Movement and encoding preserve the source

Cloning, destination copying, detaching, mailbox staging, and retaining a term
outside a process preserve an internal identity's source domain. They never
replace it with the destination VM's domain.

Before a term enters a different VM's heap, mailbox, table, or native call
arena, the ingress boundary requires a portable distributed source state for
each Internal identity it encounters; the non-distributed rejection above
still applies to those identities. It externalizes them through the source
domain and constructs External wrappers in the destination. That known-source
handoff stays External even if
the projected node name and creation exactly match the destination's visible
identity. It must never pass through the context-free exact-current classifier:
the boundary already knows the source domain is foreign. Only source-erased
bytes or a bare canonical erly value may classify an exact-current value as
Internal.

Raw ETF encoding projects `Internal` through its embedded source domain and
writes `External` verbatim. A VM-bound encoder policy may additionally choose
the local-only `LOCAL_EXT` representation, but it uses provenance rather than
node-name heuristics. Distribution uses the same projection while retaining
its atom-cache and framing policy. The old recursive distribution
normalization and BIF-side identity rewrite are deleted; provenance travels
with the value instead.

### Route locally before canonical projection

Runtime routing consumes DREAM wrappers, not projected canonical identities.
`ProcessTable` first asks a `dreamvm_term::Pid` for its Internal fields under
the table's `VmIdentityDomain`, then derives the existing packed
`LocalPidKey(id, serial)`. A mismatched-domain Internal value and every External
value are non-local at this seam. VM-context ETF decode is responsible for
turning exact-current source-erased input into Internal before it reaches that
seam.

The same rule applies to the port table and to reference-backed monitor, timer,
alias, request, and magic-resource registries: validate the wrapper's domain
and derive a typed local key before any canonical projection. Scheduler
placement, cross-scheduler inboxes, liveness, registered-name ownership,
monitor/demonitor/DOWN delivery, timer firing and cancellation, alias send,
port operations, and local-node checks carry a DREAM wrapper or a validated
local key. They do not accept an `erly_symbols` pid, port, or reference and
infer locality from node text or creation. Node-qualified names such as
`{Name, Node}` may compare their explicit node atom with the domain's current
wire name; they contain no hidden pid/port/ref provenance.

Canonical projection happens only after the route has been classified, for a
wire, public erly, display, or observability boundary. This evolves the
existing numeric `LocalPidKey` fast path instead of replacing it with a domain
inside every hash key.

The cached key is itself an authority-bearing value: it retains the source VM
domain while keeping the resident hash-map key to the packed id and serial.
Every cached read, mutation, receive-ingest, and timer-cancellation entry point
validates that domain first. Equal packed fields from two independent VMs do
not grant cross-VM table access.

Distribution additionally respects OTP's control-field roles. Link, unlink,
monitor, demonitor, and exit source pids are bound to the peer connection
before relationship state is recorded. Semantic identities that OTP forwards
verbatim are not blanket-bound to the peer. In particular, a spawn request
retains its semantic parent separately from the inbound peer connection, and
the latter selects the reply and relationship-bookkeeping path.

### A torn-down domain freezes, but cannot route

VM teardown moves the domain atomically to `Terminal { final_wire_identity }`.
The final identity is the last complete domain state: a live distributed
name/creation if teardown begins while distributed, or
`nonode@nohost`/creation `0` if the VM was fully stopped first. Retained
Internal values may outlive the VM and continue to compare, display, hash, and
encode through that frozen snapshot. Known-source cross-VM movement
externalizes through a distributed terminal snapshot and remains External; it
rejects a non-distributed terminal snapshot for the same reason an active
non-distributed domain is not portable. Encoding to source-erasing ETF bytes
remains available in either terminal state.

A terminal domain rejects new minting, exact-current classification, local
routing, and lifecycle rebinding. Its handle retains only the frozen identity
and collision lease, not scheduler, process-table, port, atom-table, or native
runtime ownership. If the final state was distributed, the live-creation
registry keeps that `(node, creation)` unavailable until the last retained
domain/value drops; otherwise another VM could make a still-encodable retained
Internal identity alias its new local identity.

### Evolve `LocalPidDomain`; do not add a second VM token

The existing `dreamvm-bif-traits::LocalPidDomain` is the current opaque
same-VM token used by Rustler `LocalPid`. It evolves into, aliases, or re-exports
the canonical `dreamvm-term::VmIdentityDomain`; it does not remain as a second
independent allocation with overlapping meaning.

The same convergence applies to the existing messaging `ReplyScope`, node
substrate `LiveNodeIdentity`, and host-runtime `VmScopeId`. Their
purpose-specific public wrappers may remain, but their same-VM decision is
backed by this domain rather than another `Arc<()>`, registry pointer, or
mutable node-state copy. They do not become alternate ways to mint or classify
identity terms.

Rustler `LocalPid` keeps its current source-VM validation behavior while the
shared domain expands to pid, port, and reference provenance. Public Rustler
types remain shaped by the compatibility contract. DREAM-native APIs receive
explicit factories or VM-bound conversion methods instead of constructors
that infer a current VM from process-global or thread-local state.

### Make one coordinated pre-1.0 API cut

Neither erly nor this DREAM-internal surface has a release compatibility
obligation. The wrapper-representation slice therefore changes constructors,
projections, and conversions directly, migrates every in-repository caller in
the same coordinated cut, and deletes ambiguous constructors instead of
deprecating them or retaining legacy aliases. No crate or artifact version bump
is required solely for this internal representation change.

The later codec and distribution slices follow the same rule at their own
boundaries: once an explicit policy replaces a heuristic, every in-repository
caller moves in that slice and the heuristic is deleted. Temporary adapters
may exist only inside an uncommitted implementation branch; they are not a
landed compatibility surface.

### Layout and performance guards

`Term` remains one word. Pids, ports, and references remain boxed under the
current ADR 0013 implementation; this decision does not revive the abandoned
dense node-index table or require immediate pid/port tags.

The private boxed representation keeps the existing boxed-payload size guard
(currently 48 bytes) and must not allocate a second box merely to carry
provenance. A compact internal value replaces the canonical node `Arc` with one
shared domain handle plus its numeric fields. The ordinary local path therefore
adds no recursive term walk and should reduce work at encoding boundaries.

Implementation evidence must include:

- size/alignment assertions for every wrapper and the enclosing boxed payload;
- allocation checks for local minting, copying, and encoding;
- same-domain pid/ref table lookup and representative send/monitor benchmarks;
- deep-term tests proving encoding and distribution do not regain a recursive
  normalization walk; and
- repeated live external-node collision tests across pid, port, reference,
  source-erased fun anchors, peer/node entry, last-carrier drop, and
  terminal-domain leases;
- known-source two-VM routing tests where equal visible node/creation fields
  must remain External, plus teardown tests over every terminal-domain
  operation; and
- pinned-OTP flat-map, ETS `ordered_set`, registry, and Mnesia differentials
  run before choosing an ordered-key implementation policy; and
- a measured regression review before changing an established hot key shape.

A layout or fast-path optimization may change the private representation after
those guards pass. It may not restore value heuristics or expose provenance as
a second public identity.

## Migration sequence

The implementation is ordered so no boundary guesses provenance during the
transition:

1. Add differential fixtures for internal/external pid, port, reference, and
   `NEW_FUN_EXT` creator validation and erasure, including exact-current,
   stale-creation, foreign-node, oversized exact-current, and two-VM cases.
   First pin distribution-lifecycle
   effects on flat maps, ETS `ordered_set`, registries, and Mnesia; those probes
   precede any implementation-policy choice and are not rewritten to make OTP
   appear cleaner.
2. Add `VmIdentityDomain` in `dreamvm-term`; rehome/evolve
   `LocalPidDomain` and rebase `ReplyScope`, `LiveNodeIdentity`, and `VmScopeId`
   onto it; give all schedulers, process/port tables, and the node coordinator
   for one VM the same handle. Add the shared live-creation registry,
   collision-free activation, and Terminal state. Model the mutable
   non-distributed / distributed lifecycle independently of listener ownership.
3. Make the coordinated wrapper/API cut: add the private Internal/External
   representation, explicit constructors, canonical projection, and
   representation-independent Eq/Ord/Hash; migrate every `new`, `inner`, and
   conversion caller; delete the ambiguous old constructors and do not add a
   deprecated alias or fallback heuristic.
4. Move every local pid, port, reference, magic-reference, and fun init-pid
   anchor minting site to explicit Internal construction.
5. Add VM-context classification to direct and generic ETF decode; keep raw
   codec APIs External. Route `binary_to_term`, Rustler initialization/normal
   Envs, and distribution ingress through the owning VM policy. Restrict
   exact-current classification to source-erased bytes or canonical values.
6. Make ordinary ETF, `term_to_iovec`, `external_size`, Rust entry points, and
   distribution encode project identities from provenance. Preserve stale and
   foreign External values byte-for-byte.
7. Enforce cross-VM externalization at mailbox/table/native ingress, keep the
   result External even on an exact visible match, and retain source domains
   through detached/copy paths. Migrate ProcessTable, port, monitor, timer,
   alias, scheduler, and local-node routing to DREAM wrappers or validated
   local keys before canonical projection. Close magic-resource and `LOCAL_EXT`
   integration only after this foundation is proven.
8. Prove terminal-domain projection and rejection behavior, then remove the
   former `LocalNodeIdentity` value matcher and BIF recursive rewrite. Runtime
   routing remains wrapper/key based, with projection reserved for wire and
   public-data boundaries.
   Run the complete ETF, distribution, process-identity, Rustler, and
   multi-VM and distribution-restart differential matrix plus the
   layout/performance guards.

No stage may classify an identity from the `nonode@nohost` sentinel, creation
`0`, or a numeric range alone, nor from the current listener or whichever VM
last ran on a thread. The explicit source-erased classifier may still match the
domain's complete current state, including its non-distributed state; that is
what preserves a local ETF round trip without turning known-source cross-VM
movement into a heuristic.

## Declines and non-goals

This decision explicitly declines:

- adding internal/external provenance to `erly-symbols` or forking its identity
  types;
- a process-global, thread-local, last-used, or singleton “this node” lookup;
- recognizing local values by node-name, creation-zero, or numeric heuristics;
- making raw `dreamvm-etf` APIs depend on a global VM context;
- silently repairing OTP's mutable-order flat-map or ETS behavior while
  claiming parity, instead of probing and deciding any divergence explicitly;
- including provenance or a domain allocation identity in BEAM Eq/Ord/Hash,
  display, or wire values;
- keeping `LocalPidDomain` and `VmIdentityDomain` as competing ownership APIs;
- retaining deprecated or legacy constructor/conversion aliases after the
  coordinated in-repository migration, or requiring a version bump for it;
- reviving ADR 0013's unused dense node-index/immediate-pid design;
- implementing `LOCAL_EXT`, magic-resource recovery, or a general snapshot
  format as part of the representation change itself;
- treating in-process VM ownership as a hostile-tenant security boundary; and
- promising that an unregistered internal identity is portable to another VM.

The general C NIF ABI and Rustler's already documented permanent representation
declines are unaffected.

## Documentation classification

This ADR is the maintainer architecture record for the implemented identity
model. Crate scopes, public ETF/Rustler guides, examples, and rustdoc describe
the user-visible behavior without requiring readers to reconstruct the
migration history.

## Consequences

- Locality becomes explicit and exact; a foreign sentinel-shaped value is no
  longer rewritten as local.
- Multiple DREAM VMs in one process retain distinct source ownership without
  changing canonical erly identities.
- Ordinary ETF, distribution, Rustler, local funs, and future `LOCAL_EXT`
  share one identity foundation instead of accumulating format-specific walks.
- VM-bound decode and cross-VM ingress gain explicit policy parameters and
  additional failure cases for invalid exact-current values.
- The migration touches many construction sites and cannot be declared complete
  from codec tests alone, but it can land in bounded stages with the current
  representation preserved until each boundary is ready.
