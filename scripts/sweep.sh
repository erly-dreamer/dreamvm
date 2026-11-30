#!/usr/bin/env bash
# Run a sequence of labelled steps, run them ALL, and report every failure.
#
# `just` aborts a recipe at its first non-zero line, which is right for a
# pipeline where step N+1 needs step N to have worked, and wrong for a SWEEP --
# a list of independent checks whose whole purpose is to tell you the state of
# the tree. A truncated sweep answers "something is broken"; the question was
# "what is broken". The difference is one diagnosis versus one per iteration:
# a red `just gate` used to hide the three steps below it, so fixing the first
# failure only revealed the second.
#
# Usage, from a shebang `just` recipe:
#
#     recipe:
#         #!/usr/bin/env bash
#         set -uo pipefail
#         source scripts/sweep.sh
#         sweep_step "formatting" 'cargo fmt --check --all'
#         sweep_step "clippy"     'cargo clippy --workspace --all-targets -- -D warnings'
#         sweep_report "recipe"
#
# Each step is one shell command STRING, run in its own `bash -c` exactly as
# `just` would have run that recipe line (with `pipefail`, so a failing stage
# of a pipeline fails the step), so per-step `VAR=value cmd` prefixes,
# pipes, and `cd x && y` keep working and still do not leak into the next step.
#
# `sweep_report` EXITS: it is the last line of the recipe, and it exits non-zero
# whenever any step failed, so a failing sweep still fails.
#
# Deliberately NOT a general test runner: no parallelism (the steps share a
# Cargo target lock and a host), no retries (the project bar is failure = bug),
# no coloured output (these logs are read in CI and in `run-bg` files).

sweep_total=0
sweep_failed_labels=()
sweep_failed_statuses=()
sweep_failed_commands=()

# sweep_step <label> <command>
#
# `label` names the step in the final summary; keep it short and specific
# enough to say what broke without reading the command back.
sweep_step() {
    local label=$1
    shift
    local command="$*"

    sweep_total=$((sweep_total + 1))
    printf '\n===> [%d] %s\n%s\n' "$sweep_total" "$label" "$command"

    local status=0
    bash -c "set -o pipefail; $command" || status=$?

    if [[ $status -ne 0 ]]; then
        # Announce it here as well as in the summary. In a long sweep the
        # streamed position is what ties a failure to the output above it.
        printf '\n!!!! FAILED [%d] %s (exit %d)\n' "$sweep_total" "$label" "$status"
        sweep_failed_labels+=("$label")
        sweep_failed_statuses+=("$status")
        sweep_failed_commands+=("$command")
    fi
}

# sweep_report <name> -- print the summary and exit.
#
# The summary lists ONLY the failures, and truncates each command, because a
# sweep that reports everything is only an improvement while it stays readable:
# the full command is already in the streamed banner above.
sweep_report() {
    local name=$1
    local count=${#sweep_failed_labels[@]}

    if [[ $count -eq 0 ]]; then
        printf '\n==== %s: all %d steps ok\n' "$name" "$sweep_total"
        exit 0
    fi

    printf '\n==== %s: %d of %d steps FAILED\n' "$name" "$count" "$sweep_total"
    local index
    for index in "${!sweep_failed_labels[@]}"; do
        local command=${sweep_failed_commands[$index]}
        if [[ ${#command} -gt 110 ]]; then
            command="${command:0:110}..."
        fi
        printf '  %s (exit %s)\n      %s\n' \
            "${sweep_failed_labels[$index]}" \
            "${sweep_failed_statuses[$index]}" \
            "$command"
    done
    exit 1
}
