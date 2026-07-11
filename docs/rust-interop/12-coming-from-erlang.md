# 12 -- Coming from Erlang/Elixir: Rust in terms you already know

For the BEAM developer meeting the native tiers. The same map as `11`,
reversed: your constructs, their Rust spellings, which side is
stronger, and the honest tensions where the answer is "different, on
purpose." Rows marked TENSION get a breakout below.

## The one-paragraph reorientation

Rust is what you get when the COMPILER owns what OTP conventions and
dialyzer only advise: message protocols are enums the compiler
exhaustiveness-checks, state is mutable locals instead of threaded
accumulators, ownership replaces copying discipline, and `Result` is a
`{ok,_}|{error,_}` the compiler refuses to let you ignore. A DREAM
native process is still a real process -- your supervision tree,
`GenServer.call`, observer, and `:sys` all work on it -- but its inside
is Rust, and some of your reflexes translate rather than transfer.

## The mapping table

| You know (OTP)                         | The Rust spelling                       | Stronger side + why |
|----------------------------------------|-----------------------------------------|---------------------|
| tail-recursive receive loop            | `loop { match fib.recv() { .. } }`      | EQUAL -- see TENSION 1 |
| `gen_server` callbacks                 | erly-core trait (Home 1) or fiber loop  | EQUAL; DREAM adds compile-checked protocols |
| `handle_continue`                      | code after spawn, before the loop       | RUST (fiber): nothing to fragment; Home 1 keeps `Continue` |
| `gen_statem`                           | `enum State` + `loop`/`match`           | RUST greenfield -- see TENSION 2 |
| postpone                               | a stash `Vec<Delivery<T>>`              | EQUAL -- postpone IS emulated selective receive; the fiber has `recv_refs` for the real thing |
| `gen_event`                            | `Vec<Box<dyn Handler>>` / broadcast     | RUST: simpler, parallel, no shared-process bottleneck |
| `receive ... after`                    | `recv_refs(&refs, deadline)`            | EQUAL (ref-shaped; see `04`) |
| selective receive on SHAPE             | match in the handler + stash            | TENSION 3 |
| `Task.async/await`                     | `eval` / `call_nb` + `recv_refs`        | EQUAL; DREAM's is typed |
| list recursion `[H|T]`                 | iterators                               | RUST: no stack concern, fused, clearer |
| accumulator threading                  | `let mut` locals                        | RUST: that is what mutation is FOR |
| `throw` for non-local exit             | early `return` / `?`                    | RUST: control flow the compiler sees. (You cannot `throw` FROM Rust; `error`/`exit` cover the boundary) |
| dialyzer specs                         | the type system                         | RUST: checked, not advised |
| `binary:part` copy discipline          | `&[u8]` borrows + the borrow law        | EQUAL hazards, compiler-enforced on the Rust side |
| iodata building                        | `Bytes` chains / iovec output           | EQUAL (the codec speaks iovec -- `02`) |
| `:ets` / `:persistent_term`            | same stores, typed facade               | EQUAL -- they are the VM's, both sides share them |
| hot code reload of YOUR module         | supervised restart + rolling deploy     | TENSION 4 |
| `proc_lib`/crash reports/`:sys`        | same surfaces, native-aware             | EQUAL by design (08) |

## TENSION 1 -- tail recursion: your loop construct, respelled

On BEAM, tail recursion is not an optimization -- it is THE loop,
because the language has no mutable rebinding, and constant-stack
recursion is guaranteed semantics. Rust guarantees no tail-call
optimization, and the honest translation is:

- **Server loops:** `loop` + mutable locals IS your
  `loop(State) -> receive ... loop(NState)` -- semantically identical
  (constant stack, state threaded through iterations), arguably more
  legible. Nothing is missing; this is the dominant case.
- **Function-per-state machines** (`idle() -> running() -> idle()`):
  mutual tail calls would grow a Rust stack. The blessed shape is the
  state-enum trampoline -- `loop { state = match state { .. } }` --
  which adds compiler-checked exhaustiveness. For very large modular
  machines where each state wants its own function and file, this is
  honestly less pleasant than mutual recursion; that residual is real.
