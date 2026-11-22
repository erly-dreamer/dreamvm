# OTP applications

DREAM's tooling asks you about applications in several places — `dreamvm daemon
--start my_app`, `[[applications]]` in a build manifest,
`VmConfig::start_application`. If you come from Rust, none of that has an
obvious referent.

An *application* is OTP's unit of packaging and startup. This page explains
what that means and where it shows up in DREAM.

Embedded application files are readable through the ordinary file API.
A read-only `file:open/2` or `file:consult/1` on a resolved archive filename
uses its immutable bundled bytes without extracting a host file. Write and
append opens on that backing return `{error, eacces}`. Bundled `priv` assets
also work with ordinary `file:sendfile/2,5` and `socket:sendfile/5`, including
nonblocking continuations. The transfer shares the opened immutable bytes,
preserves the file cursor, and stays under the socket's existing writer and
cancellation lifecycle. Framework static-file handlers can serve these assets
without extracting them to a host directory. Native handle metadata still
requires a host descriptor and returns an unsupported error for bundled bytes.

## What an application is

Three things bundled under a name:

- **A set of modules** — the code.
- **A supervision tree** — started by a callback, so "start the application"
  means "start its root supervisor and everything under it."
- **A configuration environment** — a key/value store scoped to that
  application, readable at runtime.

Plus a declared list of other applications it depends on.

`kernel` and `stdlib` are applications. So is `crypto`, `ssl`, `mnesia`, and
every Hex package you depend on. So is your own code. It is closer to a service
in a systemd unit than to a Rust crate: crates are a compile-time unit, and an
application is a *runtime* unit with a lifecycle.

## Start order comes from dependencies

Because each application declares what it depends on, the runtime can compute a
start order. Asking for one application starts its dependencies first, in
order, and stops them in reverse.

This is why `--start my_app` is usually all you need: `kernel`, `stdlib`, and
anything else your `.app` file names comes up ahead of it, without you
sequencing it by hand.

An application that fails to start aborts the boot rather than leaving a
half-started system. That is deliberate — a node missing a dependency it
declared is not a node you want serving traffic.

## The application environment

Each application carries its own configuration namespace, set from
`sys.config`, from `Application.put_env/3`, or from the application's own
defaults, and read at runtime.

The important property is that it is *live*: a value changed while the node
runs is visible to the next read. Rust code reads it the way BEAM code does,
for example with `node.eval("application", "get_env", ...)`: it is reading VM
state, not a compile-time constant.

## Where applications show up in DREAM

**Starting a node.** `dreamvm daemon --start my_app` starts an application and
its dependencies. Repeat the flag for several.

**Embedding.** A VM created from Rust starts with an empty code path and starts
nothing on its own. The `otp` and `elixir` runtime profiles start their base
applications for you (`kernel` and `stdlib`, plus `elixir`); the `minimal`
profile does not. `VmConfig::start_application("...")` adds an application to
that list.

**Assembly.** `dream.build.toml` embeds applications two ways: a
`[[beam_projects]]` entry runs Mix, rebar3, or Gleam and captures the
application trees it produces, and `[[applications]]` embeds an already-built
tree directly. Either way the executable carries the modules, the dependency
closure, and `priv` resources. See [Application assembly](assembly.md).

**Supervision.** Your Rust services normally appear inside an application's
supervision tree rather than beside it, which is what makes them start, stop,
and restart with everything else. See [Elixir with Rust](elixir-with-rust.md)
and [Supervision](supervision.md).

## If you are coming from Rust

The rough mapping, with the caveat that all analogies here leak:

| Rust | OTP |
| --- | --- |
| Crate | Module set (compile-time) |
| Binary's `main` | Application start callback |
| `Cargo.toml` dependencies | Application dependency list |
| Config file read at startup | Application environment (read live) |
| — | Supervision tree |

The piece with no Rust equivalent is the supervision tree, and it is the reason
applications exist as a runtime concept at all: an application is not just code
that got linked, it is a running thing that can be started, stopped, and
restarted as a unit.

## What to read next

- [Application assembly](assembly.md) — packaging applications into one
  executable.
- [Supervision](supervision.md) — the tree an application starts.
- [Deployment](deployment.md) — `--start`, release trees, and boot.
