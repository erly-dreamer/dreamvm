# N2 conversion-BIF wiring -- verification

Status: VERIFIED -- no gap. The groom's "UNSURE" flag is resolved
below: the conversion BIFs do NOT read the dense `NodeIndexTable`, and
that is correct and intended. The BIF rewiring onto `NodeIndexTable` is
explicitly N3's job, not N2's, and the current `AtomTable`-index form is
already OTP-faithful for the round-trip.

## The question

N2 (ADR 0013 section 2) landed the dense node-index table
(`crates/dreamvm-term/src/node_index.rs`: `NodeIndexTable`,
`channel_no`, `pack_pid`/`unpack_pid`, `RefKey`). The groom asked
whether `pid_to_list` / `port_to_list` / `ref_to_list` and their
`list_to_*` inverses actually CONSULT that dense table, or whether they
still re-derive the old packed/atom-index form.

## What the code does (evidence)

The conversion BIFs live in
`crates/dreamvm-bif-erlang/src/process.rs`:

- `ref_to_list` / `pid_to_list` / `port_to_list`
  (`bif_ref_to_list_proc` ~line 471, `bif_pid_to_list_proc` ~line 521,
  `bif_port_to_list_proc` ~line 545) compute the node-slot via the
  helper `ref_node_slot` (~line 409).
- `ref_node_slot(term_node, local_node, atom_table)` returns `0` when
  `term_node == local_node`, otherwise
  `atom_table.intern(term_node.as_str()).index()` -- the GLOBAL
  `AtomTable` index of the node-name atom.
- The `list_to_*` inverses (`bif_list_to_port_proc` ~line 617,
  `bif_list_to_ref_proc` ~line 664, `bif_list_to_pid_proc` ~line 755)
  resolve `N` back via `channel_no_to_atom` (~line 443): `0` ->
  `table.local_node()`, else `atom_table.by_raw_index(N)`.

Neither path touches `NodeIndexTable`. `NodeIndexTable` is exported from
`dreamvm-term` (`lib.rs:67`) but is NOT instantiated or threaded into
`ProcessTable` / the scheduler anywhere outside its own module's tests
(`rg "NodeIndexTable|channel_no\(" crates/` returns only `node_index.rs`
and the `pub use`). So today the dense table exists as a proven,
unit-tested building block with zero runtime consumers.

## Why this is correct (not a gap)

The crate scope doc is explicit that this is deferred to N3 by design.
`docs/crates/dreamvm-term.md` lines 142-153, the `channel_no` entry:

> This is the canonical home for the dense channel number ... (The
> `dreamvm-bif-erlang` `ref_node_slot` BIF helper already emits this
> OTP-faithful shape -- local 0, remote atom index -- verified against
> live OTP 29.0.1 ... rewiring it to thread a `NodeIndexTable` through
> `ProcessTable` is N3's flip, when the packed word becomes the in-VM
> representation.)

ADR 0013 section 2.5's discipline is "do as much as is safe + isolated"
in N2 and dissolve the shims in N3 when the tagged-`u64` flip makes the
packed word the in-VM representation. Rewiring the BIFs now -- before
`ProcessTable` owns a `NodeIndexTable` and before `Term` carries the
packed word -- would mean threading a brand-new table through the BIF
`&mut ProcessTable` signature for no behavioural change, since both the
`AtomTable` index and the `NodeIndexTable` dense index produce the same
OTP-faithful SHAPE (see below). That is exactly the premature-ripple
ADR 0013 2.5 declines.

## Is the current form OTP-faithful for a 2-node round-trip?

Yes. OTP's `dist_entry_channel_no`
(`erl_node_container_utils.h:109-113`) is: `ERST_INTERNAL_CHANNEL_NO`
(0) for the local node, else `atom_val(sysname)` -- the node-name
atom's table index. The current `ref_node_slot` reproduces this exactly:
`0` for local, the global atom-table index for remote. The dense
`NodeIndexTable` would also reproduce it (`channel_no` = 0 local, dense
index remote). The two differ only in the ABSOLUTE remote value (the
atom-table index vs a node-only dense index), and that absolute value is
VM-instance-local in BOTH OTP and DREAM -- OTP's `atom_val` is itself
node-local. What must match OTP is the SHAPE, and both forms match it:

- local pid/port/ref -> channel `0`     (OTP `<0.10.0>`, `#Port<0...>`)
- remote -> a stable non-zero index     (OTP `<10766.7.2>` etc.)
- `(id, serial)` survive verbatim       (the round-trip invariant)

The `node_index.rs` test module already pins this against a live
OTP 29.0.1 probe (`otp_probe_*` tests, lines 620-682): local channel 0,
remote dense + non-zero, `(id, serial)` survive pack/unpack. The
`process.rs` BIF tests independently pin the SAME shape on the live BIF
path (`ref_to_list_local_uses_zero_node_index`,
`ref_to_list_remote_uses_atom_table_index`,
`pid_to_list_and_back_roundtrip`, `ref_to_list_and_back_roundtrip`,
~lines 8118-8290).

### The one honest caveat (already documented, N3-scoped)

A `to_list` value is only guaranteed to round-trip back through
`list_to_*` WITHIN the SAME VM instance, because the remote `N` is that
VM's atom-table index (`by_raw_index` is the inverse). A `to_list`
string minted by VM-A and parsed by VM-B can resolve `N` to a different
node (or `badarg`) -- but this is exactly OTP's behaviour too: OTP's
channel number is node-local and a `#Ref<10766...>` string is not
portable across nodes. So this is not a DREAM divergence. The N3 flip to
the dense `NodeIndexTable` does not change this property; it only changes
which dense space `N` is drawn from (node-only vs all-atoms).

## Verdict

WIRED CORRECTLY for N2's scope. The dense `NodeIndexTable` is a
landed-and-tested building block with no runtime consumer yet, by
design (ADR 0013 2.5). The live conversion BIFs use the `AtomTable`-index
form via `ref_node_slot` / `channel_no_to_atom`, which is OTP-faithful
in shape and round-trips within a VM instance exactly as OTP does. The
BIF-to-`NodeIndexTable` rewire is N3 work, gated on `ProcessTable`
owning a `NodeIndexTable` and `Term` carrying the packed word.

No backlog item is warranted. If anything, the only follow-up is the
already-planned N3 task: when N3 lands, thread the runtime
`NodeIndexTable` through `ProcessTable`, point `ref_node_slot` /
`channel_no_to_atom` at `NodeIndexTable::channel_no` /
`node_of`, and retire the `AtomTable`-index path. That is tracked by ADR
0013 section 2 and the `dreamvm-term.md` scope doc, not by a new entry.

## References

- `crates/dreamvm-term/src/node_index.rs` -- `NodeIndexTable`,
  `channel_no`, the OTP-probe tests.
- `crates/dreamvm-bif-erlang/src/process.rs` -- `ref_node_slot`
  (~409), `channel_no_to_atom` (~443), the six conversion BIFs and
  their tests.
- `docs/crates/dreamvm-term.md` lines 142-164 -- the N3-deferral
  record for the BIF rewire and the shim collapse.
- ADR 0013 (narrow-Term representation), section 2 + 2.5.
- OTP: `erts/emulator/beam/erl_node_container_utils.h:109-113`
  (`dist_entry_channel_no`), `erl_node_tables.c`
  (`erts_channel_no_to_dist_entry`), `erl_printf_term.c` (the
  `to_list` format).
