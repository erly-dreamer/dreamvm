# erly - agent bootstrap

Read `README.md` for the project overview, ecosystem map, and
positioning. Read `CONTRIBUTING.md` for dev environment setup,
gates, commit conventions, and the documentation voice guide.

This file covers agent-specific operational guidance: the working
loop, stewardship disciplines, decision-making, and common
pitfalls.

## To make progress on erly right now

After this file, read `docs/process/bootstrap.md` for current-
state orientation: project posture, the foundation-buildout
state, environment prerequisites, and pointers into the rest of
the doc tree. Then `docs/process/loop.md` for the working loop
(question-driven reflection, routing to durable destinations) and
`docs/process/plan.md` for the current *Now* item. The loop and
plan target tight length budgets so they get read end-to-end.


## Stewardship

Read `docs/stewardship/README.md` for the full index. The short
version: layered architecture (enforced by `cargo xtask
check-layers`); sans-io foundations; identity types in
`erly-symbols`; per-crate scope docs required; differential
testing against OTP for format and protocol crates. Use
`docs/stewardship/triage.md` when the answer is not self-evident.

## Re-grounding

Context fades during long sessions or after compaction. When you
catch yourself unsure about a type signature, a convention, or
why a decision was made, re-read the relevant doc rather than
guessing. Use the reading order above, focused on the active
crate's scope doc and the specific design doc or source file you
are about to touch. A few seconds of re-reading prevents
expensive mistakes.

## Common pitfalls

- **Adding salsa to a foundation crate.** Salsa is opt-in via
  adapter crates. Foundation crates are pure data + parsers.
- **Adding tokio / async-std to a foundation or protocol crate.**
  Banned in those tiers; runtime choice belongs to the
  application.
- **Defining a parallel atom / module / term type.** Identity
  types live in `erly-symbols`. If yours does not fit, update
  `erly-symbols`.
- **Redefining the blocking `Adapter` trait per crate.** The
  trait is canonical at `erly-erldist` (sans-io tier) next to
  the `DistMessage` / `DistEvent` types it returns. Concrete
  impls live in `erly-erldist-blocking::DistConnection`
  (plaintext) and `erly-erldist-tls-blocking::TlsDistConnection`
  (TLS). New phase-9.5 wrappers should
  `pub use erly_erldist::Adapter;` rather than redefining the
  same shape locally.
- **Putting a runtime-specific surface (blocking or tokio) into
  a sans-io codec crate.** Per ADR 0029 (broadening ADR 0017),
  every capability ships as three crates: sans-io codec,
  `-blocking` client, `-tokio` client. The codec stays
  runtime-neutral; runtime-specific code lives in the client
  crates. Same discipline applies to the host crates:
  `erly-X-host-{blocking,tokio}` crates exist; the sans-io
  hosting machinery (if any) lives in `erly-X` or
  `erly-X-host` (without runtime suffix), used by both.
- **Duplicating the `RecordingAdapter` test-mock pattern.** The
  shared mock lives at `erly_otp_harness::mock::MockAdapter`
  behind `features = ["mock"]`. New phase-9.5 wrappers depend
  on it from day one for their lifecycle / reply-unwrapping
  unit tests. Only keep a local adapter if the test exercises a
  failure shape (`send_error`, `fail_send`) the harness does
  not yet model -- at which point `MockAdapter::failing()`
  earns its place.
- **Stringifying a typed error into `io::Error` to make it fit
  a too-narrow slot.** `io::Error::other(e.to_string())` and
  `io::Error::new(kind, e.to_string())` flatten the typed source
  into bytes; the source chain breaks and consumers cannot
  downcast. If a wrapping error type cannot hold the typed inner,
  the wrapping type is the wrong shape -- widen it (`Box<dyn
  Error + Send + Sync + 'static>` for open-extension-trait
  crates, a new typed variant for closed adapters) rather than
  collapse the identity. Synthesising a fresh `io::Error` from a
  static string for an unreachable fallback (`Arc::try_unwrap`
  fallback, etc.) is fine -- the pattern this catches is the
  real typed error being stringified to bridge a type mismatch.
  See `docs/stewardship/resilience.md`.
