# C9 erpc-host + erly-merge atomic-landing plan

Status: ready to execute (this doc is the orchestrator's runbook).
Scope: land DREAM ADR 0015 chunk C9 (the erpc in-process host) together
with the erly `reply_spawn_request(requester)` trait change so that a
single `cargo test --workspace` is green on both repos at every commit
boundary.

## Why this needs an atomic landing

erly is a PATH-dependency of DREAM (`Cargo.toml` `[patch]` / path-deps
point at erly main). The erly branch `feat/spawn-reply-requester-pid`
(commit `01d66477`, erly ADR 0035 amended) adds a third parameter to
`NodeSubstrate::reply_spawn_request`:

    // BEFORE (erly main):
    fn reply_spawn_request(&mut self, request_ref: &Ref,
                           response: SpawnResponse) -> Result<(), Self::Error>;
    // AFTER (erly branch 01d66477):
    fn reply_spawn_request(&mut self, request_ref: &Ref,
                           requester: &Pid,
                           response: SpawnResponse) -> Result<(), Self::Error>;

The moment erly main carries the 3-arg trait, EVERY DREAM full-workspace
build breaks until DREAM's two `reply_spawn_request` impls match the new
signature. DREAM has TWO impls to update:

1. `crates/dreamvm-node-substrate/src/lib.rs:398`
   (`impl NodeSubstrate for DreamSubstrateTx`).
2. `crates/dreamvm-node-substrate/tests/conformance.rs:557`
   (`DreamConformance`, the conformance subject wrapper).

So the rule is: **the erly merge and the DREAM C9 commit land in one
orchestrator session, with no other DREAM agent building, and the
DREAM-side signature changes land in the SAME push as (or immediately
after) the erly main merge.** The two repos are green independently only
at the start (erly main = old sig, DREAM = old impl) and at the end
(erly main = new sig, DREAM = new impl). There is no green state in
between, so the window must be a single uninterrupted session.

## Preconditions verified (2026-06-12)

- erly branch `feat/spawn-reply-requester-pid` is exactly ONE commit
  (`01d66477`) on top of erly main (`e054195e`): `git merge-base main
  feat/spawn-reply-requester-pid` == erly main HEAD, so it is already
  rebased and a fast-forward merge is available. No rebase needed.
- The erly commit already updates the conformance harness
  (`erly-node-substrate-conformance` battery/host/stub) and BOTH erpc
  host call sites (`erly-erpc-host-{blocking,tokio}` pass
  `&request.from`), plus erly ADR 0035 + the affected scope docs. erly's
  own `cargo test --workspace` is green on the branch (the commit is
  self-contained on the erly side).
- DREAM main `HostOp::SpawnReply` is the C2-reserved INCOMPLETE-by-design
  form: `{ request_ref, response }` with NO `requester`. The drain arm
  (`crates/dreamvm-sched/src/run_loop/drain.rs:677`) stands in a sentinel
  `to = ErlPid::new(request_ref.node(), 0, 0, 0)` and `peer_node =
  request_ref.node()`, marked loud for the C9 chunk to complete. This is
  Decision 2b's widening target.

## Execution order

Run all of this in ONE orchestrator session with no other DREAM agents
building (the path-dep break window). Do the DREAM-side edits FIRST on a
branch while erly main still has the old sig (DREAM still builds), then
flip erly main and rebuild. Concretely:

### Step 0 -- erly branch sanity (no build break yet)

    cd ~/projects/erly
    git fetch && git checkout feat/spawn-reply-requester-pid
    git merge-base main feat/spawn-reply-requester-pid  # == main HEAD?
    just preflight   # or cargo test --workspace : confirm erly branch green

If the merge-base is NOT erly main HEAD (erly main moved since
`01d66477`), rebase the branch onto erly main FIRST (via the erly
agent-pool, never edited from a DREAM worktree) and re-run preflight.
Do not proceed until the branch is a clean ff on erly main and green.

### Step 1 -- DREAM C9 changes on a worktree branch (erly main still old)

While erly main still carries the 2-arg trait, the DREAM workspace still
builds, so author and locally test the full C9 chunk on a DREAM
worktree branch. The C9 chunk is:

**1a. Widen `HostOp::SpawnReply` (Decision 2b).**
`crates/dreamvm-node-substrate/src/host_op.rs`: add `requester: Pid` to
the `SpawnReply` variant:

    SpawnReply {
        request_ref: Ref,
        requester: Pid,     // NEW -- OTP DOP_SPAWN_REPLY `To`
        response: SpawnReplyResponse,
    }

**1b. Thread `requester` through `DreamSubstrateTx::reply_spawn_request`.**
`crates/dreamvm-node-substrate/src/lib.rs:398`: change the signature to
the 3-arg form and fill the new `HostOp` field. NOTE: this signature
change only COMPILES once erly main carries the new trait (step 3); until
then keep this edit staged on the branch but expect it to be the one
line that does not build against old-erly. To stay green locally during
authoring, point DREAM's erly path-dep at the erly BRANCH temporarily
(see step 1-note), OR author 1b last and validate it only after step 3.

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,                 // NEW
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        let response = match response { /* unchanged */ };
        self.push(HostOp::SpawnReply {
            request_ref: request_ref.clone(),
            requester: requester.clone(),
            response,
        })
    }

