# Message-copy / boxed-term alloc churn on the process rows, 2026-07-10

Lane M (wave-3 #21). Lever: the term copy / boxed-alloc / free churn on the
`ring` + `gen_server` process rows -- the ~10% of `ring` lane W's fp profile
attributed to `deep_copy_word` + `Rc::drop_slow` + `malloc` + `Term::clone/drop`,
now the measured biggest fish on those rows.

## DESIGN -- fresh profiles + decomposition (written before code)

Slot-1 binary, `unsafe-jit` + `unsafe-arena` defaults, toolchain 1.94.0.
`perf record -e cycles:u --call-graph fp` on a loaded box (sibling lanes
building), self% (`--no-children`). Rows: `ring 1000 50000`, `gen_server`
(`ping_pong_bench:run/1 100000`), `mutual mf(32)` control. Correctness verified
each build: ring->50, gen_server->100000, mutual->2178309.

### ring 1000x50000 (self%, top term-family rows)

| symbol | self% | reading |
| --- | ---: | --- |
| run_one_with_same_process_continuation | 11.1% | scheduler (not this lane) |
| Dispatcher::run_slot | 10.5% | interp dispatch (not this lane) |
| op_send | 4.3% | send seam (deliver + the sender clone) |
| Term::drop | 3.8% | drop of sender clones + consumed mailbox msgs |
| Term::clone | 3.8% | peek clone (needed) + **sender-side send clone (churn)** |
| Rc::drop_slow | 2.6% | **free of the copied boxed tuple** |
| tagged::view | 2.2% | classify/projection (deep_copy walk + matching) |
| malloc (libc) | 1.5% | **fresh Rc<Boxed> alloc of the copied tuple** |

Term family total ~= 13%. `deep_copy_word` itself is sub-1% -- the copy WALK is
cheap; the cost is the **boxed Rc alloc/free** + the refcount churn around it.

### gen_server ping_pong_bench:run/1 100000 (self%)

| symbol | self% | reading |
| --- | ---: | --- |
| run_slot | 16.5% | interp dispatch (the $gen_call bytecode) |
| Term::clone | 5.6% | send clones + ref/pid clones |
| run_one_with_same_process_continuation | 4.6% | scheduler |
| Term::drop | 3.6% | drops |
| Rc::drop_slow | 3.5% | boxed frees |
| tagged::view | 2.5% | classify |
| tagged::clone_boxed | 2.3% | **deep-copy of Ref/Pid boxes in the $gen_call envelope** |
| demonitor_impl + SignalDispatch::demonitor | 2.8% | **$gen_call reply-demonitor lifecycle** |
| monitor_setup | 1.4% | **$gen_call alias-monitor setup** |
| BuildHasher::hash_one (x2) | ~2.0% | monitor/alias table hashing |
| AliasRegistry::get | 1.0% | alias resolve on reply |
| SmallVec drop | 1.2% | tuple-elem smallvec drop glue |
| malloc | 1.0% | boxed alloc |
| deep_copy_word | 1.0% | copy walk |

Two families: **term copy/alloc/free ~18%** (clone+drop+view+clone_boxed+
deep_copy+Rc-drop) and the **$gen_call monitor/alias/ref machinery ~9%**
(monitor_setup + demonitor + hash + alias-get). The scheduler-seam residual lane
W measured is gone-to-machinery, exactly as R2c/lane W predicted.

### Named sub-levers (adjudicated)

**S1 -- batched size-then-bump copy into the receiver's arena.**
Already done for the shape that can use it. `copy_message_home` copies into the
receiver's young `Region` (`Arena::for_region`) under the default on-heap msgq;
`deep_copy_word` bumps cons cells straight into that region in a single forward
walk (OTP's `copy_struct`). The residual `malloc` is the **boxed payloads**
(`Rc::new(Boxed::…)`), which do NOT bump the arena -- they go to the global
allocator. So "single-walk bump copy" is already the cons story; the malloc that
remains is structural (boxed payloads are `Rc`, not arena-resident). See S4.

**S2 -- small-message inline shape.** Already done (arc A). `Boxed::Tuple` backs
elements with `SmallVec<[Term; 4]>`, so the ring `{token,K}` and the gen_server
2/3-tuples store elements INLINE in the `Boxed`; there is no separate `Vec`
alloc, only the one `Rc<Boxed>` alloc. Nothing to reclaim here.

**S3 -- sender-side redundant message clone (THIS LANE, sub-lever A).** Every
send hands an OWNED `Term` to a deliver seam that only ever DEEP-COPIES the
message (`copy_into(&self)` -> fresh box in the receiver) and drops the owned
copy. The sender's term lives on (op_send returns it in x0; the send BIF returns
it), so the send clones purely to satisfy the owned-`Term` signature -- a boxed
`Rc` bump + matching drop per send, pure churn. Worse, the `erlang:send/2,3` BIF
clones TWICE (`route_send` then the BIF `deliver_send` helper). The whole
delivery chain (`try_deliver_local_pid_user_fast`, `deliver_send[_prio]`,
`deliver_to_local_pid_routed`, `send_msg_token_prio`, `copy_message_home`) is
borrow-only; threading `&Term` removes the churn. This is the message-payload
twin of lane W's proven pid-borrow lever (borrow the running pid instead of
cloning it per receive op). LOW risk, compiler-enforced.

