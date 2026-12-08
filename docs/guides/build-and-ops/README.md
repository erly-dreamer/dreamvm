# Build and operate a DREAM application

Ship an Erlang or Elixir service, its private files, and any Rust components
in one executable that a compatible host can run without installing compilers.
You'll test that executable in an empty directory, tune it for the target,
and give your service manager a readiness check and a shutdown deadline.

| Start here | What you'll do |
| --- | --- |
| [Single binaries and boot snapshots](01-single-binary-and-snapshots.md) | Package a Mix or rebar3 application, read an embedded file, and time startup with and without a snapshot. |
| [Code generation, tree-shaking, and cross-builds](02-codegen-shaking-and-cross-builds.md) | Choose when BEAM functions become native code, keep modules selected at runtime, and build for the machine that will run them. If Cargo owns your executable, package BEAM code from a build script. |
| [Production daemons and releases](03-production-daemons-and-releases.md) | Start a copied binary or a Mix or rebar3 release, check that the application serves traffic, and configure shutdown under systemd or Kubernetes. |

If you're taking over an existing deployment, you can start with the daemon
chapter and use the exact binary you'll put into service. For a working
project that spans all three chapters, try the
[Elixir and Rust token service](../../../examples/13-single-binary-and-ops/README.md).
