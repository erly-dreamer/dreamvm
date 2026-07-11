# 13 -- Lints: machine-checked footguns

Every review pass over this design produced the same by-product: a
catalog of ways a native author can hold the API wrong. Types catch
the worst of them; macros catch the next tier; this doc designs the
third layer -- a clippy-style lint pack that turns the remaining
footguns into named, explained, CI-enforceable warnings. The goal is
steering, not gatekeeping: every lint points at the blessed pattern
and the design-doc section that justifies it.

## The enforcement ladder (where a footgun should be caught)

1. **Types (impossible).** The borrow law (slot borrows cannot cross
   suspends), the typestate `Env` (a `#[bif]` cannot name a suspend
   verb), `!Send` coroutines (fiber migration is unrepresentable),
   owned `Delivery`. If a footgun can be promoted to this layer, it
   is -- a lint is the fallback, never the preference.
2. **Macros and the build (rejected).** Derive/attribute expansion
   errors (`dirty_*` + borrowed params; `#[term(untagged)]` without a
   `Foreign` arm; `DecodeRef` on a non-borrowable field) and
   `dreamvm build` refusals (`panic = "abort"`; registration
   collisions at boot). Deterministic, zero-FP, no opt-out.
3. **Lints (detected + explained).** Everything real that layers 1-2
   cannot see: cross-cutting usage patterns, calls into std/tokio that
   are legal Rust but wrong in a given tier, cost traps. This layer is
   allowed to be heuristic BECAUSE it only warns.

## Vehicle: two tiers, one catalog

- **Tier A -- built into `dreamvm build` (and `dreamvm lint`).** A
  syntactic/syn-based scan over the native crates the manifest names.
  Zero extra installs (Phoenix teams never see it; Rust authors get it
  free with the build), fast, and precise enough for the majority of
  the catalog (the patterns below are mostly literal call-paths inside
  recognizable scopes -- a `ProcessSpec::sync` closure, a `Drop` impl,
  an `#[import]` call inside a `loop`). Warn-by-default;
  `--deny-lints` for CI; `#[allow(dreamvm::lxxx)]`-style opt-outs at
  the item level (an attribute the scanner respects).
- **Tier B -- a Dylint lint pack (`dreamvm-lints`).** For the lints
  that need type information (call-graph reasoning, method resolution,
  trait-impl detection). Opt-in (`cargo dylint`), developed against
  the same catalog and IDs. Graduation path: a Tier-A lint whose
  false-positive rate embarrasses it either gets type-aware precision
  in Tier B or is demoted to allow-by-default.

One catalog, stable IDs (`DVM-L0xx`), and every lint has an explain
page (`dreamvm lint --explain DVM-L001`) quoting the blessed pattern
and linking the design section. Clippy stays the owner of Rust style;
this pack owns ONLY dreamvm-usage semantics -- zero overlap.

## The initial catalog

Fiber / suspension (`01`, `03`):

- **DVM-L001 blocking-call-in-fiber** (warn). A known-blocking call
  (`std::fs::*`, `std::net::*`, `std::thread::sleep`,
  `reqwest::blocking`, `Handle::block_on`, ...) lexically inside a
  `ProcessSpec::sync`/`sync_mobile` closure. Blessed: `env.offload`
  (I/O, CPU) or `env.sleep`. This is the Loom lesson -- invisible
  carrier-blocking -- as a lint. [Tier A; Tier B adds call-graph depth]
- **DVM-L002 thread-local-in-fiber** (warn). `thread_local!` access
  inside a fiber body. Blessed: locals + `Env`. (Pinning makes this
  safe-but-pointless today; it is the one discipline that keeps the
  mobility contract sound.) [A]
- **DVM-L003 checkpoint-free-hot-loop** (allow-by-default, advisory).
  A `loop`/long iteration in a fiber body with no suspend verb,
  `checkpoint`, or `should_yield` on any path. Heuristic by nature;
  exists for `--explain`'s sake and opt-in CI strictness. [B]

Lifecycle / panics (`05`):

- **DVM-L010 panic-in-drop** (warn). `panic!`/`unwrap`/`expect` inside
  a `Drop` impl in a native crate. On the fiber kill path a
  destructor panic is a double panic and aborts the VM. Blessed:
  log-and-swallow in `Drop`. [A]
- **DVM-L011 process-exit-in-native** (warn). `std::process::exit`/
  `abort` reachable from process code. That is not let-it-crash; it is
  node murder. Blessed: return an `ExitReason`. [A]
- **DVM-L012 spawn-outside-the-model** (warn). Bare `thread::spawn` /
  runtime-creation inside process code. Blessed: `ProcessSpec::thread`
  (a pid, supervised) or `env.offload`. [A]

Context misuse (`03`, `06`):