**S4 -- boxed-payload allocation pool (biggest fish, DEFERRED, see leads).**
The irreducible per-message cost under the current design is one `Rc::new(Boxed)`
+ one free per boxed term copied (ring: 1/hop; gen_server: ~6/round-trip -- the
3-tuple, the {From,Ref} 2-tuple, the Ref, the Pid, then the reply 2-tuple + its
Ref). That is `malloc` + `Rc::drop_slow` + the bulk of `clone_boxed`. Collapsing
it needs a recycling slab for fixed-size `Rc<Boxed>` blocks (the boxed analogue
of `cons_pool`), NOT reachable as a safe increment in this lane -- see Leads.

**S5 -- $gen_call monitor/alias/ref machinery (gen_server-specific, evaluated).**
The ~9% monitor/alias/hash cluster is the alias-monitor lifecycle OTP's gen.erl
drives per call. Reference (`~/github/erlang/otp/lib/stdlib/src/gen.erl`
`do_call`): `monitor(process,Pid,[{alias,reply_demonitor}])` + send + receive +
implicit demonitor-on-reply. OTP pays the same machinery, so parity here is
"as cheap as OTP", not "eliminate it". Investigated for a CONTAINED DREAM-only
redundancy (double lookup / avoidable hash / avoidable ref box) -- findings below.

## RESULTS

Base = slot-1 tip `062dfa95`; measurement = median-of-N and interleaved A/B,
`perf stat -e instructions:u`, slot-1 CLI binary (`-p dreamvm-cli`, unsafe
defaults). Correctness re-verified each build (ring->50, gen_server->100000,
mutual->2178309).

### Sub-lever A -- borrow the message across the send seam (LANDED, KEEP)

| row              | base 062dfa95 | A (borrow) | delta   |
| ---------------- | ------------: | ---------: | ------: |
| ring 1000x50000  |   629.66M     |  628.59M   | -0.17%  |
| gen_server 100000|  10.043B      | 10.039B    | -0.04%  |
| mutual mf(32)    |   423.54M     |  423.48M   |  ~0     |

Interleaved A/B on ring (6 pairs): base 629.64-629.68M, A 628.50-628.64M --
A is below base on EVERY pair by ~1.05M, far outside the ~100K run-to-run
spread. So the ring win is REAL, just small; gen_server + mutual are noise.

**Why small.** Under arc A a process-local message box is a NON-atomic `Rc`,
so the sender-side clone + drop this lever removes is a load-add-store on a
cache line the deep-copy just touched -- nearly free, no atomic RMW. (Contrast
lane W's caller-pid borrow, which removed an ATOMIC `Arc<str>` node-atom bump
per receive op and got -1%.) KEEP anyway: it is real, reproducible, zero-risk,
makes the delivery seam honest (it only ever deep-copies, so it should borrow),
and composes with a future boxed pool where every avoided box-header touch
matters more.

## S4 is the real fish, and the copy is IRREDUCIBLE (so the answer is a POOL)