- **Coercing malformed input at a format boundary.** Decoders
  fail loud on unexpected shapes. Never reach for
  debug-stringify, "fallback to unknown," atom synthesis from a
  malformed value, or any pattern that fabricates a typed value
  from an untyped one to "keep going." If the wire shape is not
  what the decoder expects, surface a typed error (`DecodeX`,
  `UnexpectedReply`, etc.) carrying a `TermDescription` for
  diagnostic. The argument "this can't actually happen given
  what OTP sends today" is irrelevant -- the cost of being
  wrong if OTP changes is silent fabricated data; the cost of
  being right is a typed error. See
  `docs/stewardship/resilience.md`.
- **Treating a self-flag as a reviewer's problem.** If during
  implementation you write a comment like "this is defensive
  for an unlikely shape," "might be wrong but probably fine,"
  or "reserved for future use" -- and you cannot justify the
  decision against the relevant stewardship doc -- resolve it
  *before* commit, not after. The self-flag is the signal that
  you already disagree with what you wrote. Pushing it to the
  fresh-eyes reviewer is real cost (the reviewer has to
  reconstruct the same reasoning you abandoned) and the loop's
  self-review step (loop.md Q2 / Q3) exists precisely to catch
  these before they reach review.
- **Defining a local `TermDescription` in a new phase-9.5 BIF
  codec crate.** The canonical type lives in `erly-etf`; new
  BIF-wrapper codec crates do `pub use erly_etf::TermDescription;`
  in their `error.rs`. The older `erly-erl-ast` and
  `erly-cluster` local types are domain-specific and predate
  the consolidation -- they stay. The recurring pitfall is
  newly-built phase-9.5 codecs reintroducing a six-variant
  local copy because the buildout template's `error.rs` is
  read selectively; check `erly-supervisor` for the canonical
  idiom before shipping a sibling.