- **DVM-L020 blocking-twin-in-wrong-tier** (warn). `call_blocking`/
  `eval_blocking`/`send_blocking` inside an async-tier body or
  in-scheduler callback -- THE misuse the type system documents it
  cannot catch. Syntactic scope detection covers the common cases; the
  watchdog remains the runtime backstop. [A/B]
- **DVM-L021 ambient-clock-in-process** (warn). `Instant::now`/
  `SystemTime::now` in process code. Blessed: `env.monotonic_time`/
  `system_time` (time-warp correctness + sim mockability). Also
  catches the cached-offset pattern where visible. [A]

Terms / codec / stores (`02`):

- **DVM-L030 persistent-term-put-in-loop** (warn). An eval of
  `persistent_term:put` (or the future write facade) inside a loop.
  `put` copies the whole key table; deletes can global-GC. [A]
- **DVM-L031 big-parent-pinned** (allow-by-default, advisory). A
  `DecodeRef` borrow of a small slice stored into a long-lived
  structure -- the sub-binary retention hazard. Blessed: copy small
  slices out of large parents. [B -- needs types]
- **DVM-L032 hot-eval-import** (allow-by-default, advisory). An
  eval-backed `#[import]` call inside a loop -- the Rung-0-on-a-hot-path
  smell (`06`). Advisory until the eval bench pins the threshold. [A]

Resources (`02`, substrate 1.8):

- **DVM-L040 resource-lock-across-suspend** (warn). Holding a
  `Resource<T>` guard across a suspend verb or inside an `offload`
  closure. Blessed: clone-inner / extract-then-compute (the E2.3
  discipline). [B]
- **DVM-L041 env-from-drop** (warn). Reaching any `Env`-shaped
  capability from a `Drop` impl ("Drop is memory only; effects belong
  to `on_owner_down`"). [A]
- **DVM-L042 resource-in-exit-reason** (warn). A `Resource<T>` (or a
  term containing one) used as an exit/abnormal reason. The reason term
  fans out to every link/monitor recipient, so the resource's `Drop`
  (a file close, a socket release) is delayed until the LAST recipient
  processes the signal -- a scarce handle held open by a crash
  notification. Blessed: exit with a descriptive term; close or drop
  the resource first. [B -- needs types]
- **DVM-L043 await-call-holding-from** (warn). Awaiting/parking on an
  outbound `call` inside a callback or receive arm that holds an
  un-replied `ReplyTo` -- the reentrancy deadlock (`04-messaging.md`
  "The defer discipline"). Blessed: `call_nb` + stash the `ReplyTo`.
  [A for the literal shapes; B for call-graph depth]

Codec (`02`, container coverage B2):

- **DVM-L050 vec-u8-encoded-as-list** (RESERVED; E6 lane implements).
  A `Vec<u8>` fed to `Encode` where a binary was almost certainly meant.
  `Vec<T>` encodes as a proper LIST, so `Vec<u8>` becomes one cons cell
  per byte -- a valid but bloated list, NOT a binary. This fails
  quietly-badly (a wrong-shaped term, not a compile/runtime error), which
  is exactly the profile a lint exists to catch. Blessed: `Bytes` for an
  owned byte buffer, `&[u8]` for a borrowed one. [B -- needs types]

The catalog is expected to grow from exactly three sources: review
passes like the ones that seeded it, field reports (every confirmed
user footgun becomes a lint or a layer promotion), and the
prototype-archive mining passes. A footgun that recurs in support
conversations and is NOT in this catalog is a process failure.

## Non-goals and discipline

- **No style opinions.** Clippy owns Rust style. If a lint here does
  not encode dreamvm-specific semantics, it does not belong.
- **Near-zero false positives for warn-by-default.** A warn lint that
  cries wolf gets demoted to allow-by-default or promoted to Tier-B
  precision. The catalog annotates each lint's tier + default.
- **Every lint cites its design section.** A lint whose explanation
  cannot point at a doc paragraph is a smell that the DOC is missing,
  not that the lint is clever.
- **Lints never replace layer promotion.** When a footgun becomes
  type-preventable (e.g. a future typestate makes L040 impossible),
  the lint retires.

## Increment

Lands as **E6** (`10-increments.md`): the Tier-A scanner + the initial
catalog + `--explain` pages, wired into `dreamvm build` (warn) and CI
(`--deny-lints`), sized S-M; the Tier-B Dylint pack follows as demand
and false-positive pressure dictate. The catalog IDs are stable from
day one -- they will appear in user conversations and must not
renumber.

- **DVM-L044 (RESERVED, B2 rider): `Vec<u8>` encoded where `Bytes` was
  probably meant.** `Vec<T>` = list, so an owned byte buffer encoded as
  `Vec<u8>` degrades silently to a cons cell per byte. The Tier-A
  scanner flags `Vec<u8>` in Encode positions (fields, send/reply
  payload types) with the `Bytes` fix-it. Lands with E6.
