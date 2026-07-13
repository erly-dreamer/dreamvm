# Mix producer fixture

This small production Mix project has one reviewed path dependency and one
`priv` resource. The strict application-build acceptance copies it to a
temporary directory, lets `dreamvm build` run the declared Mix producer, and
then deletes the complete project tree before executing the assembled binary.
The copied project contains stale `_build` and `deps` entries; the acceptance
checks that neither enters the assembled application graph.

DREAM invokes normal `mix deps.get --check-locked` with private build and
dependency paths. The path dependency proves declared source inputs remain
usable without borrowing package-manager state. Remote tool acquisition and a
DREAM-owned offline package cache are separate work.
