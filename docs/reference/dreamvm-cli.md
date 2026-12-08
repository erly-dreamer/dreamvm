# `dreamvm` command reference

Use `dreamvm` to develop a Rust or BEAM project, launch Erlang or Elixir
tools, and inspect a running node. Choose a task below, or run
`dreamvm build --help` for the exact build options in your installation.
`dreamvm --help` lists commands and `dreamvm --version` identifies the executable.

| What do you want to do? | Commands |
| --- | --- |
| [Create, develop, and build a project](cli/project-and-dev.md) | `new`, `init`, `dev`, `run`, `test`, `check`, `build`, `config` |
| [Start a node or contact a cluster](cli/daemon-and-cluster.md) | `daemon`, `cluster`, `doctor` |
| [Debug a failure or inspect a node](cli/debug-and-inspect.md) | `debug`, `inspect`, `top`, `mcp` |
| [Use the Erlang and Elixir tools](cli/beam-launchers.md) | `link` and the OTP and Elixir compatibility launchers |

## Shared options

Put these options after the command that accepts them. The
[configuration reference](configuration.md) explains how they interact with
environment variables and manifest settings.

| Option | What it selects |
| --- | --- |
| `--manifest FILE` | The base project manifest. Most project commands search parent directories for `dreamvm.toml`. A daemon looks in its current directory. |
| `--config FILE` | A runtime configuration file layered over the base manifest. Overrides `DREAMVM_CONFIG`. |
| `--profile NAME` | A named profile in the manifest. Overrides `DREAMVM_PROFILE`. |
| `--locked` | Ignore local configuration on commands that accept it. On `build` it also enforces dependency lockfiles. |
| `--json` | Machine-readable output on commands that offer it, including `config effective`, `check --specs`, `test --sim`, `doctor`, and `top`. |

## Run a project or a single BEAM function (`dreamvm run`)

The [entry rules for `run`](cli/project-and-dev.md#run-a-project-or-a-single-beam-function-dreamvm-run)
cover project directories, copied executables, and calls to exported functions.
For example, `dreamvm run lists:sum/1 '[1,2,3]'` calls Erlang's list sum,
and `dreamvm run Elixir.Enum:sum/1 '[1,2,3]'` calls its Elixir counterpart.

## Compatibility command names (`dreamvm link`)

For scripts that invoke commands such as `erl` or `mix` by name, see
[installing the launchers](cli/beam-launchers.md#compatibility-command-names-dreamvm-link).

## Exit status

DREAM uses status `2` for command-line usage errors. Language-tool
commands preserve tool-specific exit codes (for example, `dreamvm erl` exits
`1` on an invalid emulator flag such as `+P 1000` or `+t 8191`). Main DREAM
subcommands use these conventions:

| Command | Status | Meaning |
| --- | --- | --- |
| `run` (MFA mode) | `0` | Function returned successfully. |
| `run` (MFA mode) | `1` | Function raised an exception or returned no result. |
| `run` (MFA mode) | `3` | Module or export could not be loaded. |
| `run` (MFA mode) | `4` | Internal VM fault. |
| `check` | `0` / `1` / `2` | Checks passed (lint warnings allowed) / check or denied lint failure / invalid usage, config, or unknown lint ID. |
| `check` | `3` | Incomplete lint scan. See the [lint exit rules](cli/project-and-dev.md#validate-config-lint-native-rust-and-verify-beam-specs-dreamvm-check). |
| `test` | `0` / `1` / `2` | Every suite passed / a suite failed or the project could not be prepared / invalid invocation or configuration. |
| `cluster ping` | `0` / `1` | Peer answered / could not be reached. |
| `cluster global-converge` | `0` / `1` | Printed `converged` / printed `divergent` or failed on stderr. |
| `inspect crashdump` | `0` / `2` / `3` | Decoded and printed / file unreadable / invalid dump format or schema. |