- **Forgetting to re-export `TermDescription` at a phase-9.5 CLIENT
  crate's root.** Distinct from the previous pitfall
  (which is about codec crates): a *client* crate (`-blocking` or
  `-tokio`) that carries `UnexpectedReply { term: TermDescription }`
  (or any error variant where `TermDescription` appears as a public
  field) must `pub use erly_etf::TermDescription;` at the crate
  root so consumers pattern-matching the variant can name the type
  without adding `erly-etf` as a direct dep. The
  erly-anchor-tokio fresh-eyes review (2026-06) caught the gap;
  a workspace-wide sweep then found 13 sibling crates with the
  same hole (6 tokio, 7 blocking). Pattern: when widening a
  variant to carry `TermDescription`, the same commit adds the
  `pub use` re-export. Check `erly-supervisor-blocking` /
  `erly-supervisor-tokio` for the canonical idiom.

  This one is now checked. `cargo xtask check-reexports` resolves
  every crate's public surface through rustdoc JSON and fails on any
  workspace type the crate hands you but does not make nameable --
  `TermDescription` and everything else in the same shape. The rule
  was always general; only the `TermDescription` instance of it was
  written down, which is why it kept coming back.

  **The path your signature prints has to resolve.** A `pub use` in
  `error.rs` does not clear a gap, even though the module is public:
  the signature renders a bare `TermDescription`, the consumer meets
  it on a type re-exported at the root, and a path they have to go
  hunting for through a submodule is the same problem one step in.
  Put that `pub use` in `lib.rs`.

  The root is where that lands for almost everything, but it is a
  consequence, not the rule. A crate organised into public domain
  modules is judged against the module its own signatures spell:
  `erly-cluster`'s root returns `Result<system::SystemInfo, _>`, and
  `erly_cluster::system::SystemInfo` is a path the reader is already
  looking at, so no root alias is owed -- adding one would give the
  crate two names for one type. Likewise a function reachable only at
  `erly_etf::portable_hash::phash2` may render a bare `HashError` that
  `portable_hash` itself re-exports. When a type is reachable at
  several paths, every one of them has to work, because the consumer
  may have arrived by any.

  Beyond named types, the check counts
  `dyn Trait` and `impl Trait` in signatures and the bounds on a
  public *type's* own generic parameters -- `pub struct
  FleetSession<'a, A: erly_erldist::Adapter>` cannot be written down
  by anyone who cannot spell `Adapter`. Trait-impl signatures,
  free-function bounds and `where` clauses stay out.

  **Re-exporting a foreign trait re-exports its whole definition.**
  `pub use erly_erldist::AsyncAdapter;` obliges you for every type the
  trait's methods, associated items, generic parameters and supertraits
  mention -- nobody writes `impl AsyncAdapter for T` without spelling
  `EnqueueError`. The gate loads every workspace crate's rustdoc JSON up
  front and follows the `use` into the defining crate to see them; the
  walk is depth 1, so a workspace trait named by a re-exported trait is
  recorded as a name you owe but is not itself walked.

  Whether such a re-export is an *authoring* surface or only a *bound*
  is the judgement the gate cannot make, and the ledger is where it goes.
  Both live shapes are in-tree: `NodeSubstrate` is authoring -- the host
  crates re-export it so a bring-your-own-runtime caller can implement
  it, so `SpawnOptions` / `SendTarget` / `TimerError` and the rest are
  re-exported beside it. `Adapter` / `AsyncAdapter` is a bound -- the BIF
  clients re-export it only so `XClient<A>`'s parameter can be written
  down, and the caller already holds `erly-erldist-blocking` or
  `erly-erldist-tokio` (which name `DistMessage` / `DistEvent` /
  `EnqueueError` at their own roots) to construct the connection they
  pass in. Widening the second shape would put the dist vocabulary on the
  public surface of a cprof client that never hands one back.

  Gaps the gate tolerates are carried with a reason in
  `crates/xtask/reexport-baseline.txt` and that ledger only shrinks,
  so a fixed gap cannot quietly return. When you fix one, delete its
  line in the same commit as the `pub use` and the scope-doc sync.
  `--write-baseline` marks anything new `todo:unreviewed` and the
  gate rejects that marker, so regenerating cannot launder a fresh
  gap past review. Write the verdict against `origin/main`, not your
  worktree: the first generation of the ledger recorded six gaps that
  an unmerged same-batch commit had just introduced as
  `todo:pre-dates-the-gate`, which was simply false.
- **Hand-rolling `expect_*` / `decode_string` helpers in a new
  phase-9.5 BIF-codec crate.** The canonical set lives in
  `erly-etf`: `expect_atom`, `expect_bool`, `expect_nonneg_integer`,
  `expect_list_ref`, `expect_tuple_ref`, `expect_pid`, and
  `decode_string`. Each returns `Result<T, TermDescription>`;
  call sites `.map_err(|got| MyError::DecodeX { call, key, got })` to
  produce the crate-local error. Same discipline as the
  `TermDescription` and `MockAdapter` pitfalls above: import from the
  canonical location, do not copy.
- **Cloning a payload out of a `Term` you already own -- or
  hand-rolling `mem::take` to avoid it.** `erly_etf::Term` has a
  manual `Drop` impl (the iterative destructor), so
  `match owned { Term::Binary(b) => b }` is rejected with E0509.
  That blocks one *syntax*, not the optimisation: field-level
  `std::mem::take` through `&mut owned` is safe and copies
  nothing. The workspace shipped whole-BEAM-module and
  whole-RPC-result memcpys for a while because the E0509 error
  was read as "impossible." It is not. The canonical fix is the
  `into_*` family in `erly-etf` -- `into_binary`,
  `into_bit_binary`, `into_tuple`, `into_list`, `into_map`,
  `into_string` -- consuming counterparts to `expect_*` with the
  same `Result<T, TermDescription>` shape and the same
  `.map_err(|got| MyError::DecodeX { call, key, got })` call site.
  Import them; do not re-derive the `&mut` + `mem::take` dance per
  crate. A local hand-rolled take is justified only where the
  fallback needs the *original term back* rather than a typed
  error (`erly-rpc`'s `ErpcReply::parse` is the one in-tree
  instance) -- write the reason in a comment when you do it.
  There is deliberately no `into_atom` / `into_pid`: those
  payloads are `Arc`-backed, so `expect_atom` / `expect_pid`
  already cost a refcount bump and nothing more.