**1c. Update the C2 drain arm to use the real requester.**
`crates/dreamvm-sched/src/run_loop/drain.rs:677`: replace the sentinel
`to` / `peer_node` derivation with the threaded requester pid, and delete
the INCOMPLETE-by-design comment block (lines ~666-676):

    HostOp::SpawnReply { request_ref, requester, response } => {
        let peer_node = requester.node().as_str().to_owned();
        let to = requester;            // the real DOP_SPAWN_REPLY `To`
        // ... PendingDistSpawnReply { peer_node, to, request_id: request_ref, ... }
    }

This routes the reply to the requesting node (`requester.node()`) and
names the requester as `to`, which is what `DreamNode::send_spawn_reply`
(`crates/dreamvm-node/src/node.rs:1616`) and the daemon flush
(`flush_pending_dist_spawn_req_replies`, `daemon_cmd.rs:4723`) already
expect from the BEAM-native path (`drain.rs:1280` builds the same struct
from a real `to`).

**1d. Update the conformance subject.**
`crates/dreamvm-node-substrate/tests/conformance.rs:557`: add the
`requester: &ErlRef`->`&Pid` param and pass it through to the Tx. The
erly battery's `reply_spawn_request_returns_ok` already calls the 3-arg
form (`&requester`), so the DREAM subject must match.

**1e. The `SupervisedErpcHost` drive task + supervisor.**
New module `crates/dreamvm-host-runtime/src/erpc_host.rs`, mirroring
`SupervisedCodeHost` (C7) / `SupervisedIoHost` (C8) exactly:
  - `SupervisedErpcHost` -- the `RustProcess` whose `ProcessTable` pid is
    the supervisor; `Drop` closes the inbound channel so the drive loop
    ends. `new` returns `(Self, ErpcHostInbound)`; `start(pid, inbound,
    SubstrateWiring)` registers the host name and launches the drive
    task. Re-export from `dreamvm-host-runtime/src/lib.rs`.
  - The tokio drive task owns the erly `erly-erpc-host-tokio` host and a
    `DreamSubstrateTx`. Inbound `SubstrateEvent::SpawnRequest`s are fed
    to the host's `handle_spawn_request`; the host replies via
    `substrate.reply_spawn_request(&request.ref_, &request.from,
    response)` -> `HostOp::SpawnReply` -> the C2 drain. The host's erpc
    result channel (`{Ref, return|throw|exit|error, V}`) goes out via
    `HostOp::Send` to the requester pid (already the C2 Send path).
  - Add `erly-erpc-host-tokio` as a `dreamvm-host-runtime` dependency.

