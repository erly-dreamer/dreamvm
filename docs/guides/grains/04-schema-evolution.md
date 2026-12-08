# 4. Schema evolution

When a grain's state or messages change shape, the new handler still needs
to recover records the old one saved. You'll write conversions for both the
snapshot and the journal, then test an upgrade and a rollback. The trailhead
counter will accept whole hiking parties and remember the largest party
alongside the total number of hikers.

A **schema** describes the shape of the saved data. When a grain wakes,
DREAM passes the stored schema version to your code so it can **upcast**
older data one version at a time. Rust grains convert bytes on `GrainSpec`.
In an [Erlang or Elixir grain](05-elixir-and-erlang-grains.md),
`upcast/2` converts the saved state term and `upcast_entry/2` converts a
journal entry's payload before replay. To upgrade stored data for passivated
grains ahead of their next call, pass the grain type to Erlang's
`dreamvm_grain:rewrite/1` or Elixir's `DreamVM.Grain.rewrite/1`.

## Keep the address and change what it remembers

Use the `trail-counter` project from [Chapter 1](01-what-is-a-grain.md).
We'll keep its original grain around to write real version 1 records in a
test. For that grain, use the Chapter 1 handler and change its durability
from `Snapshot` to `Journal`. Leave its schema at the default of 1.

| Schema | Snapshot | Call |
| --- | --- | --- |
| 1 | Total hikers, a `u64` | `()` means one hiker |
| 2 | Pair of numbers, (total hikers, largest party). Zero means nobody has arrived. | Number of hikers, a `u64` |
| 3 | Named fields with an optional largest party | Same number as in version 2. Sending zero reads the total. |

The old records actually tell us the largest party under the old rules.
Every v1 crossing counted one person, so a busy trail's largest party was one
and an empty trail has yet to see a party. We can make that decision once in
the conversion and keep it out of the handler.

For this rehearsal, add `#[cfg(test)] mod trail_v3;` to `src/main.rs`.
Put the next block in `src/trail_v3.rs`.
Keep the grain type string and key encoding the same so the new registration
will find the ridge's existing records. Here `SCHEMA_VERSION` is an ordinary
constant we name in our application. Passing it to `GrainOptions::schema`
sets the version DREAM reads and writes for this type.

```rust
use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::storage::{decode_grain_bytes, encode_grain_bytes};
use dreamvm::grain::{DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec};
use dreamvm::process::NoMessage;

const SCHEMA_VERSION: u32 = 3;

pub(crate) struct TrailCounterV3;

#[derive(Clone, Debug, Default, Decode, Encode, PartialEq, Eq)]
pub(crate) struct TrailState {
    hikers: u64,
    largest_party: Option<u64>,
}

impl GrainSpec for TrailCounterV3 {
    const GRAIN_TYPE: &'static str = "trail_counter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .schema(SCHEMA_VERSION);

    type Key = String;
    type State = TrailState;
    type Call = u64;
    type Reply = u64;
    type Cast = NoMessage;

    fn initial_state(_trail: &String) -> TrailState {
        TrailState::default()
    }

    async fn handle_call(party: u64, ctx: &GrainCtx<Self>) -> Result<u64, GrainError> {
        if party == 0 {
            return Ok(ctx.state(|s| s.hikers));
        }
        Ok(ctx.update(|s| {
            s.hikers = s.hikers.saturating_add(party);
            s.largest_party = Some(s.largest_party.unwrap_or(0).max(party));
            s.hikers
        }))
    }

    fn upcast(from_schema: u32, bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        match from_schema {
            1 => {
                let hikers: u64 = decode_grain_bytes(bytes)?;
                let largest_party = u64::from(hikers > 0);
                encode_grain_bytes(&(hikers, largest_party))
            }
            2 => {
                let (hikers, largest): (u64, u64) = decode_grain_bytes(bytes)?;
                encode_grain_bytes(&TrailState {
                    hikers,
                    largest_party: (largest > 0).then_some(largest),
                })
            }
            _ => Err(GrainError::MissingUpcast {
                from_schema,
                target_schema: SCHEMA_VERSION,
            }),
        }
    }

    fn upcast_entry(from_schema: u32, bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        match from_schema {
            1 => {
                decode_grain_bytes::<()>(bytes)?;
                encode_grain_bytes(&1_u64)
            }
            2 => Ok(bytes.to_vec()),
            _ => Err(GrainError::MissingJournalUpcast {
                from_schema,
                target_schema: SCHEMA_VERSION,
            }),
        }
    }
}
```

A ridge that last saved at v1 takes both branches of `upcast` in order.
The first returns bytes a v2 reader would understand. DREAM passes those to
the second and decodes the final result as `TrailState`. A trail already at
v2 needs only the second step. `Encode` and `Decode` derive the conversion
between the Rust fields and BEAM terms, and the byte helpers use Erlang's
External Term Format, the binary encoding of BEAM values, for storage.