- **Skipping `is_badrpc` detection in a new phase-9.5 BIF codec
  crate's `parse_*_reply`.** Every `parse_*_reply` must call
  `erly_rpc::is_badrpc(&reply)` BEFORE pattern-matching on the
  success shape; on hit, surface
  `Err(MyError::BadRpc { call, reason: Box::new(reason.clone()) })`.
  The codec's error enum must carry
  `BadRpc { call: &'static str, reason: Box<Term> }`. Without this,
  a remote crash (system_limit on spawn, code_server crash, node going
  down mid-call) surfaces as either `Ok(Term)` (silent fabrication) or
  `UnexpectedReply` (typed source discarded). The `is_badrpc` helper
  now lives at `erly-rpc` (lifted from `erly-cluster`). The
  `{badrpc, Reason}` envelope is generated by OTP's `rpc:call/4` at
  `rpc.erl::execute_call/3` lines 306-323 and
  `rpcify_exception/1` lines 540-563 in
  `~/github/erlang/otp/lib/kernel/src/rpc.erl`. Check
  `erly-supervisor`'s `error.rs` and `decoding.rs` for the canonical
  idiom; tests live in `erly-supervisor/tests/decoding.rs` in the
  "BadRpc detection" section.
- **Capping recursion depth to avoid a stack overflow.** If a
  parser or renderer would put the *input's* nesting on the
  native call stack, the fix is explicit heap frames, not a
  `MAX_NESTING_DEPTH` constant. OTP imposes no depth limit --
  `dec_term` walks `WSTACK` / `ESTACK`, `erl_parse` is yecc with
  a heap stack -- so any cap erly adds rejects input OTP
  accepts. Copy `erly-etf`: `decode.rs` decodes without pushing
  compound children onto the Rust stack, and `Term`'s `Drop`
  drains through frames. Bound inputs by size, count, and
  allocation instead. The 2026-07 sweep found four of these
  (`erly-erl-term` parse, `erly-ei-term` scan, `erly-io-lib`
  chardata flattening, `erly-dialect` term rendering), each
  self-justified with some form of "N levels covers any
  realistic term" -- which is the "this cannot actually happen"
  argument in a different hat. The one legitimate case is a
  depth OTP exposes as a caller parameter (`~P` / `~W`);
  hardcoding one into a `~p`-shaped renderer is not that. See
  `docs/stewardship/resilience.md`.
- **Declaring "complete" without a scope doc.** Without a written
  scope, "complete" is a vibe.
- **Treating "out of scope" as code for "no internal consumer
  yet."** Run the tool-builder test in
  `docs/stewardship/scope-and-completeness.md`. Out-of-domain
  and deferred (with engineering reason) entries each need
  their own kind of reasoning; "we don't need it yet" and "we
  will get to it later" are not valid for either.
- **Writing a parser without round-trip property tests.** Format
  and protocol crates round-trip or they don't ship.
