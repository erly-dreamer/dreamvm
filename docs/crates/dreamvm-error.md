# dreamvm-error

Busy-port retry carries only the original selected send attempt's generation
and instruction position through the existing resume protocol. It grants no
new target authority. The interpreter qualifies that exact holder before
releasing its unsent request back to ordinary dispatch.

Layer: 5

`dreamvm-error` defines BEAM exception metadata and the selected native
continuation protocols shared by the process, interpreter, scheduler, and BIF
layers. It performs no I/O or scheduling. The process and scheduler own the
actual heap, mailbox, and dispatch loop.

The module-tracer qualification protocol is nonterminal. Its scalar progress
answer names no permission: the exact yielding wrapper and current option
must retain the scheduler's callback cohort until the selected target request
owns it. Producer acceptance remains restricted until that consumer joins.

## Exception ownership

`ResidentException` is the process-local exception holder. Its required reason
and optional stacktrace values occupy one fixed inline array of
owner-qualified `ExecutionWord` slots. `OwnedExceptionTermLayout` names every
live role in order. The complete `RootInventory` visitor is the only consumer
that may borrow those slots, and the holder exposes no raw word or root slice.

`OwnedException` is the move-only transfer form. It joins class, OTP `freason`
flags, stack metadata, and the same role schema to one validated
`OwnedTermCohort`. Construction rejects a cohort whose arity differs from the
schema. Installation consumes the cohort and scalar metadata together so a
caller cannot publish exception fields through separate heap transactions.

`ResidentExceptionInstallMetadata` defines allocation-complete schemas for
selected terminals. These cover named stateless BIF errors, `error/2,3`
argument and EEP-54 metadata, `function_clause`, re-raise with a supplied
trace, local-fun `undef`, bit-syntax failures, map failures, and native resume
failures. The scheduler joins every retained role to the process's complete
root inventory before publication. A failed build leaves the prior resident
state intact.

A value-only user raise uses its original argument word directly from the
stateless call holder. The holder is already in the complete running root
inventory; the exception joins that same owner before the call retires. The
single `Value` role is checked before installation, so `error/1`, `throw/1`,
`exit/1`, and value-only `error/2,3` retain their OTP class and flag metadata
without a fallible one-element tuple build. Raises with displayed Args or
EEP-54 information still use the multi-role installation transaction.
Accepted dynamic tail calls omit the discarded raise-site frame; direct
raise BIF calls retain it. The original retained instruction supplies this
distinction before metadata installation, independent of the frame name.

The crypto private-NIF schema retains the structured raw reason and exact
original argument frame. The same four-role installation serves stateless
pkey calls and yielding hash calls before `crypto.beam` translates their
source metadata to the public error shape.
For a local NIF-start intercept, the interpreter's current frame is the
private stub, so installation omits it behind the synthetic private frame.
An external call retains its Erlang caller frame.

The inactive `erlang:memory/1` improper-tail terminal accepts one retained
tail and a closed nine-value memory record. Refusal leaves both available for
retry. Its destination qualifies the original BIF and captures the private
`memory_1/2` frames with the live caller; the protocol accepts no caller
supplied frame or resident word.

`ExceptionFlags` preserves OTP's packed class-independent flags and reason
code index. Named constructors on the install metadata preserve OTP's reason
codes; generic fresh reasons retain the appropriate error, exit, or throw
flags. A contained Rust panic is an ordinary catchable error. OTP's panic bit
still denotes uncatchable process termination.

`StackTrace` holds at most eight most-recent-first typed frames, matching
OTP's default. The interpreter builds BEAM-visible frames from the live call
stack. `CatchFrame` records labels and stack or heap watermarks for unwinding;
this crate does not unwind.

The retired `Exception`, `OffHeapException`, and process-arena `Term` transfer
forms are absent. They cannot provide a second exception authority beside the
resident holder and detached cohort.

## Suspended native work

The yielding byte-input projection returns immutable byte custody independent
of its resident root and scope. A destination may decline unsupported sources;
the continuation keeps its original root for the existing copying path. The
carrier supplies no term projection or heap authority. The borrowed direct
decode hook marks Returned only after destination publication. Validation
errors leave the context active for its ordinary exception terminal. Capacity
retry retains the original input role and requests scheduler service without
claiming a return or introducing a second setup charge.