The dominant process-row cost is the fresh `Rc::new(Boxed)` + matching free per
boxed term copied (ring: `malloc` 1.5% + `Rc::drop_slow` 2.6%; gen_server: same
+ `clone_boxed` 2.3% for the envelope's Ref/Pid boxes). Two ways to attack it,
both adjudicated:

**(a) Skip the copy -- share the sender's box (Rc bump, not fresh alloc).**
UNSOUND. A boxed payload is `Rc`-managed (not arena-resident -- only cons cells
bump the young `Region`), so a box with NO reachable cons WOULD survive the
sender's GC by refcount, and sharing it same-thread looks safe. But the
receiver process can MIGRATE to another scheduler thread (R6 serving) while the
sender still holds its reference on the original thread -- a cross-thread alias
of a NON-atomic `Rc`, a data race + the arc-A UAF class the stewardship docs
forbid. Making the shared box atomic (`Arc`) to fix that regresses the whole
intra-process clone/drop hot path (atomic RMW on every clone) and violates arc
A's "process-local boxes are non-atomic" premise. So the deep-copy is
load-bearing: it is what makes the receiver's message independent of the
sender's collectable heap AND thread. This is WHY OTP copies too.

**(b) Keep the copy, RECYCLE the allocation -- a boxed slab pool.**
The viable structural win. `Rc<Boxed>` is a FIXED-size block, so a thread-local
slab pool with a cross-thread-safe reclaim -- the exact shape `cons_pool`
already implements for cons cells -- would collapse the libc `malloc`/`free`
traffic into a free-list push/pop, keeping copy + refcount semantics intact.
NOT reachable as a safe increment in THIS lane: std `Rc`'s `drop` frees through
the global allocator and `Rc::new_in` (custom allocator) needs `allocator_api`
(unstable on the 1.94.0 stable toolchain), so pooling requires REPLACING std
`Rc`/`Arc` for boxed with a hand-rolled pooled refcount (touching `boxed_alloc`
/ `boxed_take` / `boxed_clone_word` / `boxed_ref` / the arc-A atomic split /
off-heap detach) -- a multi-day lane with a full ASan matrix, on the arc-A UAF
knife-edge. It is its own lane, and it is the highest-value process-row perf
item left.

## S5 -- gen_server monitor/alias machinery: parity, no clean win

The ~9% monitor/alias/hash cluster is OTP-faithful `$gen_call` work
(`gen.erl do_call`: alias-monitor setup + resolve + reply-demonitor). Checked
for a contained DREAM redundancy:
- The reply path resolves the alias ONCE (`resolve_alias`); `is_priority_alias`
  is short-circuited behind `priority &&` (a plain `!` reply is not priority),
  so there is NO double lock/lookup to collapse.
- `AliasRegistry` is `Arc<RwLock<_>>` because an alias must resolve node-globally
  across schedulers (K-A chunk 5e). At N=1 (`dreamvm run`) the `RwLock` is
  uncontended overhead, but special-casing N=1 would optimize only the harness,
  not the production N>cores daemon -- the exact misleading-benchmark trap lane
  B's docs warn against. Left alone.
- `clone_boxed`'s Ref/Pid cost is the identity-type node-atom `Arc<str>` bump;
  reducing it means changing `erly_symbols::Ref`/`Pid`'s node representation --
  forbidden (ADR 0004, identity lives in erly-symbols, do not fork).

## Leads

1. **Boxed slab pool (S4b) -- THE process-row win.** A `cons_pool`-analogue
   fixed-size recycling slab for `Rc<Boxed>` blocks, replacing std `Rc`/`Arc`
   for boxed with a pooled refcount. Collapses `malloc`/`Rc::drop_slow` across
   ring + gen_server + the mix-compile macro row (which is the same term-churn
   seam, ~9% malloc + ~15% Term family). High value, its own lane, full ASan.
2. **Caching global allocator experiment (fast, LOW-risk, safe capture).**
   A `#[global_allocator]` swap to mimalloc/jemalloc pools the fixed-size
   `Rc<Boxed>` blocks in per-thread heaps and would capture most of S4b's win
   with a ONE-LINE change + a dep -- no term-layer risk, trivially reverted.
   Not testable here (crate not cached offline). Recommend the team run it as
   the cheap first cut before committing to the hand-rolled pool: measure
   ring/gen_server/mix-compile, and if it lands most of the win, S4b may not be
   worth the arc-A risk at all.
3. **op_send view-collapse (minor, adjacent).** `op_send` calls `to_term.view()`
   three times (Port / Atom / Pid) and computes `target_was_atom` EAGERLY though
   it is only read on the badarg error path. Collapsing to one view + lazy
   atom-check is a sub-0.2% send-dispatch tidy, noted not taken (out of the
   message-copy remit, not worth the churn on its own).

## Verdict

Sub-lever A KEEPS (small, real, zero-risk, honest seam). The lane's nominal
target -- the removable copy/clone churn -- is genuinely small under arc-A's
non-atomic `Rc`; the process-row term cost is dominated by the IRREDUCIBLE
boxed alloc/free, and the real win is recycling that allocation (S4b pool /
lead 2 allocator), not eliminating the copy (unsound under migration). That is
the evidence-backed shape the BREAKTHROUGH WATCH asked for.