- **Treating "no obvious footguns" as enforceable by tooling.**
  It is a mindset, and no gate will ever check it for you. What
  tooling *does* enforce has grown well past the layer rule,
  though, and assuming otherwise means re-deriving by hand what
  `cargo xtask preflight` would have told you. The drift checks,
  all of them preflight stages:

  - `check-layers` -- no crate depends upward on a higher-layer
    crate. Also available on its own as `just check-layers`.
  - `check-msrv` -- the workspace-declared MSRV actually builds.
  - `check-scope-docs` -- scope-doc-vs-code coherence: variant
    counts, named-type existence, test counts, dead workspace
    deps.
  - `check-roadmap-status` -- every scope doc's `Status:` matches
    the roadmap table, and no `ready` crate still lists pending
    "must build before ready" items.
  - `check-deferrals` -- every "Deferred (with engineering
    reason)" entry actually carries one.
  - `check-reexports` -- every workspace type a crate's public
    surface hands you is nameable from that crate's own root.
    Resolves through rustdoc JSON, so it needs nightly and is
    preflight-only, not part of `just gate`.
  - `check-badrpc-discipline` -- every `parse_*_reply` checks
    `is_badrpc` before matching the success shape.
  - `check-anticipated-stub` -- no scope doc describes a crate
    that does not exist.
  - `check-fixtures-compile`, `check-companion-beams`,
    `test-companion-beams`, `check-types-stdlib`,
    `check-types-stdlib-coverage` -- the BEAM-side fixture and
    oracle corpora still compile and regenerate byte-identically
    against the pinned OTP.

  `check-version-stamps` is a default preflight stage: it asserts
  `mise.toml` matches `otp-matrix.toml [canonical]` and that every
  oracle `otp_version` stamp agrees with the pin (ADR 0039). The
  full `check-otp-matrix` (which additionally verifies each peer
  OTP install boots) belongs to `preflight-matrix`, the peer-OTP
  sweep. `cargo xtask regen-canonical` orchestrates a complete
  fixture + oracle regeneration in one command for a toolchain bump.

  Read `crates/xtask/src/main.rs` for the authoritative list
  rather than this one; it is where the stages are declared, and
  this bullet is a summary that can fall behind.
- **Treating Erlang / Elixir / Gleam as symmetric peers.** They
  are not. Erlang is the canonical reference; Elixir compiles
  to Erlang abstract format; Gleam compiles to Erlang source
  plus JS. Asymmetric depth in our analyses and types is by
  design.
- **Bumping a crate to 1.0 without the contract.** Post-1.0
  means strict semver and Hyrum's Law. See ADR 0007.
- **Skipping the chunk-boundary code review on items that feel
  routine.** The discipline does not have a routine exception.
  Loop step 5 question 9 forces the question every commit; if
  you skip, the documented reason has to be written down, not
  inferred.
- **Treating "defensive belt-and-suspenders" state as load-
  bearing without checking the consumer's safety arm.** The
  recurring shape: state X is "kept around just to catch
  late/duplicate/cancelled signal Y", but the consuming code
  already has a defensive `None` / no-match arm that handles
  Y safely. X then accumulates memory cost for nothing -- a
  latent leak class with no behavioural fault. Before keeping
  state for a "could happen" case, check whether the consumer
  already handles the absence-of-state branch cleanly; if it
  does, dropping the defensive state is correct (the rpc
  `Cancelled` tombstone removal was the canonical instance).
  Pair with the existing "self-flag is a reviewer's problem"
  pitfall: a comment like "defensive entry, safe to remove if
  the consumer ever needs it" is itself the signal.
- **Widening a public-surface variant or field without syncing
  the scope-doc enum/struct block.** When a fix widens an error
  variant (`SendNetTickFailed` -> carries a typed source), adds
  a struct field, or otherwise edits a public type's shape, the
  scope doc's corresponding enum / type block is part of the
  change set -- not a follow-up commit. `cargo xtask
  check-scope-docs` catches *error-table* drift but not
  general enum / struct drift. The recurring pattern is an
  audit-fix subagent shipping the code change without the scope-
  doc sync; the next audit then finds a "scope doc claims X, code
  has Y" drift that wasn't there a week earlier. Brief subagents
  to update the scope doc block in the same commit; PM-side, grep
  the diff against `docs/crates/<crate>.md` before approving.