The yielding ETF decode options retain explicit caller size and depth bounds
as scalar metadata. Their defaults impose no policy ceiling; the decoder
retains its checked wire lengths, storage refusal and per-resume work limits.

`TrapCompletion` has one completion shape:

```text
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

A `ResumeRecipe` owns typed plain data and may own exact detached resources,
`DetachedTerm`, `OwnedTerm`, or `OwnedException`. It consumes itself under a
single-use `ResumeContext`. The context can return a detached or owned value,
install a prepared result build, or raise an owned exception. The scheduler
imports the value under the destination's complete root inventory. Failed
installation publishes no partial register or exception holder.

`resume::return_detached`, `return_owned`, `return_build`, `return_tuple`,
`return_list`, `raise_owned`, and `raise_build` are small consuming adapters to
those terminals. They retain no process word, heap capability, or alternate
completion state. The context's terminal latch records an attempted failure
before installation and a committed return or raise afterward. Completed
asynchronous work can travel through `resume::with_reductions`. Its scalar
charge accumulates in the same context and is consumed by the scheduler for
the exact resumed process, including installation refusal or recipe unwind.
Future polling carries no thread-local process cost.

A successful-return receipt uses `resume::with_return_reductions` on the
genuine operation's recipe. Its existing terminal latch controls charging,
including unwind after a published result. Refusal preserves the actual retry
recipe and unspent receipt in the same wrapper allocation. Cancellation drops
that original recipe; a synthetic close and its retries cannot inherit the
abandoned operation's Return. Zero adds no wrapper allocation. The unconditional
completed-work adapter retains its existing failure and unwind semantics.


`YieldingBifStart` admits a scalar or host-owned `YieldingBifSeed` and binds
its declared source values to opaque `YieldingRootId` values. The interpreter
owns the generational root slab. A `YieldingBifContinuation` retains scalar
state, host buffers, and root IDs. It requires `Send`, but not `Sync`, and owns
no resident roots, heap capability, or retained projection. Moving the
continuation grants no access to its process-owned slab. After a complete
resident transfer, the destination scheduler opens a fresh context under the
canonical RunLease; the prior context and its lexical views do not move.
The continuation operates through one nonescaping
`YieldingResumeContext`. Projection, comparison, retained-root builds,
returns, and raises are purpose-bound operations on that context. Exact root
ordering completes synchronously through the original immutable owner loan;
local scratch refusal stays typed and no comparison state or child roots are
retained. The independent bounded semantic-pair operation keeps its existing
map/list and hash consumers. A CPU-only
yield stays runnable; a completed projection may transfer host-owned work to
one cancellable asynchronous trap.

A closed `RegexGlobal` terminal instead transfers the original invocation to
its loaded BEAM trap export. The request carries only root IDs for the subject,
compiled pattern and options tuple. It names no caller-selected MFA and keeps
no parent continuation around the helper. The destination qualifies the exact
native provider, reserves its argument and return boundaries, then retires the
yielding body after publication. A prepublication refusal retains that body
and root inventory for retry. A module-load stop instead retains the published
request in the existing stateless holder under its closed `RegexGlobalTrap`
purpose; that holder owns the arguments until the loaded helper consumes them.
Capacity-checked root builds pass the same sealed plan to the destination for
both admission and installation. A declined group publishes no root and asks
the original scheduler to collect before retry. Only consecutive successful
checked publications share an occupancy interval. Every ordinary context
operation, including a failed projection or build, ends it; a fresh resume
starts another interval. Unsupported destinations report a typed invariant
failure rather than accepting unqualified capacity.
The original start recipe may author a scalar private-trap arity. Its inert
transfer preserves that datum with the same seed. The interpreter exposes it
to scheduling observations only after a successful active yielded slice;
neither admission nor observation invokes another producer callback.
An opened map snapshot retains its consumer's order contract in the existing
resident snapshot holder. Small-map enumeration requests exact-key order;
large unordered enumeration requests representation order before its final
routing-hash and collision ordering. Canonical merge construction requests
representation order and performs its own final key ordering. The order
survives yielding and collection without
adding a map owner or changing root retirement.
An owned return envelope imports one canonical `OwnedTerm` as its sole
`ExistingRoot` role. Refusal restores the active context so the continuation
can retry from a retained immutable source without redoing its prior effect.

The closed crypto hash failure purpose includes one-shot `hash_nif/2` and
streaming private NIFs. Its scalar variant supplies pinned OTP `hash.c`
metadata; the scheduler joins the original argument roots and private-NIF
identity before publishing the structured reason and top frame.

`DeferredMessageBuilder` is a separate process-owned protocol for payloads
built in the receiving mailbox residency. Selected builders expose their
actual `ExecutionWord` fields through an exact root visitor, and the signal
drain publishes a completed message at the original arrival position. It is
not an async future or a detached Fragment owner. Builders require `Send`,
without `Sync`, and retain no lexical heap capability. The same original
boxed builder and scalar slice progress may travel only with the complete
resident and its exact original heap installation. Retained execution words
remain in the existing process inventory; moving their bits grants no root,
projection or execution authority.

## Mailbox await

`MailboxAwaitStart` and `MailboxResumeRecipe` retain watched reference
identities, deadline and cleanup authority, and one move-only recipe while a
process is parked. The recipe has no mutable process-word roots. Resolution
consumes exactly one matched message, timeout, or interruption under a
`MailboxResumeContext`. Match, cancellation, process exit, and failed install
retire each resource exactly once. A prepublication retry retains the intact
request; a committed terminal cannot be replayed.

Selected `prim_file:list_dir/1` uses the yielding-to-trap form. Its
`PrimFileListDirResumeRequest` carries rootless filename warnings and one
return-plan source. One destination prepares and publishes the complete
warning-and-return transaction or retains the intact request for retry. The
filesystem operation is never replayed on destination refusal.

Selected `erl_prim_loader:get_file/1` and `list_dir/1` use the same one-shot
boundary for an uncommon POSIX error. `LoaderFileResumeRequest` retains the
rootless report description and the bare `error` return plan. The destination
prepares the registered-logger event and caller return before publishing
either. A prepublication refusal retains the complete request without
repeating the host operation. The report description names the exact loader
operation, so retry cannot change `list_dir` into `get_file`.

## Boundaries and verification

The application authoring API remains the typed `#[bif]`, codec, `TermRef`,
and `OwnedTerm` surface. These internal protocols do not expose resident
words or roots to native authors. Selected exception and continuation tests
check role order, complete root visitation, single-use terminals, and resource
retirement. Real `.beam` differential oracles in runtime crates check the
BEAM-visible error, stacktrace, mailbox, and yielding behavior.