## Give yesterday's messages today's meaning

Suppose the ridge saved a snapshot at eleven hikers and logged one more
crossing before the worker died. Converting just the snapshot would get you
eleven. To reach twelve, DREAM also calls `upcast_entry` for each retained
turn that needs replay, then hands the converted message to the current
handler. The v1 message had no fields. Its *meaning* was one arrival, so the
first step writes the number one. The second can keep those bytes because
v2 and v3 agree on what a number means.

This counter only receives calls. If your grain also has casts or reminders,
account for their payloads in the same `upcast_entry` callback. A reminder
is a durable timer, and the callback receives its application payload.
Recorded effect results let recovery reuse the outcome of an earlier action
without running it again. These results and cached replies
keep their original bytes, so keep those decodable and preserve the order of
effects in handlers that may replay. Here all three releases reply with a
`u64`.

## Rehearse the upgrade and the rollback boundary

Append these tests to `src/trail_v3.rs`. The first checks both meanings of
"largest party" against the bytes from the previous schema. The second starts
three VMs in succession over one in-memory store. Keeping that store alive
lets each release's grain definition see exactly the same history.

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrailCounter;
    use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
    use std::error::Error;
    use std::time::Duration;

    #[test]
    fn version_two_keeps_its_largest_party() -> Result<(), GrainError> {
        for (total, largest, expected) in [(0_u64, 0_u64, None), (11, 4, Some(4))] {
            let old = encode_grain_bytes(&(total, largest))?;
            let new = TrailCounterV3::upcast(2, &old)?;
            let state: TrailState = decode_grain_bytes(&new)?;
            assert_eq!(state.hikers, total);
            assert_eq!(state.largest_party, expected);
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ridge_survives_upgrade_and_refuses_downgrade() -> Result<(), Box<dyn Error>> {
        let wait = Duration::from_secs(5);
        let old = Vm::start(VmConfig::new()).await?;
        let store = old.node().register_grain_in_memory::<TrailCounter>()?;
        let ridge = old.node().grain::<TrailCounter>("ridge");
        assert_eq!(ridge.call((), wait).await?, 1);
        ridge.passivate(wait).await?;
        assert_eq!(ridge.call((), wait).await?, 2);
        ridge.evict_without_passivate(wait)?;
        assert_eq!(old.stop().await?, ShutdownOutcome::Drained);

        let new = Vm::start(VmConfig::new()).await?;
        new.node().register_grain::<TrailCounterV3>(store.clone())?;
        let ridge = new.node().grain::<TrailCounterV3>("ridge");
        assert_eq!(ridge.call(0_u64, wait).await?, 2);
        assert_eq!(ridge.call(4_u64, wait).await?, 6);
        ridge.passivate(wait).await?;
        assert_eq!(new.stop().await?, ShutdownOutcome::Drained);

        let rollback = Vm::start(VmConfig::new()).await?;
        rollback.node().register_grain::<TrailCounter>(store)?;
        let ridge = rollback.node().grain::<TrailCounter>("ridge");
        assert_eq!(
            ridge.call((), wait).await,
            Err(GrainError::NewerSchema { stored: 3, code: 1 })
        );
        assert_eq!(rollback.stop().await?, ShutdownOutcome::Drained);
        Ok(())
    }
}
```

Run `cargo test` from the project directory. The first call activated
`TrailCounterV3` for the ridge alone, leaving every other trail untouched.
It returned `2` because the v1 snapshot held the first crossing and the
second was still in the v1 journal, waiting for compaction. When the test
switched back to v1, the call returned `NewerSchema` and left the saved
v3 count of six intact.

For a rolling deployment, keep requests for each upgraded key on workers
that understand its schema. Plan for live callers too. This example changes
the call from `()` to a number. If old sensors still report a click, have
their gateway send `1` to the new grain before routing them to it.
`upcast_entry` only translates stored messages during recovery or rewrite.
If restoration returns `GrainError::StateDecode`, inspect its
`schema_version` and `detail`. Check that the bytes produced by your
state conversion decode into the state type for that version.

Lazy upcasting lets untouched trails wait their turn without a store-wide
migration. Once a v3 snapshot or replayable v3 turn exists, a v1 worker
will refuse to activate that key. To roll back the handler while keeping new
crossings, ship the old behavior in code that can still read and write v3.

Before shipping, add a snapshot and a journal payload saved by your last
release to your tests. Keep them as fixed inputs so a change to today's
encoder can't also change yesterday's data in the test. For a disk-backed
rehearsal, the [Rust payment ledger example](../../../examples/04-rust-durable-grains/README.md)
writes an old account, restarts on the same WAL, and checks its upgraded balance.
