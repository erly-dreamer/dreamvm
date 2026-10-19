# dreamvm-bif-lists

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-lists` owns selected lexical list BIF admissions and bounded
CPU continuations. Its rows cover `lists:member/2`, `keyfind/3`,
`keysearch/3`, `keymember/3`, `reverse/2`, `seq/2,3`, and
`subtract/2`. Other list functions execute from
loaded OTP `lists.beam` or another native owner.

The crate is sans-I/O and has no scheduler, process heap, loader, or
code server. Application code calls Erlang's `lists` module rather
than these Rust integration types.

The lexical inventory is unconditional; the crate exposes no migration selector.

## Resident continuation boundary

The `#[bif]` macro installs each lexical row in the
`dreamvm-bif-traits` inventory. An admission returns
`YieldingBifStart`; its seed declares argument and nil roots. The
interpreter binds those roots to generational `YieldingRootId`
values in its process-owned slab. Only occupied slab slots enter the
complete `RootInventory`.

Each resume call receives a `YieldingResumeContext`. Its
purpose-bound operations pop list cells, inspect tuple elements,
compare roots under exact or numeric-equivalent equality, hash roots,
and atomically build replacement or return terms. A continuation
retains root IDs and scalar host state, never a raw execution word or
owning `Term`. Root publication and failure rollback stay with the
interpreter's process heap.

The continuation holds its cursor across a scheduler yield and
charges only work committed in the current slice. `member/2`
uses OTP's 16 cells per reduction, the key-search family uses its
bounded scan, `reverse/2` uses 40 cells per reduction, and `seq/2,3`
uses bounded stdlib loop calls. `subtract/2` retains its explicit stages
across turns. These bounds prevent a long list
from monopolizing a scheduler slot.

Sequence stages each original four-, two-, or one-element loop group as one
sealed plan before checking heap capacity. Its complete quantity includes the
actual normalized integer boxes as well as conses. The same plan publishes
once after admission; refusal leaves the original cursor, accumulator root and
group reduction unchanged. A three-element remainder still executes a
two-element group followed by a one-element group. This bounded construction
consumer does not qualify every cold family or the complete max-heap policy.
The original small and boxed-boundary churn controls agree with pinned OTP.
That result does not establish OTP's arithmetic heap-fragment publication
before the list group's contiguous heap check.

## Semantics

Behavior follows the OTP version pinned in `mise.toml`.
`member/2` and subtraction use exact `=:=` equality. The key-search
family follows `erl_bif_lists.c::keyfind`: when the search key is a
canonical 60-bit signed small integer, OTP casts it to `double` and
matches tuple elements using exact term equality first and lossy float
equality against float elements; otherwise it uses numeric-equivalent
`CMP_EQ` (`==`). A key-search match returns the original tuple or its
OTP wrapper; a miss returns `false`. Key positions must be positive
integers within pinned 64-bit OTP's canonical small-integer range, at
most `2^59 - 1`. Larger integers, zero, and non-integers raise `badarg`
before scanning the list. Admission uses the original qualified scalar
projection and retains the existing seeded continuation and error
mapping.

`reverse/1` executes the real OTP BEAM wrapper, including its short-list
clauses and nested call to `reverse/2`. Minimal runtimes using that wrapper
must admit `lists.beam` or supply an OTP code path, as for other BEAM library
functions. There is no duplicate native `reverse/1` admission: local tracing
observes the wrapper's actual nested call and continuation. `reverse/2`
preserves its supplied tail
and raises `badarg` when the copied spine becomes improper.
`seq/2,3` accepts bignum endpoints and increments; its length is
bounded by the number of generated elements rather than endpoint
magnitude. Immediate-only construction requires both the original first and
actual last generated value to fit canonical fixnums. An i64 endpoint outside
that range uses the existing bignum builder, while the immediate continuation
can retain an i64 increment. The real `lists_sequence_boundaries` differential
covers positive and negative singleton and crossing results, signed-i64 edges,
and a large increment whose actual last value differs from its bound. `suffix/2` executes OTP's real wrapper: it validates the list
length before the suffix length, selects the original tail through
`nthtail/2`, then compares it exactly. The bounded native `length/1` and
ordinary BEAM recursion preserve scheduler progress. As with `reverse/1`,
minimal runtimes must admit `lists.beam` or provide an OTP code path.
`subtract/2` removes the right-hand multiset from the
left in original order.

Check pinned OTP source for guard order, exception class, and
reduction behavior before changing one of these paths. A direct
Rust equality or a neighboring BIF is not sufficient precedent.

The private direct `small-seq-admission` comparator reads physical small
operands in their original argument order and falls back at the first other
shape before projecting later operands. Widened count arithmetic may select
the unchanged Small continuation; arbitrary-precision admission, error kinds,
root seeds and grouped-loop charges remain unchanged. Extra branches and
projection work on general inputs require measured controls. It adds no public
API or retained state, and is not a selected policy.

The independent private `subtract-retire-roots` comparator releases a duplicate
RHS head seat after its exact-equality match and releases a representative seat
before its last removal count reaches zero. Stable RHS indices and the existing
positive-count guard preserve later lookup. Original argument roots still own
the input graph, and slab capacity does not shrink; this is a root-occupancy
tradeoff with extra release/branch work, not a graph-memory saving claim. It is
not a selected policy.

## Verification

The selected library tests enumerate the lexical inventory and
exercise root-only admissions. Full-VM real BEAM tests in
`crates/dreamvm/tests` cover scheduled resumption, late matches,
improper tails, sibling progress, and exceptions. The committed
`tests/oracles/lists_oracle.toml` holds pinned OTP outputs; the
test harness also uses its higher-order rows with real closure
fixtures. The direct `BifTable` tests and benchmark belonged to the
retired owning-term callback and have been removed.

Use the relevant real BEAM differential when an OTP-visible list
behavior changes. Keep the list fixture and oracle data independent
of the implementation's continuation layout.

## Dependencies

`dreamvm-bif-traits` and `dreamvm-bif-macro` supply lexical BIF
admission; `dreamvm-error` supplies the yielding protocol;
`dreamvm-term` supplies typed resident term projections;
`erly-symbols` supplies canonical atoms; and `num-bigint`
supplies bignum sequence state. The interpreter and scheduler
consume this crate but must not become its dependencies.