Unpublished yielding seeds obey the same internal rootless ownership contract
as continuations: `Send + 'static`, without `Sync`, heap ownership, projection
or mutable root authority. `YieldingBifStart` retains its ordinary thread-bound
qualification. Its inert move-only custody carries the exact seed and exposes
no selection or bind operation. The complete stopped interpreter recovers the
original start after installation of its unique original heap; binding then
uses fresh destination root IDs under the canonical RunLease. This changes no
application authoring API or accepted BEAM continuation behavior.

The yielding ETF protocol retains native-record values by definition ordinal,
not field name. The original destination validates the index and returns an
ordinary root ID; source words remain with its existing root owner. Named
language record access is separate from this enumeration contract.

The yielding context's `reductions_remaining` projection reads the running
owner's actual nonnegative call allowance without qualifying a term or taking
a heap movement claim. It retains the scalar read's active-interval checks.
Destinations without that running-owner boundary return a typed refusal. A
consumer that privately slices one logical OTP invocation retains its receipt
across slices rather than treating scheduler slot refills as new work budgets.

`YieldingBifStep::BudgetExhausted` ends a logical OTP allowance or a full
private physical quantum. The running scheduler charges its completed receipt
once, surrenders residual physical allowance through the existing virtual
reduction adjustment, and restores the original continuation for ordinary
schedule reentry. A private physical quantum may carry zero public reductions;
shorter private slices retain `Yielded`. This prevents a physical refill from
authorizing a second logical invocation in the same slot. Non-running consumers reject
this disposition as a typed unsupported boundary. Terminal completion keeps
its ordinary completed receipt even when its final phase exhausts allowance.
