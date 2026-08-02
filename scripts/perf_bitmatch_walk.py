#!/usr/bin/env python3
"""Measure the focused jit_bitmatch:sum32/2 walk with exact tier evidence.

The probe and its zero-iteration control load the same real BEAM module, build
the same input, and run the same short tier warmup. Per-round subtraction then
isolates complete 32-bit field walks from process, loader, compiler, and warmup
work. Instructions are useful preliminary evidence under light concurrency.
Cycles, branch misses, task clock, and any final verdict still require the
quiet-host discipline in docs/perf/quiet-host-measurement.md.
"""

from __future__ import annotations

import argparse
import collections
import csv
import dataclasses
import math
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
from collections.abc import Sequence


ROOT = pathlib.Path(__file__).resolve().parent.parent
EVENTS = ("task-clock", "cycles", "instructions", "branches", "branch-misses")
PERF_EVENTS = ",".join(f"{event}:u" for event in EVENTS)
MIN_RUNNING_PERCENT = 99.0


class MeasurementError(RuntimeError):
    """Focused measurement input, execution, or evidence failure."""


@dataclasses.dataclass(frozen=True)
class ProbeResult:
    """One probe invocation's exact result and internal tier counters."""

    mode: str
    bytes: int
    iterations: int
    fields: int
    result: int
    warmup_cache_insertions: int
    warmup_native_completions: int
    measurement_native_completions: int
    match_attempts: int
    helper_core_entries: int
    unique_projections: int
    shared_fallbacks: int
    cursor_commits: int
    mismatch_rollbacks: int


@dataclasses.dataclass(frozen=True)
class Sample:
    """One probe invocation and its process-scoped perf counters."""

    probe: ProbeResult
    counters: dict[str, float]


