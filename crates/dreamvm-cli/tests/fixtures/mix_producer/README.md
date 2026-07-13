# Mix producer fixture

This small production Mix project has one locked Hex dependency (`telemetry`)
and one `priv` resource. The strict application-build acceptance copies it to
a temporary directory, lets `dreamvm build` run the declared Mix producer, and
then deletes the complete project tree before executing the assembled binary.

The pinned dependency archive must already be available to Hex. DREAM invokes
normal `mix deps.get --check-locked`; remote tool acquisition and a DREAM-owned
offline object cache are deliberately separate follow-up work.
