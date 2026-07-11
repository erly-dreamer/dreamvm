# 11 -- Coming from Rust: the OTP world in terms you already know

For the Rust developer meeting DREAM. Everything here maps a thing you
already understand to its BEAM/OTP counterpart, says which side is
stronger, and names the instincts that will mislead you. The companion
doc (`12-coming-from-erlang.md`) runs the same map in the other
direction.

## The one-paragraph reorientation

You know async Rust: tasks, channels, `Send` bounds, coloring. BEAM is
what you get if the RUNTIME owns all of that: every "task" is a
process with identity (a pid you can link, monitor, supervise,
inspect), every channel is a mailbox that comes with the process,
blocking-looking code is free because the scheduler parks processes
rather than threads, and failure is a first-class routed event rather
than a `JoinError`. DREAM's native tiers let you keep Rust -- your
types, your crates, your `?` -- while your processes live in that
world as full citizens.

## The mapping table

| You know (Rust)                   | The BEAM counterpart              | Stronger side + why |
|-----------------------------------|-----------------------------------|---------------------|
| `tokio::spawn` + `JoinHandle`     | `eval` (spawn+monitored reply)    | BEAM: crash-isolated, preemptible, supervisable by default |
| `oneshot::Sender` (reply)         | `ReplyTo` (the reply capability)     | BEAM: it is DATA -- stash it, send it across nodes, reply later |
| bounded `mpsc` + `Stream`         | mailbox + `{active,N}` credits    | EQUAL locally; BEAM's crosses the network |
| `select!` over channels           | one mailbox, `Delivery` match     | BEAM: one queue for calls, casts, sockets, signals, cluster events |
| `Atomic*` / `compare_exchange`    | `atomics` / `counters`            | EQUAL -- the rare exact 1:1; just use the Rust primitive |
| `ArcSwap::load`                   | `persistent_term:get`             | EQUAL read; BEAM's `put` copies the whole table + can global-GC -- never write it in a loop |
| `Mutex<HashMap>` swap             | ETS `select_replace` (CAS)        | BEAM: lock-free per-object atomic compare-and-swap |
| `BTreeMap<K, V>` (homogeneous)    | `ordered_set` (ANY term as key)   | BEAM: a heterogeneous total order Rust's `Ord` cannot express -- DREAM gives it to you as `OwnedTerm: Ord` |
| `DefaultHasher` (seed-randomized) | `phash2` (portable)               | BEAM: byte-identical across nodes/arch/versions -- consistent hashing that agrees with the whole cluster |
| `tracing` + manual span plumbing  | `seq_trace` (runtime-propagated)  | BEAM: the causality token rides every send automatically, cross-node |
| signal handling (self-pipes, `tokio::signal`) | signals as MESSAGES  | BEAM: `SIGTERM` is just another receive arm |
| memberlist/SWIM crates, etcd      | `nodeup`/`nodedown`, `pg`, `global` | BEAM: cluster membership, process groups, and global names are runtime built-ins delivered to your mailbox |
| roll-your-own `JoinSet` restart   | supervisor trees                  | BEAM: strategies, escalation, intensity limits -- decades-hardened |
| `panic = abort`, process dies     | let-it-crash + restart            | BEAM: failure is isolated, reported, and RECOVERED |
| `std::fs`, `std::process`         | `file`, ports                     | RUST: just use std/tokio -- DREAM does not wrap what Rust does better |

## Codec type mapping (the shapes that cross the boundary)

The container codec (v0.8 B2). The one line to internalise: **`Vec<u8>` is
a LIST, not a binary** -- byte buffers want `Bytes`.

| You have (Rust)         | On the wire (BEAM)             | Note |
|-------------------------|--------------------------------|------|
| `Vec<T>`                | a proper list `[..]`           | INCLUDING `Vec<u8>` -- a LIST of small integers, **NOT** a binary |
| `Bytes` / `&[u8]`       | a binary `<<..>>`              | the owned / borrowed BYTE-BUFFER types -- reach for these for binary data |
| `String` / `&str`       | a UTF-8 binary                 | Elixir text IS a binary |
| `(A, B, ..)`            | a tuple `{A, B, ..}`           | exact arity (1..8) |
| `Option<T>`             | the value, or the atom `nil`   | BARE value; a struct FIELD `Option` is the separate absent-key mechanism |
| `HashMap` / `BTreeMap`  | a map `#{..}`                  | keys are DATA (any term), decoded via `Decode` -- not just atoms |
| `i128`/`u128`/`BigInt`  | an integer (bignum)            | arbitrary precision |
| `IoData`                | binary / charlist / iolist     | decode-only; flattens to bytes |

Why the `Vec<u8>` split: a blanket `Vec<T>`-as-list impl and a
`Vec<u8>`-as-binary impl cannot coexist in stable Rust (coherence), and the
demo-blocking need is the generic `Vec<T>` list -- so `Bytes` carries the
binary, exactly as `serde_bytes::ByteBuf` does. Encoding a byte buffer as
`Vec<u8>` is a valid but bloated list (a cons cell per byte); the reserved
lint `DVM-L050` (`13-lints.md`) flags it.