- **Bumping a scope-doc Status to `ready` without walking the
  release-readiness checklist.** ADR 0005 mandates the walk for
  every release, not just the first. DoD bullets quietly
  missing, scope-doc claims that don't match the public API,
  stale Performance-budget framing, and unclassified Out-of-
  scope entries have all shipped together in the past. Every
  release is held to the same ready bar -- complete and fit
  for production use within its declared domain.
- **Adding a format or protocol crate without an bridge over a tested `-core` crate does not need its own differential oracle.**
  Property tests against our own model cannot catch
  implementation bias. Oracle-backed differential tests are the
  discipline. ADR 0008 is the pattern; not optional.
- **Naming commit SHAs in durable docs.** Pre-public rebase,
  commit signing, and rebase merges all rewrite history; SHAs
  in scope docs, ADRs, plan.md, by-design, stewardship docs,
  AGENTS.md, and memory files rot the moment a rebase lands.
  Reference work by what it did ("the cluster-consolidation
  chunk 1," "the ADR-0017 sans-io / -live split"), not by its
  current SHA. Commit message bodies are exempt -- those rebase
  with the work.
- **Treating `erly-node-tokio` as a port of `erly-node-blocking`.**
  It is a rewrite. The blocking node holds state in
  `Rc<RefCell<NodeCore>>` (it is `!Send` by design). The tokio
  sibling requires a different ownership model. The choice was
  made: `Arc<tokio::sync::Mutex<NodeCore>>` -- straight ownership
  translation with a per-drive-loop lock acquire. The actor
  pattern was considered and declined. `erly-node-tokio` shipped
  as Status: ready (v0.1). Detail in ADR 0028.
- **Mistaking state-safe for promptly-cancellable in async APIs.**
  Every async public API in the workspace is cancellation-state-
  safe: dropping the future leaves the pool / RPC / adapter
  state consistent. But promptly cancellable is NOT always
  guaranteed: a closure running on the worker task does not
  observe the caller's drop until an inter-operation checkpoint.
  See `06-concurrency-direction.md` cancellation section for the
  mechanism.
- **Referencing `-live` crates by their pre-rename names.**
  The naming convention (ADR 0032) renames every `-live` crate
  to `-blocking`. When writing new code or docs, use the
  post-rename names. Memory entries about pre-rename names
  rot; check `crates/` directly.
- **`Ok(()) | Err(_) if condition` in a match arm silently swallows
  real errors.** In Rust, a guard (`if condition`) applies to the
  *entire* `|`-joined pattern, so `Ok(()) | Err(_) if timeout` means
  "match Ok OR any Err, and only proceed if timeout". A real I/O error
  (broken pipe, connection reset) is therefore caught and converted to
  Timeout. The fix is a separate arm: `Ok(()) if condition =>` for
  the success-plus-deadline path; `Err(e) if is_timeout_error(&e) =>`
  for the OS-level timeout. Review all `|`-joined match arms that
  include an `Err(_)` pattern and a guard -- each one is a potential
  silent error swallow. This pattern recurs in subagent-generated I/O
  loop code.

- **Parallel subagent commits sweeping up other agents' staged files.**
  When dispatching N sonnet subagents in parallel on the same worktree,
  each is briefed to "stage only paths X, Y" via `git add X Y`. But
  `git commit -m "..."` (no `-a`) commits *all* staged files in the
  index -- not just the ones that agent staged. If agent A finishes
  `git add` and then agent B runs `git commit` before A commits, B's
  commit sweeps A's staged files into B's commit (wrong attribution,
  ride-along diffs). Saw this three times in the 2026-06 weak-deferral
  and tokio-readiness sweeps. **Brief subagents to run
  `git diff --cached --name-only` after `git add` and verify the
  staged set matches the expected paths; if extra files appear, reset
  them with `git reset HEAD <path>` before commit.** Per-commit
  attribution is then correct even under parallel dispatch.

- **Subagent-fabricated OTP source line citations rot fast.** The
  2026-06 weak-deferral sweep landed a `supervisor.erl lines 1023-1047`
  citation that actually pointed at `do_start_child_i`; the real
  `check_childspec/2` clauses sit at lines 2136-2154. Same shape
  surfaced in a fresh-eyes review of MockAdapter mode 3
  (`message.rs:142-149` cited; actual at 143-151). Subagents draft
  citations from context rather than grep-verifying. **Brief
  subagents to grep the cited symbol in the cited file before
  writing the line number** (`grep -n '^check_childspec(' ~/github/erlang/otp/...`).
  Existing fabrication-axis check in `docs/process/periodic-audit.md`
  (axis 7) catches *file-name* fabrication but not line-number drift;
  this is a per-brief-instruction safeguard, not a sweep target.

- **`git worktree remove --force` deletes the branch ref before
  you can `ff-merge`.** Routine cleanup pattern: agent ships work
  in a worktree, PM runs `git merge --ff-only wt/X`. If the main
  worktree has any uncommitted change (`Cargo.lock` is the recurring
  one, from running `cargo build` during inspection), the merge
  aborts -- but the immediately-following
  `git worktree remove --force` deletes both the directory AND the
  branch ref, taking the unmerged commits with it. The commits are
  recoverable via `git fsck --lost-found` + `git branch <name>
  <sha>` then ff-merge, but the recovery window is short. **Stage
  / stash / commit the main-worktree dirty change FIRST, then
  ff-merge, then `git worktree remove --force`.** A guard pattern:
  `git status --short` immediately before `git merge --ff-only`,
  refuse to proceed if non-empty. Surfaced in the 2026-06 variant-
  named-atom sweep.

- **Subagent worktree-isolation branches from session-start HEAD,
  not live main.** When a subagent runs in a worktree created
  before another chunk merged, its branch base is stale. Routine
  `git rebase main` inside the worktree before ff-merge resolves
  it; the operation is fast (rebase finds the latest base) and
  works for the long-lived merge cadence this project uses. The
  symptom otherwise is `fatal: Not possible to fast-forward,
  aborting.` Surfaced repeatedly in the 2026-06 sweep when several
  worktrees were dispatched in sequence; each later worktree's base
  was already stale by the time it landed.

- **Regex-based code sweeps over `\bX(` corrupt builder methods
  and string literals.** A sweep replacing `atom(s)` -> `Atom::known(s)`
  via `\batom\(` also hits `gleam().atom(s)` (builder method call)
  and `"atom()"` in doc-comment Erlang source examples / spec
  renderer output. The subagent surfaced this on the 2026-06
  variant-name sweep and reverted manually, but the cost was real
  (~12 files needed re-edit). **For mechanical regex sweeps over
  identifier-shaped tokens, brief subagents to grep first for the
  pattern's collision modes (`\.<identifier>\(`, `"<identifier>(`,
  `\b<identifier>` inside `///` doc-comment Erlang blocks) and
  enumerate every false-positive site before running the sweep.**
  AST-based rewrite would dodge the class entirely but is rarely
  worth the setup cost for a one-off sweep.

