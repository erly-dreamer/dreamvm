# Why DREAM (and when not)

You probably know this meeting.

There's an Elixir app that does its job well. The team likes it, the
uptime is boring in the best way, deploys are calm. And there's that
one part of it, a codec, a scoring loop, a PDF renderer, that's eating
a whole core and dragging the p99 around behind it. Someone says
"let's write that bit in Rust." Everyone nods, because they're right.

Then the meeting gets quieter, because now you're choosing your glue.

You could write a NIF. Now a bug in the fast path doesn't crash a
request, it crashes the node, and everyone on the team knows it, and
that little C-shaped dread sits in the codebase forever. You could
stand up a sidecar service. Now you have two deploys, two dashboards,
a protobuf schema to keep in sync, and the next incident spans two
systems and a network hop where there used to be a function call. You
could shell out to a port and serialize everything twice. None of
these are wrong. Teams ship all three every day. They're just taxes,
and once you start paying them you never stop.

The same meeting happens in reverse in Rust shops, and it's almost
funnier. The service is fast, and then it grows up. It needs to hold
connections. It needs sessions, retries, backoff, a way to restart the
piece that's stuck without restarting the piece that isn't. Somebody
builds a supervisor out of tokio tasks and channels. Then a registry.
Then a little message bus. Eighteen months later there's a hand-rolled,
undocumented, slightly haunted OTP living in the repo, and nobody's on
call for it happily.

Here's the observation underneath both meetings: most serious backends
are secretly two systems. There's a coordination layer, connections,
routing, supervision, clustering, the part that has to stay up and
degrade gracefully, and the Erlang runtime has been the best answer
for that layer for decades; it's why the telecoms built it, and why
WhatsApp and Discord reached for it. And there's a computation layer,
parsing, crypto, media, storage engines, where a systems language wins
by a margin nobody argues about. The industry's answer has always been
to pick a runtime for one layer and bolt the other layer on, and the
bolt is where the pain lives.

DREAM is one VM where both layers are native.

Concretely: it's a ground-up Rust implementation of the BEAM. Your
existing `.beam` files run on it, compiled Erlang, Elixir, Gleam, with
behavior checked continuously against real OTP, and a DREAM node joins
a BEAM cluster like any other node. And Rust code runs *inside* it as
real processes: supervised, linked, monitored, visible in observer,
sitting in the same tree as your GenServers. When your Elixir code
calls a Rust process, it writes a plain `GenServer.call`, and it
genuinely cannot tell what language answered. That's not a slogan;
it's a rule the test suite enforces.

## The part where we talk about cost

The reasonable first question about any boundary is what it costs, so
we measured ours instead of guessing. The full method and the raw
numbers live in `docs/rust-interop/15-performance.md`; here's what
they mean.

Calling into Rust costs about what staying in Elixir costs. A call to
a Rust server is the same order of thing as a call to an Elixir
server, actually a touch cheaper, since the native side skips some
interpreter work. Which frees you in a specific way: the language of
any given process is an ergonomics decision, a team decision, a
what-does-this-code-want-to-be decision. The hop doesn't care, so you
don't have to.

What *is* expensive is message passing itself, and here's the part
worth internalizing: it's expensive everywhere. A gen_server round
trip costs a few hundred function calls' worth of work on stock OTP.
It costs about the same over raw tokio channels with no BEAM in
sight. That's not overhead someone forgot to optimize, it's the price
of the process model, and what it buys is isolation, fairness, and
the ability to kill and restart things independently. DREAM doesn't
change that math, which means your instincts about when something
deserves to be a process carry over from any BEAM system, unchanged.

Put those two together and a tipping point falls out. When a request
does almost no work, a lookup, a forward, a counter bump, the cost is
all message-passing and the language of the handler is irrelevant.
When a request does real work, and "real" starts around tens of
microseconds, the Rust body starts winning, and the more work per
request, the more it wins, because Rust simply does the same
computation with far less machinery. Below the tipping point, don't
bother. Above it, it's not close.

## What Erlang is still better at

Suppose the performance conversation went perfectly and none of it
mattered anymore. There are still four things you'd keep in Elixir,
because they're properties of the language itself, and no boundary,
however cheap, changes them.

Hot code reload. An Erlang module can be replaced in a running
system, against live state, across the cluster, while requests are in
flight. Rust code rolls the way native code rolls: restart, redeploy.
DREAM softens that with live state handoff during a roll, which is
more than a NIF ever gave you, but it isn't the same thing as editing
the rules of a running machine. Code that changes every week wants to
be Elixir. Your product logic probably changes every week.