**1f. Surface inbound dist SPAWN_REQUEST to the erpc host.**
Today an inbound `DOP_SPAWN_REQUEST` becomes `DistEvent::SpawnRequest`
and the scheduler applies it BEAM-natively via
`table.apply_dist_spawn_request` (`drain.rs:1280`,
`router.rs:1578-1631`). For an erpc-targeted request
(`mfa == erpc:execute_call/4`), it must instead be routed to the erpc
host's inbound channel as a `SubstrateEvent::SpawnRequest`. Decision:
the daemon-side spawn-request flush
(`flush_pending_dist_spawn_requests` / the `DistEvent::SpawnRequest`
drain arm) inspects the MFA; an `erpc:execute_call/4` MFA forwards to the
erpc host inbound instead of `apply_dist_spawn_request`. Non-erpc MFAs
stay on the native path unchanged. (The erly host itself refuses non-erpc
MFAs with `system_limit`, so the MFA gate is belt-and-suspenders; the
forward is what makes the reply route through the seam at all.)

**1g. Register the erpc host at boot.** Wire `SupervisedErpcHost::start`
into the daemon boot alongside the file/code/io hosts
(`daemon_cmd.rs`), pidgen + atom-table fed from the shared `Arc`s (the
C6 pidgen fix is a precondition -- confirm `ProcessTable::arc_pid_gen()`
is in place).

Author 1a, 1c-1g first; they build against old-erly. Validate them with
the DREAM path-dep pointed at the erly BRANCH locally (step 1-note) so 1b
+ 1d compile too. Run `just preflight` GREEN on the DREAM branch with the
branch-pointed erly. Do NOT commit a branch-pointed `Cargo.toml`.

**Step 1-note (local validation against the erly branch).** To compile
the 3-arg DREAM side before erly main is flipped, temporarily point
DREAM's erly path-dep at the branch checkout (a local, UNCOMMITTED
`Cargo.toml` edit, or a worktree of erly checked out to the branch).
Revert this before committing -- the committed DREAM `Cargo.toml` must
reference erly main, which only carries the new sig AFTER step 3.

### Step 2 -- the 2-node erpc dist test (part of the C9 commit)

C9 needs a real 2-node differential test (ADR 0008), mirroring the
existing dist-spawn tests
(`crates/dreamvm-acceptance/tests/dist_spawn_link_monitor.rs`,
`crates/dreamvm-node/tests/daemon_spawn_reply_monitor.rs`):
  - Boot two DREAM nodes (or one DREAM + the OTP oracle node per ADR
    0008). Node B runs the erpc host.
  - Node A issues `erpc:call(B, M, F, A)` (which lowers to a
    `spawn_request` of `erpc:execute_call/4` on B).
  - Assert A's `receive {spawn_reply, Ref, ...}` resolves (NOT hangs --
    this is the exact failure Decision 2b kills) and the erpc result
    `{Ref, return, V}` lands in A's mailbox with the correct `V`.
  - The hang-vs-resolve assertion is the regression guard: with the
    sentinel `to`, the reply routes to a non-existent pid on the wrong
    node and A hangs; with the threaded requester it resolves.

Differential anchor: run the same `erpc:call` against the pinned OTP 29
node and assert byte-equivalent reply terms (the ADR 0008 oracle).

### Step 3 -- flip erly main, then land DREAM C9 (the atomic window)

With the DREAM branch authored + green-against-branch-erly, and no other
DREAM agent building:

  a. `cd ~/projects/erly && git checkout main && git merge --ff-only
     feat/spawn-reply-requester-pid` (ff is available -- step 0). erly
     main now carries the 3-arg trait. `cargo test --workspace` green on
     erly (it was green on the branch).
  b. Revert the DREAM `Cargo.toml` branch-pointer (step 1-note) back to
     erly main. The DREAM workspace now builds against new-erly with the
     3-arg impls already in place (1b, 1d).
  c. `cd <dream> && just preflight` -- the FULL sweep must be green:
     fmt, build, clippy, `cargo test --workspace` (incl. the step-2
     2-node test), check-layers. This is the single green `cargo test
     --workspace` the atomic landing must produce.
  d. Commit the DREAM C9 chunk (one cohesive commit; cross-crate is the
     exception ADR-0015-C9 justifies: host_op + lib + drain + conformance
     + host-runtime + daemon + the test all move together because the
     trait widening forces it). Update `docs/crates/dreamvm-node-substrate.md`
     + `dreamvm-host-runtime.md` scope docs and tick ADR 0015's C9 in the
     chunk sequence.
  e. Push erly main and DREAM main. Order: push erly FIRST (so CI's
     DREAM build resolves the new erly), then DREAM. On GitHub Actions
     (the CI host) the DREAM workflow checks out erly main, so erly must
     be on the remote before the DREAM run starts.