- **Environment cgroup `pids.max` ceiling masquerades as preflight
  flakiness.** When the test environment's per-user / per-cgroup pid
  ceiling is tight (we saw 4096 in this environment), parallel BEAM
  spawns during `just preflight` hit `EAGAIN` on
  fork/exec and the workspace nextest stage logs `execfail` /
  `Resource temporarily unavailable (os error 11)`. `cargo doc`'s
  rustdoc threadpool panics with the same root cause (`threadpool::
  spawn_in_pool`'s internal `unwrap`). Mitigations during a session:
  `pkill -9 epmd; pkill -9 beam` between preflights, plus
  `CARGO_BUILD_JOBS=4 NEXTEST_TEST_THREADS=4 just preflight`. The
  permanent fix is the `erly-test-epmd` workspace-coordinator
  backlog item, which collapses the per-binary EPMD spawn count
  from `O(M binaries)` to `O(1)`. Note the symptom is *not* a
  regression in your code; check `cat /sys/fs/cgroup/pids.current`
  before assuming so.

- **Splitting mutation BIFs out of a codec into a ghost `-control`
  crate.** A sans-io codec wrapping OTP module M must include all
  public BIFs of M that share the codec's I/O model (encode args,
  send RPC, parse reply). The query/mutation split is not valid
  when both sides have the same codec shape. `erly-supervisor`
  ships `start_child` / `terminate_child`; `erly-sys` ships
  `suspend` / `resume`; `erly-system-info` ships `system_flag`.
  These are the precedent. Routing mutation to a hypothetical
  `erly-X-control` that does not exist, is not in the roadmap,
  and has no scope doc is the recurring failure mode. See
  `docs/stewardship/scope-and-completeness.md` "BIF codec
  completeness" and the "BIF codec mutation gap" entry in
  `docs/process/backlog.md`.

