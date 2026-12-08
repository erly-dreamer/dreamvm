# Build and operate a DREAM application

What does your service need on the machine where it runs? With DREAM you can
ship an Elixir application, its private files, and a Rust service in one
executable. The build machine supplies the compilers. The deployment host
supplies the settings, secrets, and connections that belong to that instance.

| Start here | What you'll do |
| --- | --- |
| [Single binaries and boot snapshots](01-single-binary-and-snapshots.md) | Copy a Mix application into an empty directory, read an embedded file, and time startup with and without a snapshot. |
| [Code generation, tree-shaking, and cross-builds](02-codegen-shaking-and-cross-builds.md) | Choose when BEAM functions become native code, keep modules selected at runtime, and build for the machine that will run them. If Cargo owns your executable, package BEAM code from a build script. |
| [Production daemons and releases](03-production-daemons-and-releases.md) | Start a copied binary or an existing Mix release, check that Phoenix serves a request, and let systemd or a container manager own readiness and shutdown. |

If you're taking over an existing deployment, you can start with the daemon
chapter and use the exact binary you'll put into service. For a working
project that spans all three chapters, try the
[Elixir and Rust token service](../../../examples/13-single-binary-and-ops/README.md).