Nobody can starve the scheduler. This one's subtle and it's my
favorite. Erlang has no loops, only function calls, so every piece of
Erlang code yields to the scheduler automatically, all the time, no
matter who wrote it or how badly. A slow handler can't ruin latency
for its neighbors; the bug isn't writable. Rust code on DREAM is fair
by structure, the tiers are built so waiting always yields, and
there's a linter and a watchdog for the rest, but at the end of the
day it's a discipline. Erlang's version is a guarantee. For the code
you wrote last month and reviewed carefully, the discipline is fine.
For the code a contractor wrote two years ago, guarantees are lovely.

A shell into production. At 3am, you can attach to a live Erlang node
and run code that didn't exist five minutes ago, against the actual
state of the actual system. DREAM gives Rust processes honest
introspection, observer shows them, crash reports look normal, you
can read a process's state, but compiled code is compiled; you can't
conjure new behavior into it from a shell. When you're debugging
something truly weird in production, the Erlang side of your system
is where you'll want the weirdness to live.

Crashes that can't spread. Pure Erlang code cannot corrupt shared
memory or take down the VM. Full stop, by construction. A Rust panic
on DREAM is caught and becomes an ordinary process crash, supervisor
restarts it, the node shrugs, which is a massive upgrade over the C
NIF story. But Rust, being a systems language, keeps a few escape
hatches that Erlang simply doesn't have. For the code with the
biggest blast radius, that difference is worth respecting.

## What Rust is still better at

This list is shorter, but it's the reason you're in this document.

Raw computation, by a wide margin, that's the point. No garbage
collector anywhere near your hot path, which is a tail-latency
feature: the handler that never pauses to collect is the handler with
the flat p99.9. Memory density, native structs instead of boxed
terms, which matters enormously when you're holding a million
sessions and your fleet is RAM-bound. The entire crates ecosystem.
And types the compiler actually checks, so adding a message variant
lights up every match statement that forgot about it, at compile time
instead of in production.

The change DREAM makes is that none of this lives in "NIF territory"
anymore, with the fear that phrase carries. A Rust process is a
citizen. It has a pid. It has a supervisor. When it panics you get a
crash report in the same format your tooling already parses, and if
you give it a memory budget, a runaway allocation becomes a process
restart instead of a dead node.

## What this looks like for a few real systems

**The chat fleet.** Say you're running something WhatsApp-shaped:
millions of connections, nearly all idle, and each message that does
arrive needs a few microseconds of routing. Should you rewrite the
handlers in Rust? No, and it's worth being clear about why not. Those
handlers live below the tipping point, they're all message-passing
and no work, so Rust buys you almost nothing there, and meanwhile
this is exactly the system where Erlang's virtues are load-bearing:
you reload routing logic on a live fleet, and no single bad handler
can smear latency across a scheduler. Rewriting it would be trading
away the things keeping you alive for a speedup you can't collect.
What you do instead: move the codecs and the crypto into Rust
processes, the parts that were always NIF-shaped, now safe. And then
measure one unglamorous thing: session state as native Rust structs
instead of Erlang terms can shrink your per-connection memory
substantially, and fleets like this run out of RAM long before they
run out of CPU. The boring win might be the big one.

**The streaming server.** Here's a shape where the honest answer
embarrasses every runtime: the per-packet path shouldn't cross a
process boundary at all. Not an Erlang one, not a Rust one; the
round trip is too expensive everywhere for something you do a
million times a second. Systems like this have always wanted a
split: a control plane that sets up sessions, negotiates, supervises,
and a data plane that moves bytes and touches nothing else. The
telecoms knew this, it's the architecture the BEAM was literally born
into, except the data plane always had to live outside the VM, in
hardware or C, on the far side of a boundary nobody loved. On DREAM
the split lives in one node: the data plane is Rust tasks that never
hop, feeding on shared tables, and the control plane sits above them
in the same supervision tree, watching. One deploy. One place to
look when it breaks. That's not a speedup, it's a whole seam of your
architecture becoming ordinary.

**The Phoenix team.** Maybe the most important story is the one where
almost nothing happens. Your team runs Phoenix. Nobody writes Rust,
nobody plans to. You add a dependency that happens to have a native
backend, and instead of vendoring a `.so` that could kill your node,
its Rust half is declared and compiled in, and the same hex package
runs unmodified on stock BEAM and on DREAM. Your `mix deps.get` still
works. Your release still builds. Months later, when one endpoint
finally crosses the tipping point and someone on the team is curious
about Rust, their first Rust process enters the codebase as a child
spec in a supervision tree they already understand. Adoption looks
like a Tuesday.

