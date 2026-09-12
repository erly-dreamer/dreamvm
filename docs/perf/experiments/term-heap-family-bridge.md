# Term-heap legacy family bridge

Status: closed. The owning-Term adapter and its proof-only tests are deleted.

## Result

The experiment classified every legacy `Term` family, made container child
slots explicit, and tested a branded move-only adapter. No production consumer
survived the selected B5 cut. Retaining the adapter would preserve a second
owning-Term authority without a producer, holder, or terminal.

The selected B5 kernel now retains only the closed `MigrationTermFamily`
admission table and `OwnerDescriptorFamilyCode` mapping. Those enums own no
term, child slot, manifest, execution word, or RegionSet capability. B5 uses
them to keep direct and descriptor placement exhaustive and to align descriptor
record codes with the selected metadata contract.

The following experiment-only surface is deleted:

- `LegacyFamilyBridge` and its current-Term classifier;
- the mutable legacy child-slot visitor;
- marker traits and per-family marker types;
- obligation, external-manifest, and trace-rejection enums; and
- branded process and detached adapters plus their adapter-only tests.

Repository history retains the former implementation and evidence. Current B5
admission, inverse detach, collection, Resource, and MagicRef behavior is
covered by the selected storage tests rather than this retired bridge.