### Step 4 -- merge-order invariant (the green guarantee)

The only globally-green states are:
  - START: erly main (2-arg) + DREAM main (2-arg impls)  -- today.
  - END:   erly main (3-arg) + DREAM main (3-arg impls + C9 host).

Every intermediate state is red on the DREAM full-workspace build. So:
  - Never push erly main's trait change without the DREAM C9 commit
    ready to push in the same session.
  - Never let another DREAM agent run `cargo build --workspace` between
    erly main's flip and DREAM C9's push (it would hit the broken
    intermediate). Hold the orchestrator's exclusive-build window.
  - If the push must abort after erly main is flipped, REVERT erly main
    (the ff is trivially reversible to `e054195e`) rather than leave the
    DREAM build broken on the shared remote.

## Files touched (DREAM C9 commit)

- `crates/dreamvm-node-substrate/src/host_op.rs` -- `SpawnReply.requester`.
- `crates/dreamvm-node-substrate/src/lib.rs` -- 3-arg
  `reply_spawn_request` impl.
- `crates/dreamvm-node-substrate/tests/conformance.rs` -- 3-arg subject.
- `crates/dreamvm-sched/src/run_loop/drain.rs` -- real-requester drain arm
  (delete the INCOMPLETE-by-design block).
- `crates/dreamvm-host-runtime/src/erpc_host.rs` (new) + `lib.rs`
  re-export + `Cargo.toml` dep on `erly-erpc-host-tokio`.
- `crates/dreamvm-cli/src/daemon_cmd.rs` -- erpc-MFA spawn-request
  forward + erpc host boot registration.
- The 2-node erpc dist test (acceptance or `dreamvm-node` tests dir).
- Scope docs: `docs/crates/dreamvm-node-substrate.md`,
  `dreamvm-host-runtime.md`; ADR 0015 C9 tick.

## References

- erly branch `feat/spawn-reply-requester-pid` commit `01d66477`
  (cross-repo reference); erly ADR 0035 amendment; trait at
  `erly-node-substrate/src/substrate.rs` (3-arg `reply_spawn_request`);
  erpc host call sites `erly-erpc-host-tokio/src/host.rs` (`&request.from`).
- DREAM ADR 0015 Decision 2b + chunk sequence (C7 io/code shape, C9 erpc).
- `crates/dreamvm-node-substrate/src/{host_op,lib}.rs` (Tx + HostOp).
- `crates/dreamvm-sched/src/run_loop/drain.rs:677` (the C2 SpawnReply arm)
  + `:1280` (the BEAM-native PendingDistSpawnReply builder to mirror).
- `crates/dreamvm-process/src/table.rs:488` (`PendingDistSpawnReply`:
  `peer_node`, `to`, `request_id`).
- `crates/dreamvm-node/src/node.rs:1616` (`send_spawn_reply`),
  `daemon_cmd.rs:4723` (`flush_pending_dist_spawn_req_replies`),
  `:4644` (`flush_pending_dist_spawn_requests`).
- `crates/dreamvm-host-runtime/src/{code_host,io_host}.rs` (the
  SupervisedErpcHost shape to mirror).
- `crates/dreamvm-distribution/src/router.rs:1578` (inbound
  `DistEvent::SpawnRequest` -> native `apply_dist_spawn_request`, the
  path the erpc-MFA forward diverges from).
- Existing 2-node dist tests:
  `crates/dreamvm-acceptance/tests/dist_spawn_link_monitor.rs`,
  `crates/dreamvm-node/tests/daemon_spawn_reply_monitor.rs`.
