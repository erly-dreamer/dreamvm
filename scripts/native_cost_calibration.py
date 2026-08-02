#!/usr/bin/env python3
"""Collect reproducible advisory work evidence for linked native functions.

This is maintainer instrumentation.  It measures user-space hardware counters,
not BEAM reductions, and never writes or installs a runtime cost table.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import statistics
import subprocess
import tempfile
from collections import defaultdict
from pathlib import Path
from typing import Any, Iterable


SCHEMA_VERSION = 2
SIDECAR_SCHEMA_VERSION = 2
EVIDENCE_BASIS = "dreamvm.native-costs.advisory-work-evidence.v2"
SUBJECT_BASIS = "dreamvm.native-costs.measurement-subject.v1"
EXECUTION_CONTRACT = "repeatable-side-effect-free"
OBSERVATION_DISPOSITION = "advisory-physical-work-only"
EVENTS = ("instructions", "cycles", "task-clock")
PERF_EVENTS = "instructions:u,cycles:u,task-clock:u"
MIN_RUNNING_PERCENT = 99.0
FLAT_RELATIVE_RANGE = 0.10
GROWING_MIN_R_SQUARED = 0.90


class CalibrationError(ValueError):
    """The calibration input or measurement is incomplete or ambiguous."""


def canonical_json(value: Any) -> str:
    """Encode one stable JSON value for evidence hashing and output."""

    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def sha256_json(value: Any) -> str:
    return hashlib.sha256(canonical_json(value).encode()).hexdigest()


def sha256_hex_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _completed_tool(command: list[str]) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(command, capture_output=True, text=True, check=False)
    except OSError:
        return None


def _perf_provenance(perf: str) -> dict[str, Any]:
    completed = _completed_tool([perf, "--version"])
    if completed is None:
        return {"available": False, "diagnostic": "perf command unavailable"}
    if completed.returncode != 0:
        return {
            "available": False,
            "diagnostic": f"perf --version exited {completed.returncode}",
        }
    output = " ".join(completed.stdout.split())
    prefix = "perf version "
    if not output.startswith(prefix) or not output[len(prefix) :]:
        return {"available": False, "diagnostic": "unrecognized perf version output"}
    return {"available": True, "version": output[len(prefix) :]}


def _rustc_provenance(rustc: str) -> dict[str, Any]:
    completed = _completed_tool([rustc, "-vV"])
    if completed is None:
        return {"available": False, "diagnostic": "rustc command unavailable"}
    if completed.returncode != 0:
        return {
            "available": False,
            "diagnostic": f"rustc -vV exited {completed.returncode}",
        }
    lines = [line.strip() for line in completed.stdout.splitlines() if line.strip()]
    if not lines or not lines[0].startswith("rustc "):
        return {"available": False, "diagnostic": "unrecognized rustc -vV output"}
    fields = {}
    for line in lines[1:]:
        name, separator, value = line.partition(":")
        if separator:
            key = name.strip().lower().replace("-", "_").replace(" ", "_")
            fields[key] = value.strip()
    return {
        "available": True,
        "version": lines[0].removeprefix("rustc "),
        "release": fields.get("release"),
        "commit_hash": fields.get("commit_hash"),
        "commit_date": fields.get("commit_date"),
        "host": fields.get("host"),
        "llvm_version": fields.get("llvm_version"),
        "verbose_sha256": sha256_hex_bytes("\n".join(lines).encode()),
    }


def _cpu_model(cpuinfo_text: str) -> dict[str, Any]:
    for line in cpuinfo_text.splitlines():
        name, separator, value = line.partition(":")
        if separator and name.strip() in ("model name", "Hardware", "Processor"):
            normalized = " ".join(value.split())
            if normalized:
                return {"available": True, "model": normalized}
    return {"available": False, "diagnostic": "CPU model absent from /proc/cpuinfo"}


def _affinity(cpus: set[int]) -> dict[str, Any]:
    ordered = sorted(cpus)
    if not ordered:
        return {"available": False, "diagnostic": "process affinity is empty"}
    ranges = []
    start = previous = ordered[0]
    for cpu in ordered[1:]:
        if cpu == previous + 1:
            previous = cpu
            continue
        ranges.append(str(start) if start == previous else f"{start}-{previous}")
        start = previous = cpu
    ranges.append(str(start) if start == previous else f"{start}-{previous}")
    return {"available": True, "cpus": ordered, "display": ",".join(ranges)}


def collect_host_provenance(
    perf: str,
    rustc: str = "rustc",
    *,
    cpuinfo_text: str | None = None,
    affinity: set[int] | None = None,
) -> dict[str, Any]:
    if cpuinfo_text is None:
        try:
            cpuinfo_text = Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
        except OSError:
            cpuinfo_text = ""
    if affinity is None:
        try:
            affinity = set(os.sched_getaffinity(0))
        except (AttributeError, OSError):
            affinity = set()
    return {
        "platform": {
            "system": platform.system(),
            "kernel_release": platform.release(),
            "machine": platform.machine(),
        },
        "cpu": _cpu_model(cpuinfo_text),
        "process_affinity": _affinity(affinity),
        "perf": _perf_provenance(perf),
        "rustc": _rustc_provenance(rustc),
    }


def census_build_provenance(census: dict[str, Any]) -> dict[str, Any]:
    build = census.get("build")
    if not isinstance(build, dict):
        return {
            "available": False,
            "diagnostic": "census has no assembled-build provenance",
        }
    return {
        "available": True,
        "runtime_profile": build.get("runtime_profile"),
        "rust_target": build.get("rust_target"),
        "manifest_sha256": build.get("manifest_sha256"),
        "lockfile_sha256": build.get("lockfile_sha256"),
        "otp_archive_sha256": build.get("otp_archive_sha256"),
        "elixir_archive_sha256": build.get("elixir_archive_sha256"),
    }


def verify_executable(executable: Path, census: dict[str, Any], phase: str) -> str:
    subject = census.get("executable")
    expected = subject.get("sha256") if isinstance(subject, dict) else None
    if not isinstance(expected, str) or len(expected) != 64:
        raise CalibrationError("native-cost census has no executable fingerprint")
    actual = sha256_file(executable)
    if actual != expected:
        raise CalibrationError(f"measured executable changed {phase}")
    return actual


def _number(raw: str) -> float:
    text = raw.strip().replace(" ", "")
    if not text or text.startswith("<"):
        raise CalibrationError(f"perf counter is unavailable: {raw.strip() or '<empty>'}")
    try:
        value = float(text)
    except ValueError as error:
        raise CalibrationError(f"perf counter is not numeric: {raw!r}") from error
    if not math.isfinite(value) or value < 0:
        raise CalibrationError(f"perf counter is invalid: {raw!r}")
    return value


def _logical_event(raw: str) -> str | None:
    event = raw.strip().lower()
    if "task-clock" in event:
        return "task-clock"
    if "instructions" in event:
        return "instructions"
    if "cycles" in event and "ref-cycles" not in event:
        return "cycles"
    return None


def parse_perf_stat(text: str) -> dict[str, float]:
    """Parse `perf stat -x,` output, summing hybrid-PMU event rows."""

    totals: dict[str, float] = defaultdict(float)
    rows: dict[str, int] = defaultdict(int)
    unavailable: dict[str, int] = defaultdict(int)
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        fields = [field.strip() for field in line.split(",")]
        if len(fields) < 5:
            continue
        logical = _logical_event(fields[2])
        if logical is None:
            continue
        if any("not counted" in field.lower() or "not supported" in field.lower() for field in fields):
            # Hybrid perf creates one event per core PMU. A process that stays
            # on one core class commonly leaves the sibling row not counted;
            # accept that row only when another row counted the logical event.
            unavailable[logical] += 1
            continue
        value = _number(fields[0])

        # The perf-stat(1) CSV contract for this non-interval invocation is:
        # value, unit, event, event-runtime, pcnt-running, [variance],
        # [metric-value], [metric-unit]. Never scan trailing metric fields as
        # percentages: IPC and similar values are commonly in the 0..100 range.
        percentage_text = fields[4].removesuffix("%").strip()
        try:
            percentage = float(percentage_text)
        except ValueError as error:
            raise CalibrationError(f"perf has invalid running percentage for {logical}") from error
        if not math.isfinite(percentage) or not 0 <= percentage <= 100:
            raise CalibrationError(f"perf has invalid running percentage for {logical}")
        if percentage < MIN_RUNNING_PERCENT:
            raise CalibrationError(
                f"perf multiplexed {logical}: running percentage {percentage:.2f}%"
            )
        totals[logical] += value
        rows[logical] += 1

    not_counted = [event for event in EVENTS if rows[event] == 0 and unavailable[event] > 0]
    if not_counted:
        raise CalibrationError(f"perf did not count events: {', '.join(not_counted)}")
    missing = [event for event in EVENTS if rows[event] == 0]
    if missing:
        raise CalibrationError(f"perf output is missing events: {', '.join(missing)}")
    if any(totals[event] <= 0 for event in EVENTS):
        raise CalibrationError("perf counters must all be positive")
    return {event: totals[event] for event in EVENTS}


def linear_fit(points: Iterable[tuple[float, float]]) -> dict[str, float]:
    values = list(points)
    if len(values) < 2 or len({x for x, _ in values}) < 2:
        raise CalibrationError("a slope requires at least two distinct iteration counts")
    x_mean = statistics.fmean(x for x, _ in values)
    y_mean = statistics.fmean(y for _, y in values)
    denominator = sum((x - x_mean) ** 2 for x, _ in values)
    if denominator <= 0:
        raise CalibrationError("slope denominator is zero")
    slope = sum((x - x_mean) * (y - y_mean) for x, y in values) / denominator
    intercept = y_mean - slope * x_mean
    residual_sum = sum((y - (intercept + slope * x)) ** 2 for x, y in values)
    total_sum = sum((y - y_mean) ** 2 for _, y in values)
    r_squared = 1.0 if total_sum == 0 and residual_sum == 0 else 1.0 - residual_sum / total_sum
    return {
        "slope": slope,
        "intercept": intercept,
        "r_squared": max(0.0, min(1.0, r_squared)),
        "residual_sum_squares": residual_sum,
    }


def _relative_spread(values: list[float]) -> float:
    median = statistics.median(values)
    return (max(values) - min(values)) / max(1.0, abs(median))


def counter_slope(
    samples: dict[int, list[dict[str, float]]], noise_threshold: float
) -> dict[str, Any]:
    if not 0 < noise_threshold < 1:
        raise CalibrationError("noise threshold must be between zero and one")
    points = []
    spreads: dict[str, float] = {}
    for iterations in sorted(samples):
        counters = samples[iterations]
        if len(counters) < 3:
            raise CalibrationError("each iteration count requires at least three rounds")
        instructions = [sample["instructions"] for sample in counters]
        spread = _relative_spread(instructions)
        spreads[str(iterations)] = spread
        if spread > noise_threshold:
            raise CalibrationError(
                f"instruction samples are noisy at {iterations} iterations: "
                f"relative spread {spread:.6f} exceeds {noise_threshold:.6f}"
            )
        points.append((float(iterations), statistics.median(instructions)))
    round_counts = {len(counters) for counters in samples.values()}
    if len(round_counts) != 1:
        raise CalibrationError("iteration counts must have the same number of rounds")
    round_slopes = [
        linear_fit(
            (float(iterations), samples[iterations][round_index]["instructions"])
            for iterations in sorted(samples)
        )["slope"]
        for round_index in range(next(iter(round_counts)))
    ]
    if any(slope <= 0 for slope in round_slopes):
        raise CalibrationError("every round must have a positive instruction slope")
    slope_spread = _relative_spread(round_slopes)
    if slope_spread > noise_threshold:
        raise CalibrationError(
            "instruction slopes are noisy across rounds: "
            f"relative spread {slope_spread:.6f} exceeds {noise_threshold:.6f}"
        )

    fit = linear_fit(points)
    if fit["slope"] <= 0:
        raise CalibrationError("instruction-vs-iteration slope must be positive")
    return {
        "instructions_per_call": fit["slope"],
        "fixed_instructions": fit["intercept"],
        "r_squared": fit["r_squared"],
        "residual_sum_squares": fit["residual_sum_squares"],
        "relative_spread_by_iterations": spreads,
        "relative_slope_spread": slope_spread,
    }


def classify_work(points: list[tuple[int, float]]) -> dict[str, Any]:
    ordered = sorted(points)
    if len(ordered) < 3 or len({x for x, _ in ordered}) < 3:
        return {
            "classification": "indeterminate",
            "reason": "at least three distinct work-unit cases are required",
            "fit": None,
        }
    work = [value for _, value in ordered]
    relative_range = (max(work) - min(work)) / max(1.0, abs(statistics.median(work)))
    fit = linear_fit((float(x), y) for x, y in ordered)
    fit_record = {
        "instructions_per_work_unit": fit["slope"],
        "fixed_body_instructions": fit["intercept"],
        "r_squared": fit["r_squared"],
        "residual_sum_squares": fit["residual_sum_squares"],
        "relative_range": relative_range,
    }
    if relative_range <= FLAT_RELATIVE_RANGE:
        return {"classification": "flat", "reason": "work stayed within the flat range", "fit": fit_record}
    if fit["slope"] > 0 and fit["r_squared"] >= GROWING_MIN_R_SQUARED:
        return {
            "classification": "growing",
            "reason": "positive work-unit slope with a stable linear fit",
            "fit": fit_record,
        }
    return {
        "classification": "indeterminate",
        "reason": "samples were neither flat nor a stable positive growth fit",
        "fit": fit_record,
    }


def is_observable_entry(entry: dict[str, Any]) -> bool:
    """Return whether the offline subject may observe this exact entry."""

    policy = (entry.get("cost_origin"), entry.get("disposition"))
    return (
        entry.get("pole") == "stateless"
        and entry.get("authoring_surface") == "dream-bif"
        and entry.get("evaluated_shape") == "constant"
        and isinstance(entry.get("evaluated_constant"), int)
        and not isinstance(entry.get("evaluated_constant"), bool)
        and entry.get("schedule") == "normal"
        and entry.get("charge_owner") == "descriptor"
        and entry.get("capability") is None
        and policy
        in {
            ("default", "eligible-default-advisory"),
            ("explicit", "source-explicit-authoritative"),
        }
    )


def validate_census_and_sidecar(
    census: dict[str, Any], sidecar: dict[str, Any]
) -> list[dict[str, Any]]:
    if census.get("schema_version") != 1 or not isinstance(census.get("entries"), list):
        raise CalibrationError("native-cost census must use schema version 1")
    inventory_hash = census.get("semantic_inventory_sha256")
    if not isinstance(inventory_hash, str) or len(inventory_hash) != 64:
        raise CalibrationError("native-cost census has no semantic inventory fingerprint")
    if sidecar.get("schema_version") != SIDECAR_SCHEMA_VERSION:
        raise CalibrationError(f"sidecar must use schema version {SIDECAR_SCHEMA_VERSION}")
    if sidecar.get("semantic_inventory_sha256") != inventory_hash:
        raise CalibrationError("sidecar semantic inventory fingerprint is stale")
    cases = sidecar.get("cases")
    if not isinstance(cases, list) or not cases:
        raise CalibrationError("sidecar must contain at least one checked case")

    entries = {entry.get("identity"): entry for entry in census["entries"]}
    seen: set[str] = set()
    validated = []
    for case in cases:
        if not isinstance(case, dict):
            raise CalibrationError("every sidecar case must be an object")
        case_id = case.get("id")
        if not isinstance(case_id, str) or not case_id or case_id in seen:
            raise CalibrationError("sidecar case ids must be unique non-empty strings")
        seen.add(case_id)
        identity = case.get("identity")
        entry = entries.get(identity)
        if entry is None:
            raise CalibrationError(f"sidecar case {case_id!r} names an absent identity")
        if case.get("fingerprint_sha256") != entry.get("fingerprint_sha256"):
            raise CalibrationError(f"sidecar case {case_id!r} has a stale entry fingerprint")
        if not is_observable_entry(entry):
            raise CalibrationError(f"sidecar case {case_id!r} is not observable")
        if case.get("execution_contract") != EXECUTION_CONTRACT:
            raise CalibrationError(
                f"sidecar case {case_id!r} must declare execution_contract "
                f"{EXECUTION_CONTRACT!r}"
            )
        axis = case.get("axis")
        if not isinstance(axis, dict) or not all(
            isinstance(axis.get(field), str) and axis[field] for field in ("name", "unit")
        ):
            raise CalibrationError(f"sidecar case {case_id!r} has no named work axis")
        work_units = case.get("work_units")
        if isinstance(work_units, bool) or not isinstance(work_units, int) or work_units < 0:
            raise CalibrationError(f"sidecar case {case_id!r} has invalid work_units")
        args_hex = case.get("args_etf_hex")
        if not isinstance(args_hex, str) or len(args_hex) % 2 or any(
            character not in "0123456789abcdefABCDEF" for character in args_hex
        ):
            raise CalibrationError(f"sidecar case {case_id!r} has invalid ETF hex")
        checked = dict(case)
        checked["entry"] = entry
        validated.append(checked)
    return validated


def _subject_command(
    executable: Path, case: dict[str, Any], iterations: int, mode: str
) -> list[str]:
    return [
        str(executable),
        "__native-cost-subject",
        "--identity",
        case["identity"],
        "--fingerprint",
        case["fingerprint_sha256"],
        "--args-etf-hex",
        case["args_etf_hex"],
        "--iterations",
        str(iterations),
        "--mode",
        mode,
    ]


def run_perf_subject(
    perf: str, executable: Path, case: dict[str, Any], iterations: int, mode: str
) -> tuple[dict[str, float], dict[str, Any]]:
    with tempfile.NamedTemporaryFile(prefix="dream-native-cost-perf-", delete=False) as output:
        perf_output = Path(output.name)
    try:
        command = [
            perf,
            "stat",
            "--no-metric-only",
            "-x,",
            "-e",
            PERF_EVENTS,
            "-o",
            str(perf_output),
            "--",
        ]
        command.extend(_subject_command(executable, case, iterations, mode))
        completed = subprocess.run(command, capture_output=True, text=True, check=False)
        if completed.returncode != 0:
            diagnostic = completed.stderr.strip() or completed.stdout.strip()
            raise CalibrationError(f"native-cost perf subject failed: {diagnostic}")
        try:
            subject = json.loads(completed.stdout)
        except json.JSONDecodeError as error:
            raise CalibrationError("native-cost subject did not emit one JSON object") from error
        counters = parse_perf_stat(perf_output.read_text(encoding="utf-8", errors="replace"))
        return counters, subject
    finally:
        perf_output.unlink(missing_ok=True)


def validate_subject(
    subject: dict[str, Any], census: dict[str, Any], case: dict[str, Any], iterations: int, mode: str
) -> None:
    expected = {
        "schema_version": 1,
        "basis": SUBJECT_BASIS,
        "semantic_hash_basis": census["semantic_hash_basis"],
        "semantic_inventory_sha256": census["semantic_inventory_sha256"],
        "identity": case["identity"],
        "fingerprint_sha256": case["fingerprint_sha256"],
        "mode": mode,
        "arity": case["entry"]["arity"],
        "args_etf_sha256": sha256_hex_bytes(bytes.fromhex(case["args_etf_hex"])),
        "warmup_iterations": 64,
        "iterations": iterations,
    }
    for field, value in expected.items():
        if subject.get(field) != value:
            raise CalibrationError(f"native-cost subject returned mismatched {field}")
    outcome = subject.get("outcome_etf_sha256")
    if not isinstance(outcome, str) or len(outcome) != 64:
        raise CalibrationError("native-cost subject returned no outcome checksum")


def measure_case(
    perf: str,
    executable: Path,
    census: dict[str, Any],
    case: dict[str, Any],
    iteration_counts: list[int],
    rounds: int,
    noise_threshold: float,
) -> dict[str, Any]:
    samples: dict[str, dict[int, list[dict[str, float]]]] = {
        "target": defaultdict(list),
        "control": defaultdict(list),
    }
    outcomes: dict[str, set[str]] = {"target": set(), "control": set()}
    raw_runs = []
    for round_index in range(rounds):
        for level_index, iterations in enumerate(iteration_counts):
            modes = ["target", "control"]
            if (round_index + level_index) % 2:
                modes.reverse()
            for mode in modes:
                counters, subject = run_perf_subject(perf, executable, case, iterations, mode)
                validate_subject(subject, census, case, iterations, mode)
                samples[mode][iterations].append(counters)
                outcomes[mode].add(subject["outcome_etf_sha256"])
                raw_runs.append(
                    {
                        "round": round_index,
                        "iterations": iterations,
                        "mode": mode,
                        "counters": counters,
                        "outcome_etf_sha256": subject["outcome_etf_sha256"],
                    }
                )
    for mode in ("target", "control"):
        if len(outcomes[mode]) != 1:
            raise CalibrationError(f"{case['id']!r} {mode} outcome changed across runs")
    target_fit = counter_slope(samples["target"], noise_threshold)
    control_fit = counter_slope(samples["control"], noise_threshold)
    body = target_fit["instructions_per_call"] - control_fit["instructions_per_call"]
    if body < 0:
        if abs(body) > noise_threshold * target_fit["instructions_per_call"]:
            raise CalibrationError(f"{case['id']!r} target slope is materially below its control")
        body = 0.0
    return {
        "id": case["id"],
        "work_units": case["work_units"],
        "args_etf_sha256": sha256_hex_bytes(bytes.fromhex(case["args_etf_hex"])),
        "target": target_fit,
        "control": control_fit,
        "body_instructions_per_call": body,
        "outcome_etf_sha256": next(iter(outcomes["target"])),
        "raw_runs": raw_runs,
    }


def build_evidence(
    census: dict[str, Any],
    sidecar: dict[str, Any],
    measured_cases: list[dict[str, Any]],
    *,
    verified_executable_sha256: str,
    host_provenance: dict[str, Any],
    base_iterations: int,
    rounds: int,
    noise_threshold: float,
) -> dict[str, Any]:
    cases = validate_census_and_sidecar(census, sidecar)
    if len(cases) != len(measured_cases):
        raise CalibrationError("measurement result count does not match the checked sidecar")
    by_id = {case["id"]: case for case in cases}
    measured_by_id = {case["id"]: case for case in measured_cases}
    if set(by_id) != set(measured_by_id):
        raise CalibrationError("measurement result ids do not match the checked sidecar")
    for case_id, case in by_id.items():
        result = measured_by_id[case_id]
        if result.get("work_units") != case["work_units"]:
            raise CalibrationError(f"measurement result {case_id!r} changed work_units")
        expected_args = sha256_hex_bytes(bytes.fromhex(case["args_etf_hex"]))
        if result.get("args_etf_sha256") != expected_args:
            raise CalibrationError(f"measurement result {case_id!r} changed arguments")

    groups: dict[tuple[str, str, str, str], list[dict[str, Any]]] = defaultdict(list)
    for case_id, case in by_id.items():
        axis = case["axis"]
        groups[(case["identity"], case["fingerprint_sha256"], axis["name"], axis["unit"])].append(
            measured_by_id[case_id]
        )

    entries = []
    for (identity, fingerprint, axis_name, axis_unit), values in sorted(groups.items()):
        source = by_id[values[0]["id"]]
        policy_disposition = source["entry"]["disposition"]
        classification = classify_work(
            [(value["work_units"], value["body_instructions_per_call"]) for value in values]
        )
        entries.append(
            {
                "identity": identity,
                "fingerprint_sha256": fingerprint,
                "policy_disposition": policy_disposition,
                "observation_disposition": OBSERVATION_DISPOSITION,
                "execution_contract": EXECUTION_CONTRACT,
                "axis": {"name": axis_name, "unit": axis_unit},
                "cases": sorted(values, key=lambda value: (value["work_units"], value["id"])),
                **classification,
                "recommended_descriptor_cost": None,
                "recommendation_status": "no-policy-recommendation",
            }
        )

    executable = census.get("executable") or {}
    if verified_executable_sha256 != executable.get("sha256"):
        raise CalibrationError("verified executable fingerprint does not match the census")
    packet = {
        "schema_version": SCHEMA_VERSION,
        "evidence_basis": EVIDENCE_BASIS,
        "census": {
            "schema_version": census["schema_version"],
            "semantic_hash_basis": census["semantic_hash_basis"],
            "semantic_inventory_sha256": census["semantic_inventory_sha256"],
        },
        "subject": {
            "executable_sha256": executable.get("sha256"),
            "executable_size_bytes": executable.get("size_bytes"),
            "verified_before_measurement": True,
            "verified_after_measurement": True,
            "census_build": census_build_provenance(census),
        },
        "host": host_provenance,
        "method": {
            "counter_role": "DREAM advisory work evidence; not BEAM reductions",
            "primary_event": "instructions:u",
            "diagnostic_events": ["cycles:u", "task-clock:u"],
            "control": "equal-arity raw-Term no-op",
            "warmup_iterations": 64,
            "base_iterations": base_iterations,
            "iteration_multipliers": [1, 2, 4],
            "rounds": rounds,
            "interleaved": True,
            "minimum_running_percent": MIN_RUNNING_PERCENT,
            "instruction_noise_threshold": noise_threshold,
            "flat_relative_range": FLAT_RELATIVE_RANGE,
            "growing_min_r_squared": GROWING_MIN_R_SQUARED,
        },
        "sidecar_sha256": sha256_json(sidecar),
        "entries": entries,
    }
    packet["evidence_sha256"] = sha256_json(packet)
    return packet


def collect(
    executable: Path,
    sidecar: dict[str, Any],
    *,
    perf: str,
    base_iterations: int,
    rounds: int,
    noise_threshold: float,
) -> dict[str, Any]:
    if base_iterations <= 0:
        raise CalibrationError("base iterations must be greater than zero")
    if rounds < 3:
        raise CalibrationError("at least three interleaved rounds are required")
    completed = subprocess.run(
        [str(executable), "inspect", "native-costs", "--json"],
        capture_output=True,
        text=True,
        check=False,
    )
    if completed.returncode != 0:
        raise CalibrationError(f"cannot read assembled native-cost census: {completed.stderr.strip()}")
    try:
        census = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        raise CalibrationError("assembled native-cost census is not JSON") from error
    cases = validate_census_and_sidecar(census, sidecar)
    verified_executable_sha256 = verify_executable(executable, census, "before measurement")
    host_provenance = collect_host_provenance(perf)
    iteration_counts = [base_iterations, base_iterations * 2, base_iterations * 4]
    measured = [
        measure_case(
            perf,
            executable,
            census,
            case,
            iteration_counts,
            rounds,
            noise_threshold,
        )
        for case in cases
    ]
    verify_executable(executable, census, "after measurement")
    return build_evidence(
        census,
        sidecar,
        measured,
        verified_executable_sha256=verified_executable_sha256,
        host_provenance=host_provenance,
        base_iterations=base_iterations,
        rounds=rounds,
        noise_threshold=noise_threshold,
    )


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", required=True, type=Path)
    parser.add_argument("--sidecar", required=True, type=Path)
    parser.add_argument("--perf", default="perf")
    parser.add_argument("--base-iterations", type=int, default=1000)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--noise-threshold", type=float, default=0.02)
    return parser.parse_args()


def main() -> int:
    args = _parse_args()
    try:
        sidecar = json.loads(args.sidecar.read_text(encoding="utf-8"))
        packet = collect(
            args.executable,
            sidecar,
            perf=args.perf,
            base_iterations=args.base_iterations,
            rounds=args.rounds,
            noise_threshold=args.noise_threshold,
        )
        print(canonical_json(packet))
        return 0
    except (OSError, json.JSONDecodeError, CalibrationError) as error:
        print(f"{Path(__file__).name}: {error}", file=__import__("sys").stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
