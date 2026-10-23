#!/usr/bin/env python3
"""Compare fixed-work release executables with pinned A/A and interleaved A/B.

Workloads must print work_digest=<value> and enforce their own correctness checks,
or match the complete output supplied through --expected-stdout.
Hardware counters, task CPU time and raw output are retained in the JSON artifact.
This runner does not decide acceptance or certify that the host is quiet.
"""

import argparse
import hashlib
import json
import math
import os
import platform
from pathlib import Path
import re
import signal
import statistics
import subprocess
import time
import sys


def cpu_snapshot():
    return "\n".join(line for line in Path("/proc/stat").read_text().splitlines()
                     if line.startswith("cpu")) + "\n"


def environment_snapshot():
    """Record host evidence without inferring quietness from a load average."""
    proc = Path("/proc")
    return {
        "time_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "platform": platform.platform(),
        "cpu_affinity": sorted(os.sched_getaffinity(0)),
        "loadavg": (proc / "loadavg").read_text(),
        "cpu_stat": cpu_snapshot(),
        "cpu_model": next(line.split(":", 1)[1].strip() for line in
                          (proc / "cpuinfo").read_text().splitlines()
                          if line.startswith("model name")),
        "processes": subprocess.check_output(
            ["ps", "-eo", "comm,stat,pcpu", "--sort=-pcpu"], text=True
        ).splitlines()[:25],
        "perf_version": subprocess.check_output(["perf", "--version"], text=True).strip(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--cpu", required=True)
    parser.add_argument("--output", required=True, type=Path,
                        help="raw session JSON destination outside DREAM and erly checkouts")
    parser.add_argument("--peak-rss", action="store_true", help="measure wait4 process maximum RSS alongside CPU counters")
    parser.add_argument("--task-cpu", choices=("perf-task-clock", "wait4-total"), default="perf-task-clock",
                        help="use scheduled perf task-clock, or wait4 child user-plus-system CPU")
    parser.add_argument("--reps", type=int, default=7)
    parser.add_argument("--expected-stdout", type=Path,
                        help="file containing the complete expected stdout, including newlines")
    parser.add_argument("--timeout", type=float, default=120,
                        help="per-invocation deadline in seconds, including wrapper startup")
    parser.add_argument("--env", action="append", default=[])
    parser.add_argument("arguments", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if any(
        (parent / ".git").exists()
        and ((parent / "crates/dreamvm").is_dir()
             or (parent / "crates/erly-symbols").is_dir())
        for parent in args.output.resolve().parents
    ):
        parser.error("--output must be outside DREAM and erly checkouts")
    if args.reps < 1:
        parser.error("use a positive repetition count")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("use a finite positive timeout")
    expected_stdout = (args.expected_stdout.read_bytes()
                       if args.expected_stdout is not None else None)
    env = dict(os.environ, LC_ALL="C")
    for assignment in args.env:
        key, value = assignment.split("=", 1)
        env[key] = value
    arguments = args.arguments
    if arguments[:1] == ["--"]:
        arguments = arguments[1:]
    records = []
    digest = None

    def run(binary, phase, leg, repetition):
        nonlocal digest
        command = ["taskset", "-c", args.cpu, "perf", "stat", "-x", ";",
                   "-e", "instructions:u,cycles:u,task-clock:u", "--",
                   *([sys.executable, str(Path(__file__).with_name("perf-peak-rss.py").resolve())] if args.peak_rss or args.task_cpu == "wait4-total" else []),
                   str(binary.resolve()), *arguments]
        cpu_before = cpu_snapshot()
        process = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE,
                                   start_new_session=True)
        try:
            stdout, stderr = process.communicate(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            stdout, stderr = process.communicate()
            raise RuntimeError(
                f"{phase}/{leg}/{repetition} exceeded {args.timeout}s; "
                f"stdout={stdout!r}, stderr={stderr!r}"
            ) from None
        # Check the original bytes below; escape non-text output only for the
        # human-readable capture retained outside the repository.
        result = subprocess.CompletedProcess(
            command, process.returncode,
            stdout.decode("utf-8", errors="backslashreplace"),
            stderr.decode("utf-8", errors="backslashreplace"),
        )
        result.check_returncode()
        cpu_after = cpu_snapshot()
        if expected_stdout is not None:
            if stdout != expected_stdout:
                raise RuntimeError(f"unexpected complete stdout: {stdout!r}")
            observed_digest = hashlib.sha256(stdout).hexdigest()
        else:
            observed = re.search(r"work_digest=([^\s]+)", result.stdout)
            if observed is None:
                raise RuntimeError("workload did not supply a correctness digest")
            observed_digest = observed[1]
        if digest is not None and observed_digest != digest:
            raise RuntimeError("work differs between comparison legs")
        digest = observed_digest
        metrics = {}
        for line in result.stderr.splitlines():
            fields = line.split(";")
            if len(fields) < 3:
                continue
            event = fields[2]
            key = next((name for name in ("instructions", "cycles", "task-clock")
                        if name in event), None)
            if key is None:
                continue
            try:
                value = float(fields[0].replace(",", ""))
            except ValueError:
                continue  # The unused PMU on a hybrid host has no counted row.
            expected_unit = "msec" if key == "task-clock" else ""
            if fields[1] != expected_unit or len(fields) < 5:
                raise RuntimeError(f"unexpected counter fields: {line}")
            if float(fields[4]) < 99.5:
                raise RuntimeError(f"partially scheduled counter: {line}")
            metrics[key] = metrics.get(key, 0.0) + value
        if set(metrics) != {"instructions", "cycles", "task-clock"}:
            raise RuntimeError(f"missing usable counters: {result.stderr}")
        if args.task_cpu == "wait4-total":
            # task-clock counts scheduled context time even with :u; wait4
            # independently accounts for the actual child's user+system CPU.
            child_cpu = re.search(r"child_task_cpu_msec=([\d.]+)", result.stderr)
            if child_cpu is None:
                raise RuntimeError("wait4 wrapper did not report child task CPU")
            metrics["perf-task-clock"] = metrics["task-clock"]
            metrics["task-clock"] = float(child_cpu[1])
        if args.peak_rss:
            rss = re.search(r"peak_rss_kib=(\d+)", result.stderr)
            if rss is None:
                raise RuntimeError("wait4 wrapper did not report peak RSS")
            metrics["peak-rss-kib"] = int(rss[1])
        records.append(dict(phase=phase, leg=leg, repetition=repetition,
                            metrics=metrics, stdout=result.stdout, stderr=result.stderr,
                            cpu_stat_before=cpu_before, cpu_stat_after=cpu_after))

    environment_before = environment_snapshot()
    # Warm page/cache and initialization paths symmetrically; keep these raw too.
    run(args.baseline, "warm", "A", 0)
    run(args.candidate, "warm", "B", 0)
    for phase in ("AA", "AB"):
        for repetition in range(args.reps):
            legs = [("A", args.baseline),
                    ("B", args.baseline if phase == "AA" else args.candidate)]
            if repetition % 2:
                legs.reverse()
            for leg, binary in legs:
                run(binary, phase, leg, repetition)
    summary = {}
    for phase in ("AA", "AB"):
        summary[phase] = {}
        for metric in ("instructions", "cycles", "task-clock", *(["perf-task-clock"] if args.task_cpu == "wait4-total" else []), *(["peak-rss-kib"] if args.peak_rss else [])):
            samples = {leg: [row["metrics"][metric] for row in records
                             if row["phase"] == phase and row["leg"] == leg]
                       for leg in ("A", "B")}
            medians = {leg: statistics.median(values) for leg, values in samples.items()}
            summary[phase][metric] = dict(medians, delta_pct=100 * (medians["B"] / medians["A"] - 1),
                                          ranges={leg: [min(v), max(v)] for leg, v in samples.items()})
    artifact = dict(environment_before=environment_before,
                    environment_after=environment_snapshot(), cpu=args.cpu, task_cpu=args.task_cpu, peak_rss=args.peak_rss, env=args.env, arguments=arguments, work_digest=digest,
                    output_check="complete-stdout" if expected_stdout is not None else "work-digest",
                    timeout_seconds=args.timeout,
                    binaries={leg: dict(path=str(path.resolve()),
                                        sha256=hashlib.sha256(path.read_bytes()).hexdigest())
                              for leg, path in (("A", args.baseline), ("B", args.candidate))},
                    summary=summary, records=records)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(artifact, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