## Surfacing new ecosystem footguns and upstream issues

When OTP or ecosystem behaviour genuinely surprises you -- the
kind of "wait, that's not how it works" that would surprise the
next person too -- record it *as you find it*, in the same pass,
not "after." Parity audits are the usual source; when one turns
up a divergence, write the entry before moving on. Two sibling
docs, two directions:

- `docs/upstream-footguns.md` -- *inward-facing* audit checklist:
  behaviour that bit us and how we mitigated it, scanned by
  reviewer / auditor agents periodically rather than per-commit.
  Bar for inclusion: "really unintuitive," not "every little
  thing." Keep it signal-rich.
- `docs/upstream-issues.md` -- *outward-facing* list of genuine
  upstream defects (a real OTP / rebar3 / etc. bug or wrong spec,
  not merely surprising-but-correct behaviour) worth filing.

Some findings warrant entries in both -- the footgun was real on
our side AND upstream should fix or clarify the contract.

**You record; you do not file.** Adding an entry to
`upstream-issues.md` records a *candidate*: its status stays
`noted` (`noted` = not yet filed, `filed: <url>` = an issue is
open upstream, `fixed: <release>` = merged and shipped). Actually
opening an issue with an upstream project -- and advancing an
entry to `filed: <url>` -- is a maintainer action, never
something an agent does autonomously. Do not open upstream
issues, and never phrase anything that implies an upstream issue
exists when it does not. (The footgun-doc `Real upstream bug?`
field flags genuine defects for that list; it does not track
filing status.)

## Build and test

See `CONTRIBUTING.md` for the canonical gate recipes (`just gate`,
`just preflight`), the full five-gate sweep, and the BEAM-side
toolchain setup (`mise install`, pinned versions).

## Genuine ambiguity

Where docs are silent or contradict, research the gap (check OTP
source, read existing patterns, trace the code) and form a
judgment. Document the reasoning in the relevant design doc or
plan. Design debt at this stage is more expensive than application
debt, so do not guess lightly, but also do not stop to ask
permission. The project expects autonomous decisions backed by
evidence. Escalate to the maintainer only when a decision has
material consequences beyond the current crate's scope and cannot
be reasonably reversed later.

## Commit messages

Conventional-commit format: `type[(scope)]: imperative
description`. Types: `feat`, `fix`, `docs`, `chore`, `refactor`.
Scope is the crate name with `erly-` prefix; brace-expand
siblings: `fix(erly-{erpc,code}-host-{blocking,tokio}): ...`.
Workspace-wide changes use `(workspace)` or omit the scope.
Imperative mood ("deliver", "expose", "wire", "drop"), no
trailing period. Subject lines to try to stay within 72 chars.

Body is present-tense narrative explaining what changed and
why. Non-trivial commits are expected to have one. Bug fixes
trace the root cause and reference OTP source or ADRs; new
features explain design rationale and OTP precedent. Multi-topic
commits use `##` headings to separate concerns. Bullet lists
for enumerations (new types, new functions, new tests). Wrap
body at 72 characters.

Do not include counts (if the content is listed, the reader
can count), or ephemeral tracking IDs that aren't part of an
issue tracking system or owned by the repo itself.