**The Rust team.** And the mirror image: you're a Rust shop, your
binary is your world, and you've started building the haunted OTP.
DREAM links into your binary as a crate, roughly the relationship
SQLite has with an app. `cargo add`, and your `main()` can host a
supervision tree, restart strategies included, join a cluster, and
hot-reload orchestration logic, without anyone learning Erlang on day
one. And the cost structure matters here: nothing about your existing
code slows down, because none of it touches the VM. You pay a memory
floor and some binary size for the machinery you've linked, and the
process-model costs apply only to the things you actually put on it.
Which means you can start by supervising one flaky worker, one
percent of the system, and grow from there at your own pace. If some
part of the system later earns the live-ops treatment, the shell, the
reload-while-running lifestyle, Elixir is right there, already inside
your process, already supervised by your tree.

## When you shouldn't use DREAM

We'd rather you figure this out now than in month three, so here's
the honest list.

If your system only has one of the two layers, you don't *need*
DREAM, and it's worth being clear-eyed about that. Worth being
precise about, too, because "don't need" isn't "can't use." A pure
Elixir app runs on DREAM as-is, it's a BEAM, and picks up some
genuinely nice things along the way (a single static binary,
sub-second cold boots), so the real question for that team is the
maturity one below, not fit. And a pure Rust service doesn't have to
choose anything at all: DREAM embeds as a crate, and until you call
into it, it costs you a memory floor and some binary size, not
performance, your code paths never touch it. So the honest framing
isn't "wrong runtime," it's "thin upside, for now." A one-layer
system won't collect DREAM's main prize, and a team that adopts it
anyway should do so knowing they're buying an option on the second
layer, not a benefit today.

If maturity risk is disqualifying for your org, that's a legitimate
answer and we won't argue with it. DREAM is pre-1.0. OTP has
twenty-five years of production scar tissue; DREAM has a serious
differential test suite against it and a young codebase. The
compatibility posture caps your downside, your `.beam` files never
stop being ordinary BEAM code, so the road back to stock OTP stays
open, but a conservative organization should treat this as an engine
swap to pilot carefully, not a default to reach for.

If your workload is pure thin-message fabric and nothing else, stock
OTP is faster today, full stop. DREAM's process machinery is within
shouting distance of C BEAM's and the gap is actively closing, but
"closing" isn't "closed," and with no computation layer to win the
difference back, you'd be paying it for nothing.

If you need hard real-time, neither BEAM nor DREAM is that. And since
fairness for native code is cooperative, a team that won't carry that
discipline shouldn't put latency-critical work in scheduler-resident
Rust. The linter helps. It doesn't absolve.

And if your computation layer is really Python and GPUs, the boundary
that's hurting you isn't the one DREAM solves.

The smaller print, the pinned OTP version per release, no GUI
support, the current gaps, lives in `docs/known-limitations.md`, and
we keep that file honest on purpose.

## Trying it without betting the company

The pilot path is deliberately boring, because boring is what you
want from an engine swap.

Run something you already have. A DREAM node speaks the BEAM's wire
protocol and runs your existing release, so it can join your existing
cluster as one node type among many while stock OTP runs the rest.
Diff the behavior. Diff the numbers. Nothing about this step commits
you to anything.

If that holds, adopt one native crate, ideally some codec you already
depend on, where rolling back means redeploying on stock BEAM and
nothing else. Then write your first Rust process when a workload
actually crosses the tipping point, not before.

The reversibility is structural rather than promised. The Elixir half
of your system never becomes DREAM-specific; it's ordinary BEAM code
on both sides of the decision. The only asset you accumulate that's
particular to DREAM is the Rust crates you chose to write, and those
are ordinary Rust, reusable anywhere, with or without us.

## The short version

If your system is one layer, DREAM is an option you don't need yet,
and holding that option is cheap: a pure BEAM app runs on it
unchanged, a pure Rust app embeds it for a memory floor and nothing
else. If it's two layers, and most systems that matter turn out to
be, then you're
already paying for the seam between them: in deploy surfaces, in
incident scope, in serialization, in the way your org chart bends
around an RPC boundary. DREAM's proposition is that the seam stops
being infrastructure and becomes a function call: Erlang kept for
what only Erlang does, Rust kept for what only Rust does, one process
model underneath both, and a boundary cheap enough, measured, not
promised, that where you draw the line depends on what your workload
looks like, not on what your glue can tolerate.