def positive_integer(value: str) -> int:
    parsed = int(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def cargo_target_dir() -> pathlib.Path:
    completed = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    import json

    return pathlib.Path(json.loads(completed.stdout)["target_directory"])


def default_probe_path() -> pathlib.Path:
    override = os.environ.get("BITMATCH_PROBE_BIN")
    if override:
        return pathlib.Path(override)
    return cargo_target_dir() / "release" / "examples" / "bitmatch_walk_probe"


def _logical_event(raw: str) -> str | None:
    event = raw.strip().lower()
    if "branch-misses" in event:
        return "branch-misses"
    if "branches" in event:
        return "branches"
    if "task-clock" in event:
        return "task-clock"
    if "instructions" in event:
        return "instructions"
    if "cycles" in event and "ref-cycles" not in event:
        return "cycles"
    return None


def _number(raw: str) -> float:
    text = raw.strip().replace(" ", "")
    if not text or text.startswith("<"):
        raise MeasurementError(
            f"perf counter is unavailable: {raw.strip() or '<empty>'}"
        )
    try:
        value = float(text)
    except ValueError as error:
        raise MeasurementError(f"perf counter is not numeric: {raw!r}") from error
    if not math.isfinite(value) or value < 0:
        raise MeasurementError(f"perf counter is invalid: {raw!r}")
    return value


def parse_perf_stat(text: str) -> dict[str, float]:
    """Parse one ``perf stat -x,`` result and sum hybrid-PMU rows."""

    totals: dict[str, float] = collections.defaultdict(float)
    rows: dict[str, int] = collections.defaultdict(int)
    unavailable: dict[str, int] = collections.defaultdict(int)
    for fields in csv.reader(text.splitlines()):
        if len(fields) < 5:
            continue
        logical = _logical_event(fields[2])
        if logical is None:
            continue
        if any(
            "not counted" in field.lower() or "not supported" in field.lower()
            for field in fields
        ):
            unavailable[logical] += 1
            continue
        value = _number(fields[0])
        try:
            running = float(fields[4].removesuffix("%").strip())
        except ValueError as error:
            raise MeasurementError(
                f"perf has invalid running percentage for {logical}"
            ) from error
        if not math.isfinite(running) or not 0 <= running <= 100:
            raise MeasurementError(
                f"perf has invalid running percentage for {logical}"
            )
        if running < MIN_RUNNING_PERCENT:
            raise MeasurementError(
                f"perf multiplexed {logical}: running percentage {running:.2f}%"
            )
        totals[logical] += value
        rows[logical] += 1

    not_counted = [
        event for event in EVENTS if rows[event] == 0 and unavailable[event] > 0
    ]
    if not_counted:
        raise MeasurementError(f"perf did not count events: {', '.join(not_counted)}")
    missing = [event for event in EVENTS if rows[event] == 0]
    if missing:
        raise MeasurementError(f"perf output is missing events: {', '.join(missing)}")
    if any(totals[event] <= 0 for event in EVENTS):
        raise MeasurementError("perf counters must all be positive")
    return {event: totals[event] for event in EVENTS}


def parse_probe_output(text: str) -> ProbeResult:
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if len(lines) != 1:
        raise MeasurementError("probe must print exactly one nonempty result line")
    values: dict[str, str] = {}
    for field in lines[0].split():
        if "=" not in field:
            raise MeasurementError(f"probe result contains malformed field {field!r}")
        key, value = field.split("=", 1)
        if not key or key in values:
            raise MeasurementError(f"probe result contains duplicate field {key!r}")
        values[key] = value
    expected = {
        "mode",
        "bytes",
        "iterations",
        "fields",
        "result",
        "warmup_cache_insertions",
        "warmup_native_completions",
        "measurement_native_completions",
        "match_attempts",
        "helper_core_entries",
        "unique_projections",
        "shared_fallbacks",
        "cursor_commits",
        "mismatch_rollbacks",
    }
    if set(values) != expected:
        raise MeasurementError(
            "probe result fields differ: "
            f"missing={sorted(expected - set(values))} "
            f"extra={sorted(set(values) - expected)}"
        )
    if values["mode"] not in ("interp", "jit"):
        raise MeasurementError(f"probe returned unknown mode {values['mode']!r}")
    try:
        numeric = {key: int(values[key]) for key in expected if key != "mode"}
    except ValueError as error:
        raise MeasurementError("probe returned a non-integer evidence field") from error
    return ProbeResult(mode=values["mode"], **numeric)


def validate_probe(result: ProbeResult, mode: str, bytes: int, iterations: int) -> None:
    if result.mode != mode or result.bytes != bytes or result.iterations != iterations:
        raise MeasurementError(
            "probe echoed different mode or dimensions: "
            f"expected {mode}/{bytes}/{iterations}, got "
            f"{result.mode}/{result.bytes}/{result.iterations}"
        )
    expected_fields = bytes // 4 * iterations
    if result.fields != expected_fields:
        raise MeasurementError(
            f"probe field count {result.fields} does not match {expected_fields}"
        )
    expected_attempts = expected_fields + iterations
    expected_events = {
        "match_attempts": expected_attempts,
        "helper_core_entries": expected_attempts,
        "unique_projections": expected_attempts,
        "shared_fallbacks": 0,
        "cursor_commits": expected_fields,
        "mismatch_rollbacks": iterations,
    }
    actual_events = {
        key: getattr(result, key)
        for key in (
            "match_attempts",
            "helper_core_entries",
            "unique_projections",
            "shared_fallbacks",
            "cursor_commits",
            "mismatch_rollbacks",
        )
    }
    if actual_events != expected_events:
        raise MeasurementError(
            f"probe binary-match event shape differs: "
            f"expected={expected_events} actual={actual_events}"
        )
    if mode == "jit":
        if result.warmup_cache_insertions <= 0 or result.warmup_native_completions <= 0:
            raise MeasurementError("JIT probe did not prove warm native activation")
        if iterations > 0 and result.measurement_native_completions <= 0:
            raise MeasurementError("JIT probe measured no native completion")
    elif any(
        value != 0
        for value in (
            result.warmup_cache_insertions,
            result.warmup_native_completions,
            result.measurement_native_completions,
        )
    ):
        raise MeasurementError("interpreter probe unexpectedly recorded native work")


def validate_control_pair(control: ProbeResult, workload: ProbeResult) -> None:
    """Require a control and workload to compute the same semantic result."""

    if control.mode != workload.mode or control.bytes != workload.bytes:
        raise MeasurementError("workload and control name different probe dimensions")
    if control.iterations != 0 or control.fields != 0 or workload.iterations <= 0:
        raise MeasurementError("workload and control have invalid iteration dimensions")
    if workload.result != control.result:
        raise MeasurementError(
            f"{workload.mode} workload and control returned different results"
        )


def run_sample(
    perf: str,
    probe: pathlib.Path,
    mode: str,
    bytes: int,
    iterations: int,
    output: pathlib.Path,
    timeout: float,
) -> Sample:
    command = [os.fspath(probe), mode, str(bytes), str(iterations)]
    completed = subprocess.run(
        [
            perf,
            "stat",
            "-x,",
            "--no-big-num",
            "-e",
            PERF_EVENTS,
            "-o",
            os.fspath(output),
            "--",
            *command,
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if completed.returncode != 0:
        detail = completed.stderr.strip() or completed.stdout.strip() or "no output"
        raise MeasurementError(
            f"perf probe exited {completed.returncode} for {mode}/{iterations}: {detail}"
        )
    result = parse_probe_output(completed.stdout)
    validate_probe(result, mode, bytes, iterations)
    return Sample(result, parse_perf_stat(output.read_text(encoding="utf-8")))


def collect(
    perf: str,
    probe: pathlib.Path,
    bytes: int,
    iterations: int,
    repeat: int,
    timeout: float,
) -> dict[str, list[dict[str, float]]]:
    net: dict[str, list[dict[str, float]]] = {"interp": [], "jit": []}
    with tempfile.TemporaryDirectory(prefix="dreamvm-bitmatch-walk-") as directory:
        temp = pathlib.Path(directory)
        for round_index in range(repeat):
            modes = ("interp", "jit") if round_index % 2 == 0 else ("jit", "interp")
            for mode in modes:
                control = run_sample(
                    perf,
                    probe,
                    mode,
                    bytes,
                    0,
                    temp / f"r{round_index}-{mode}-control.csv",
                    timeout,
                )
                workload = run_sample(
                    perf,
                    probe,
                    mode,
                    bytes,
                    iterations,
                    temp / f"r{round_index}-{mode}-work.csv",
                    timeout,
                )
                validate_control_pair(control.probe, workload.probe)
                counters = {
                    event: workload.counters[event] - control.counters[event]
                    for event in EVENTS
                }
                nonpositive = [event for event, value in counters.items() if value <= 0]
                if nonpositive:
                    raise MeasurementError(
                        f"{mode} round {round_index + 1} has nonpositive "
                        f"control-subtracted counters: {', '.join(nonpositive)}"
                    )
                net[mode].append(counters)
            print(f"round {round_index + 1}/{repeat} complete", file=sys.stderr)
    return net


def median_per_field(samples: list[dict[str, float]], fields: int) -> dict[str, float]:
    return {
        event: statistics.median(sample[event] for sample in samples) / fields
        for event in EVENTS
    }


def render(samples: dict[str, list[dict[str, float]]], fields: int, repeat: int) -> str:
    per_field = {
        mode: median_per_field(mode_samples, fields)
        for mode, mode_samples in samples.items()
    }
    lines = [
        "walk-only jit_bitmatch:sum32/2, control-subtracted process counters",
        f"fields per measured invocation: {fields}  interleaved rounds: {repeat}",
        "",
        f"{'mode':<8} {'ins/field':>14} {'cycles/field':>14} "
        f"{'branches/field':>16} {'misses/field':>14} {'task-ns/field':>15}",
    ]
    for mode in ("interp", "jit"):
        values = per_field[mode]
        lines.append(
            f"{mode:<8} {values['instructions']:14.3f} {values['cycles']:14.3f} "
            f"{values['branches']:16.3f} {values['branch-misses']:14.6f} "
            f"{values['task-clock'] * 1_000_000:15.3f}"
        )
    lines.extend(
        [
            "",
            f"JIT/interpreter instruction ratio: "
            f"{per_field['jit']['instructions'] / per_field['interp']['instructions']:.6f}",
            f"JIT/interpreter cycle ratio: "
            f"{per_field['jit']['cycles'] / per_field['interp']['cycles']:.6f}",
            "tier evidence: interp native counters stayed zero; JIT cache insertion and "
            "native completion were required in every process",
            "binary-match evidence: each walk required N+1 attempts, helper entries, "
            "and unique projections, with N commits, one rollback, and zero shared fallback",
            "classification: instructions are preliminary under light concurrency; cycles, "
            "branch misses, task clock, and final claims require a quiet host",
        ]
    )
    return "\n".join(lines)


def arguments(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--probe-bin", type=pathlib.Path)
    parser.add_argument(
        "--perf", default=os.environ.get("PERF", "perf"), help="perf executable"
    )
    parser.add_argument(
        "--bytes",
        type=positive_integer,
        default=int(os.environ.get("BITMATCH_BYTES", "1048576")),
    )
    parser.add_argument(
        "--iterations",
        type=positive_integer,
        default=int(os.environ.get("BITMATCH_ITERS", "64")),
    )
    parser.add_argument(
        "--repeat",
        type=positive_integer,
        default=int(os.environ.get("REPEAT", "3")),
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=float(os.environ.get("TIMEOUT", "300")),
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] = sys.argv[1:]) -> int:
    args = arguments(argv)
    if sys.platform != "linux":
        raise MeasurementError("the process-counter probe currently requires Linux")
    if args.bytes % 4 != 0:
        raise MeasurementError("--bytes must be divisible by four")
    if args.timeout <= 0:
        raise MeasurementError("--timeout must be positive")
    perf = shutil.which(args.perf)
    if perf is None:
        raise MeasurementError(f"perf executable not found: {args.perf}")
    probe = (args.probe_bin or default_probe_path()).resolve()
    if not os.access(probe, os.X_OK):
        raise MeasurementError(
            f"probe not found or not executable: {probe}; build it with "
            "`cargo build --release -p dreamvm-jit-cranelift --example "
            "bitmatch_walk_probe --features unsafe-jit,test-observability`"
        )
    samples = collect(
        perf,
        probe,
        args.bytes,
        args.iterations,
        args.repeat,
        args.timeout,
    )
    fields = args.bytes // 4 * args.iterations
    print(render(samples, fields, args.repeat))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (MeasurementError, subprocess.SubprocessError) as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1) from error