- **`become` (explicit tail calls)** is a nightly Rust experiment.
  When it stabilizes, function-per-state tail calls become expressible
  and are actually SAFER on a fiber (guaranteed constant stack
  composes perfectly with guard-paged fiber stacks); nothing in this
  design forecloses adopting it. Watch, don't wait.
- **Deep data recursion:** use iterators. The fiber's generous stack
  is a safety net, not an invitation.

## TENSION 2 -- gen_statem: the engine is not coming; the semantics are

Greenfield state machines are better as Rust enums: exhaustive
transitions in one match, no state atoms, and the fiber has REAL
selective receive so you never need postpone-as-emulation. DREAM
deliberately does not ship a gen_statem engine.

But if you are PORTING a nontrivial gen_statem, respect what the
engine was doing for you -- this is where ports get burned:

| gen_statem feature      | The Rust translation |
|-------------------------|----------------------|
| `event_timeout`         | one timer, cancel on ANY event (every `recv` return cancels/rearms) |
| `state_timeout`         | one timer, cancel ONLY on state CHANGE -- and NOT on a self-transition; keep it across `keep_state` |
| `{timeout, Name}`       | named timers in your state struct, each independent, restart-by-name |
| `postpone`              | stash `Vec`, REPLAYED OLDEST-FIRST on state change, before new mail |
| `state_enter`           | run entry code at ONE place -- the top of the loop on `prev != next` -- not at every transition call site |
| `repeat_state`          | re-run that entry block without a state change |

The three timeout kinds have DISTINCT cancellation rules (that is the
whole point of having three), and `state_enter` exists precisely so
common entry code cannot be forgotten at one of nine call sites. Write
the table above into your port before writing code. If enough real
ports hit this, a thin `statem!` helper (typed timer verbs with the
correct cancellation + an on-enter hook -- NOT an engine) is the
reserved answer.

## TENSION 3 -- selective receive is ref-shaped here

BEAM lets you `receive {tag, X} -> ...` leaving everything else
parked. Native receive matches by REFERENCE (`recv_refs`) -- which
covers what gen_call, monitors, and timers actually need -- plus
take-first + match-in-handler + the stash idiom for everything else
(which is what gen_statem's postpone is internally anyway). Priority
traffic uses the runtime's priority-message lane (EEP-76), a send-side
property. If a real port needs shape-based matching that the stash
cannot express cleanly, the widen path (a compiled structural matcher)
is designed and additive -- say so rather than contorting.

## TENSION 4 -- your reload reflex

`c(Mod)` / `:sys.suspend` + code_change on live state is the reflex
DREAM cannot give compiled-in Rust. The answer is a seam, not an
apology: churny logic stays BEAM (reloads exactly as OTP, full
fidelity); stable/hot logic is Rust (rolls with the node -- and, opt-in,
HANDS OFF its state to the new node mid-roll, `05-lifecycle.md`, which
is more than OTP gives you for a NIF). Typed imports re-validate on
every reload and `dreamvm:native_info` lists anything you broke -- the
3am `undef` is still possible (it is on OTP too), but it is no longer a
surprise.

## What will feel luxurious

Protocols the compiler checks (add a message variant and every
non-exhaustive match lights up); `?` instead of nested case; state as
plain mutable locals; pattern types (a `Waypoint` struct instead of a
3-tuple you memorized); performance without ports/NIF cliffs; and the
same observability you already trust -- observer, `:sys.get_state`
(redacted!), crash reports with `initial_call`, `:dbg` on the Rust
pid's messages.

## What to keep doing exactly as before

Supervision design; let-it-crash judgment; `GenServer.call` from your
Elixir code (it cannot tell the target is Rust -- that is the design
law); pg/global/registry usage; release/rolling-deploy discipline. The
process model did not change. Only the inside of some processes did.