## Instincts that serve you

- **Your enums are protocols.** `#[derive(Encode, Decode)]` on the
  types you would have defined anyway; structs become maps, enums
  become tagged tuples -- idiomatic on the Elixir side with zero
  schema/codegen.
- **`?` composes across the boundary.** Import errors, call errors,
  exit reasons -- all convert; a fiber body reads like ordinary
  fallible Rust.
- **Iterators, `std::fs`, your crate ecosystem** -- all still yours.
  The boundary does not wrap what Rust already does better; it adds
  the process fabric around it.
- **State machines**: your `enum State` + `loop`/`match` instinct is
  the BLESSED shape here (compiler-checked exhaustiveness beats
  callback-per-state -- see `12` for the other direction).

## Instincts that mislead you

- **"I need `Send` + `Arc<Mutex>` for shared state."** Usually no: a
  fiber's state is plain `!Send` locals, and "shared" state is usually
  a process you `call`. Reach for ETS/`persistent_term` reads before
  reaching for a mutex.
- **"Async is how you do concurrency."** Here, PROCESSES are. The
  async tier exists and is first-class, but the fiber tier gives you
  concurrency with none of the coloring -- and either way, one process
  = one sequential story.
- **"Errors are `Result`, crashes are bugs."** BEAM has a third thing:
  deliberate, isolated, SUPERVISED failure. `env.call(peer, req)?`
  exiting your process on failure is often the DESIGNED behavior --
  the supervisor restart is the recovery path, not an exception
  handler. Also note Erlang's error model is 3-class (`error` / `exit`
  / `throw`); the codec preserves the class tag when BEAM code you
  evaluated raises, so you can match what `try/catch` would see.
- **"A dead recipient is an error."** `send` to a dead pid SUCCEEDS
  silently -- that is BEAM semantics, and monitors (not send results)
  are how you observe liveness.
- **"Borrow everything, copy nothing."** Zero-copy decode is there
  (`DecodeRef`), but the borrow law (`03`) will stop you at compile
  time from holding a slot borrow across a suspend -- when the
  compiler asks for `.to_owned()`, that copy is load-bearing, not
  bureaucracy. And a borrowed slice of a big binary pins the whole
  binary (same as BEAM sub-binaries) -- copy small slices out of big
  parents you intend to drop.
- **"The registry is a `HashMap` I query."** Names, groups (`pg`),
  and global names are LIVE: you can subscribe and get membership
  changes as messages instead of polling.

## When to reach for Elixir anyway (even at perf parity)

Four things stay on the BEAM-language side of the ledger no matter how
fast the boundary gets, because they are LANGUAGE properties:

1. **In-place hot reload** -- Erlang modules change while running,
   against live state, cluster-wide. Your Rust rolls; their code
   morphs. Put weekly-churn business logic there.
2. **Uniform preemptability** -- Erlang has no loops, only calls, so
   every path yields automatically; a bad handler CANNOT starve its
   neighbors. Your fairness is structural + cooperative (real, and
   auditable -- but a discipline). For code paths you cannot fully
   review, their guarantee beats your discipline.
3. **Live-ops interactivity** -- a production shell that evaluates
   brand-new code against live state. You can inspect and trace a
   Rust process; you cannot conjure new behavior into it.
4. **Crash totality** -- NIF-free Erlang cannot corrupt anything or
   kill the VM. Safe Rust is close; "close" is the difference.

The corollary: at parity the hop cost is out of the equation entirely
(`15-performance.md`), so this list IS the language decision.

## What you gain that Rust cannot give you

Supervision trees; hibernation and state handoff (a process that MOVES
across nodes during a deploy); `sys`-style live state inspection of a
running process (rendered at a suspend point -- no `Debug`-on-another-
thread hazards); zero-config causal tracing; cluster membership as
mail; hot-reloadable orchestration above you (the Elixir half reloads
in place while your Rust rolls). None of these have crates; they are
runtime properties.

## What Rust gives you that BEAM code envies

Compile-time exhaustive protocols; real zero-cost abstractions; the
crate ecosystem; `!Send`-checked thread discipline; state machines
with checked transitions; iterators over recursion; and -- with DREAM
-- native-speed compute inside the process model instead of beside it
(no port round-trips, no NIF cliff).

**The byte/list convention (B2 adjudication, coherence-forced):**
`Vec<T>` is a proper LIST -- including `Vec<u8>`, which encodes as a
list of integers (a cons cell per byte: almost never what a byte
buffer wants). Owned binaries are `Bytes` (moves on encode via the
owned handoff); text is `String`/`&str` (UTF-8 binary); zero-copy
reads are `&[u8]`/`&str`. A reserved lint (13-lints) flags `Vec<u8>`
encodes where `Bytes` was probably meant.

