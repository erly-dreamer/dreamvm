#!/usr/bin/env python3
"""Deterministic parsing and report assembly for the cold-start rig."""

from __future__ import annotations

import argparse
from collections import defaultdict
import hashlib
import json
import math
import re
import statistics
import time
from pathlib import Path
from typing import Any, Callable, Iterable, TextIO


SCHEMA_VERSION = 4
PROVENANCE_PREFIX = "DREAM_COLD_START_PROVENANCE "
IMAGE_DISABLED_SUFFIX = "_image_disabled"
ANSI_ESCAPE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))")
NUMBER = r"(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
UNIT = r"(?:ns|us|µs|μs|ms|s)"
TIME_ESTIMATE = re.compile(
    rf"time:\s*\[\s*({NUMBER})\s+({UNIT})\s+({NUMBER})\s+({UNIT})\s+"
    rf"({NUMBER})\s+({UNIT})\s*\]"
)
MIN_RUNNING_PERCENT = 99.0


class ReportError(ValueError):
    """The benchmark output or assembled report is incomplete or ambiguous."""


def serve_monotonic_clock(
    requests: Iterable[str],
    output: TextIO,
    clock: Callable[[], int] = time.monotonic_ns,
) -> None:
    """Write one monotonic nanosecond timestamp for every input line.

    The shell rig keeps this helper alive across all primary wall samples. That
    avoids both wall-clock adjustments and per-sample Python interpreter
    startup in the measured interval.
    """

    for _ in requests:
        print(clock(), file=output, flush=True)


def _clean_lines(text: str) -> list[str]:
    text = ANSI_ESCAPE.sub("", text).replace("\r", "\n")
    return [line.strip() for line in text.splitlines()]


def _milliseconds(value: str, unit: str) -> float:
    number = float(value)
    if unit == "ns":
        return number / 1_000_000.0
    if unit in {"us", "µs", "μs"}:
        return number / 1_000.0
    if unit == "ms":
        return number
    if unit == "s":
        return number * 1_000.0
    raise ReportError(f"unsupported Criterion time unit {unit!r}")


def parse_criterion_estimates(
    texts: Iterable[str], rows: Iterable[str]
) -> dict[str, dict[str, float]]:
    """Return Criterion lower, point, and upper estimates in milliseconds."""

    expected = tuple(rows)
    if not expected or len(set(expected)) != len(expected):
        raise ReportError("expected Criterion row names must be unique and non-empty")

    found: dict[str, list[dict[str, float]]] = {row: [] for row in expected}
    for text in texts:
        lines = _clean_lines(text)
        for position, line in enumerate(lines):
            if line not in found:
                continue
            row = line
            for following in lines[position + 1 :]:
                if following in found:
                    raise ReportError(f"Criterion row {row!r} has no time estimate")
                if "time:" not in following:
                    continue
                match = TIME_ESTIMATE.search(following)
                if match is None:
                    raise ReportError(f"Criterion row {row!r} has a malformed time estimate")
                estimate = {
                    "lower": _milliseconds(match.group(1), match.group(2)),
                    "point": _milliseconds(match.group(3), match.group(4)),
                    "upper": _milliseconds(match.group(5), match.group(6)),
                }
                if not (
                    estimate["lower"] <= estimate["point"] <= estimate["upper"]
                ):
                    raise ReportError(
                        f"Criterion row {row!r} has an unordered confidence interval"
                    )
                found[row].append(estimate)
                break
            else:
                raise ReportError(f"Criterion row {row!r} has no time estimate")

    missing = [row for row, values in found.items() if not values]
    duplicates = [row for row, values in found.items() if len(values) > 1]
    if missing:
        raise ReportError(f"missing Criterion rows: {', '.join(missing)}")
    if duplicates:
        raise ReportError(f"duplicate Criterion rows: {', '.join(duplicates)}")
    return {row: values[0] for row, values in found.items()}


def parse_criterion_rows(texts: Iterable[str], rows: Iterable[str]) -> dict[str, float]:
    """Return Criterion point estimates normalized to milliseconds."""

    return {
        row: estimate["point"]
        for row, estimate in parse_criterion_estimates(texts, rows).items()
    }


def parse_benchmark_provenance(texts: Iterable[str]) -> dict[str, Any]:
    """Parse the single structured provenance record emitted by the bench."""

    records: list[dict[str, Any]] = []
    for text in texts:
        for line in _clean_lines(text):
            if not line.startswith(PROVENANCE_PREFIX):
                continue
            payload = line.removeprefix(PROVENANCE_PREFIX)
            try:
                record = json.loads(payload)
            except json.JSONDecodeError as error:
                raise ReportError(f"malformed benchmark provenance: {error}") from error
            if not isinstance(record, dict):
                raise ReportError("benchmark provenance must be a JSON object")
            records.append(record)
    if len(records) != 1:
        raise ReportError(
            f"expected exactly one benchmark provenance record, found {len(records)}"
        )
    record = records[0]
    if record.get("zip_policy") not in {"deflated", "boot-beams-stored"}:
        raise ReportError("benchmark provenance has an unknown or missing zip_policy")
    if record.get("archive_source") not in {"packed-root", "configured-prepacked"}:
        raise ReportError("benchmark provenance has an unknown or missing archive_source")
    if record.get("production_boot_image_attached") is not False:
        raise ReportError("benchmark provenance must identify the detached production image")
    if (
        record.get("enabled_row_activation")
        != "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE"
    ):
        raise ReportError("benchmark provenance has an unknown enabled-row activation")
    image = record.get("boot_image")
    if not isinstance(image, dict):
        raise ReportError("benchmark provenance is missing boot_image")
    digest = image.get("sha256")
    if not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None:
        raise ReportError("benchmark provenance boot_image.sha256 must be lowercase SHA-256")
    for field in ("bytes", "modules"):
        value = image.get(field)
        if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
            raise ReportError(
                f"benchmark provenance boot_image.{field} must be a positive integer"
            )
    for method in ("stored", "deflated"):
        stats = record.get(method)
        if not isinstance(stats, dict):
            raise ReportError(f"benchmark provenance is missing {method} ZIP statistics")
        for field in ("entries", "compressed_bytes", "uncompressed_bytes"):
            value = stats.get(field)
            if isinstance(value, bool) or not isinstance(value, int) or value < 0:
                raise ReportError(
                    f"benchmark provenance {method}.{field} must be a non-negative integer"
                )
    return record


def build_report(
    texts: Iterable[str], rows: Iterable[str], subject: dict[str, Any]
) -> dict[str, Any]:
    """Assemble the stable report schema from benchmark output and subject data."""

    outputs = tuple(texts)
    if not isinstance(subject, dict):
        raise ReportError("subject provenance must be a JSON object")
    archive = parse_benchmark_provenance(outputs)
    selector = subject.get("otp_zip_policy")
    if selector not in {"deflated", "boot-beams-stored"}:
        raise ReportError("subject provenance has an unknown or missing otp_zip_policy")
    if archive["zip_policy"] != selector:
        raise ReportError(
            "subject otp_zip_policy does not match the measured embedded archive"
        )
    if subject.get("production_boot_image_attached") is not False:
        raise ReportError("subject provenance must identify the detached production image")
    if (
        subject.get("enabled_row_activation")
        != "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1"
    ):
        raise ReportError("subject provenance has an unknown enabled-row activation")
    estimates = parse_criterion_estimates(outputs, rows)
    return {
        "schema_version": SCHEMA_VERSION,
        "rows_ms": {row: estimate["point"] for row, estimate in estimates.items()},
        "criterion_estimates_ms": estimates,
        "provenance": {
            "subject": subject,
            "embedded_archive": archive,
        },
    }


def encode_report(report: dict[str, Any]) -> str:
    """Encode a report canonically for artifacts and round-trip tests."""

    return json.dumps(report, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _validated_number(value: Any, field: str) -> float:
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or value < 0
    ):
        raise ReportError(f"{field} must be a finite non-negative number")
    return float(value)


def _validate_criterion_payload(report: dict[str, Any]) -> None:
    rows = report.get("rows_ms")
    estimates = report.get("criterion_estimates_ms")
    if not isinstance(rows, dict):
        raise ReportError("cold-start report is missing rows_ms")
    if not isinstance(estimates, dict):
        raise ReportError("cold-start report is missing criterion_estimates_ms")
    if not rows or set(rows) != set(estimates):
        raise ReportError("Criterion point and interval row names must match")
    for row, estimate in estimates.items():
        if not isinstance(row, str) or not row:
            raise ReportError("Criterion row names must be non-empty strings")
        if not isinstance(estimate, dict) or set(estimate) != {
            "lower",
            "point",
            "upper",
        }:
            raise ReportError(f"Criterion row {row!r} has an invalid interval shape")
        lower = _validated_number(estimate["lower"], f"Criterion {row!r} lower")
        point = _validated_number(estimate["point"], f"Criterion {row!r} point")
        upper = _validated_number(estimate["upper"], f"Criterion {row!r} upper")
        if not lower <= point <= upper:
            raise ReportError(f"Criterion row {row!r} has an unordered interval")
        if _validated_number(rows[row], f"Criterion {row!r} rows_ms") != point:
            raise ReportError(f"Criterion row {row!r} point does not match rows_ms")


def _validate_wall_payload(report: dict[str, Any]) -> None:
    fields = ("wall_rows_ms", "wall_evidence", "wall_observations", "wall_schedule")
    present = [field in report for field in fields]
    if not any(present):
        return
    if not all(present):
        raise ReportError("cold-start report has an incomplete wall evidence payload")
    subject = report["provenance"].get("subject")
    repetitions = subject.get("wall_repetitions") if isinstance(subject, dict) else None
    if (
        isinstance(repetitions, bool)
        or not isinstance(repetitions, int)
        or repetitions <= 0
    ):
        raise ReportError("subject wall_repetitions must be a positive integer")

    observations = report["wall_observations"]
    if not isinstance(observations, list) or not observations:
        raise ReportError("wall_observations must be a non-empty list")
    samples: dict[str, list[float]] = defaultdict(list)
    row_repetitions: dict[str, list[int]] = defaultdict(list)
    checked_order: list[tuple[str, int]] = []
    for expected_sequence, observation in enumerate(observations, 1):
        if not isinstance(observation, dict) or set(observation) != {
            "sequence",
            "row",
            "repetition",
            "milliseconds",
        }:
            raise ReportError("wall observations have an invalid shape")
        sequence = observation["sequence"]
        if (
            isinstance(sequence, bool)
            or not isinstance(sequence, int)
            or sequence != expected_sequence
        ):
            raise ReportError("wall observation sequence must be contiguous from 1")
        row = observation["row"]
        repetition = observation["repetition"]
        if not isinstance(row, str) or not row:
            raise ReportError("wall observation row must be non-empty")
        if (
            isinstance(repetition, bool)
            or not isinstance(repetition, int)
            or repetition < 1
            or repetition > repetitions
        ):
            raise ReportError("wall observation repetition is out of range")
        samples[row].append(
            _validated_number(
                observation["milliseconds"],
                f"wall observation {expected_sequence}",
            )
        )
        row_repetitions[row].append(repetition)
        checked_order.append((row, repetition))
    invalid_counts = [
        row
        for row, values in row_repetitions.items()
        if sorted(values) != list(range(1, repetitions + 1))
    ]
    if invalid_counts:
        raise ReportError(
            "wall rows do not match subject wall_repetitions: "
            + ", ".join(sorted(invalid_counts))
        )

    evidence = report["wall_evidence"]
    medians = report["wall_rows_ms"]
    if (
        not isinstance(evidence, dict)
        or not isinstance(medians, dict)
        or set(evidence) != set(samples)
        or set(medians) != set(samples)
    ):
        raise ReportError("wall evidence row names must match observations")
    for row, values in samples.items():
        summary = evidence[row]
        if not isinstance(summary, dict) or set(summary) != {
            "samples_ms",
            "median_ms",
            "median_absolute_deviation_ms",
            "minimum_ms",
            "maximum_ms",
        }:
            raise ReportError(f"wall row {row!r} has an invalid summary shape")
        summary_samples = summary["samples_ms"]
        if not isinstance(summary_samples, list) or [
            _validated_number(value, f"wall row {row!r} sample")
            for value in summary_samples
        ] != values:
            raise ReportError(f"wall row {row!r} samples do not match observations")
        middle = statistics.median(values)
        expected_summary = {
            "median_ms": middle,
            "median_absolute_deviation_ms": statistics.median(
                abs(value - middle) for value in values
            ),
            "minimum_ms": min(values),
            "maximum_ms": max(values),
        }
        for field, expected in expected_summary.items():
            actual = _validated_number(summary[field], f"wall row {row!r} {field}")
            if not math.isclose(actual, expected, rel_tol=0.0, abs_tol=1e-12):
                raise ReportError(f"wall row {row!r} has an inconsistent {field}")
        if not math.isclose(
            _validated_number(medians[row], f"wall row {row!r} median"),
            middle,
            rel_tol=0.0,
            abs_tol=1e-12,
        ):
            raise ReportError(f"wall row {row!r} median does not match wall_rows_ms")

    schedule = report["wall_schedule"]
    if not isinstance(schedule, dict) or set(schedule) != {
        "paired_order",
        "required_pairs",
    }:
        raise ReportError("wall_schedule has an invalid shape")
    if schedule["paired_order"] != "AB/BA alternating per repetition, enabled first":
        raise ReportError("wall_schedule has an unknown paired order")
    if subject.get("wall_pair_schedule") != schedule["paired_order"]:
        raise ReportError("wall schedule does not match subject provenance")
    pairs = schedule["required_pairs"]
    if (
        not isinstance(pairs, list)
        or any(not isinstance(base, str) or not base for base in pairs)
        or len(set(pairs)) != len(pairs)
    ):
        raise ReportError("wall_schedule required_pairs must be unique names")
    for base in pairs:
        disabled = f"{base}{IMAGE_DISABLED_SUFFIX}"
        if base not in samples or disabled not in samples:
            raise ReportError(f"wall schedule is missing pair {base!r}")
        actual = [
            observation
            for observation in checked_order
            if observation[0] in {base, disabled}
        ]
        expected: list[tuple[str, int]] = []
        for repetition in range(1, repetitions + 1):
            if repetition % 2 == 1:
                expected.extend(((base, repetition), (disabled, repetition)))
            else:
                expected.extend(((disabled, repetition), (base, repetition)))
        if actual != expected:
            raise ReportError(f"wall pair {base!r} does not follow AB/BA order")


def decode_report(payload: str) -> dict[str, Any]:
    """Decode and validate a canonical cold-start report."""

    try:
        report = json.loads(payload)
    except json.JSONDecodeError as error:
        raise ReportError(f"malformed cold-start report: {error}") from error
    if not isinstance(report, dict) or report.get("schema_version") != SCHEMA_VERSION:
        raise ReportError(f"cold-start report must use schema version {SCHEMA_VERSION}")
    provenance = report.get("provenance")
    if not isinstance(provenance, dict):
        raise ReportError("cold-start report is missing provenance")
    _validate_criterion_payload(report)
    _validate_wall_payload(report)
    return report


def parse_wall_observations_tsv(text: str) -> list[dict[str, Any]]:
    """Parse ordered wall observations with explicit repetitions."""

    observations: list[dict[str, Any]] = []
    for line_number, raw in enumerate(text.splitlines(), 1):
        if not raw.strip():
            continue
        fields = raw.split("\t")
        if len(fields) != 4 or not fields[1]:
            raise ReportError(
                "wall sample line "
                f"{line_number} must be SEQUENCE<TAB>NAME<TAB>REPETITION<TAB>MILLISECONDS"
            )
        try:
            sequence = int(fields[0])
            repetition = int(fields[2])
            value = float(fields[3])
        except ValueError as error:
            raise ReportError(
                f"wall sample line {line_number} has a non-numeric field"
            ) from error
        observations.append(
            {
                "sequence": sequence,
                "row": fields[1],
                "repetition": repetition,
                "milliseconds": value,
            }
        )
    if not observations:
        raise ReportError("wall sample file contains no observations")
    return observations


def add_wall_observations(
    report: dict[str, Any],
    observations: list[dict[str, Any]],
    required_pairs: Iterable[str] = (),
) -> dict[str, Any]:
    """Add ordered raw wall observations and robust summaries to a report."""

    decoded = decode_report(encode_report(report))
    repetitions = decoded["provenance"]["subject"].get("wall_repetitions")
    if (
        isinstance(repetitions, bool)
        or not isinstance(repetitions, int)
        or repetitions <= 0
    ):
        raise ReportError("subject wall_repetitions must be a positive integer")
    if not isinstance(observations, list) or not observations:
        raise ReportError("wall observations must be a non-empty list")
    samples: dict[str, list[float]] = defaultdict(list)
    repetitions_by_row: dict[str, list[int]] = defaultdict(list)
    checked_observations: list[dict[str, Any]] = []
    for expected_sequence, observation in enumerate(observations, 1):
        if not isinstance(observation, dict) or set(observation) != {
            "sequence",
            "row",
            "repetition",
            "milliseconds",
        }:
            raise ReportError("wall observations have an invalid shape")
        sequence = observation["sequence"]
        row = observation["row"]
        repetition = observation["repetition"]
        if (
            isinstance(sequence, bool)
            or not isinstance(sequence, int)
            or sequence != expected_sequence
        ):
            raise ReportError("wall observation sequence must be contiguous from 1")
        if not isinstance(row, str) or not row:
            raise ReportError("wall observation row must be non-empty")
        if (
            isinstance(repetition, bool)
            or not isinstance(repetition, int)
            or repetition < 1
            or repetition > repetitions
        ):
            raise ReportError("wall observation repetition is out of range")
        milliseconds = _non_negative_number(
            observation["milliseconds"], f"wall observation {sequence}"
        )
        checked = {
            "sequence": sequence,
            "row": row,
            "repetition": repetition,
            "milliseconds": milliseconds,
        }
        checked_observations.append(checked)
        samples[row].append(milliseconds)
        repetitions_by_row[row].append(repetition)
    invalid_populations = [
        row
        for row, values in repetitions_by_row.items()
        if sorted(values) != list(range(1, repetitions + 1))
    ]
    if invalid_populations:
        raise ReportError(
            "wall rows do not match subject wall_repetitions: "
            + ", ".join(sorted(invalid_populations))
        )
    pairs = tuple(required_pairs)
    if (
        any(not isinstance(base, str) or not base for base in pairs)
        or len(set(pairs)) != len(pairs)
    ):
        raise ReportError("required wall pairs must be unique and non-empty")
    evidence: dict[str, dict[str, Any]] = {}
    for name, values in samples.items():
        if not name or not isinstance(values, list) or not values:
            raise ReportError("wall samples must use non-empty names and populations")
        checked = [
            _non_negative_number(value, f"wall sample {name!r}") for value in values
        ]
        middle = statistics.median(checked)
        evidence[name] = {
            "samples_ms": checked,
            "median_ms": middle,
            "median_absolute_deviation_ms": statistics.median(
                abs(value - middle) for value in checked
            ),
            "minimum_ms": min(checked),
            "maximum_ms": max(checked),
        }
    missing_pairs = [
        base
        for base in pairs
        if base not in evidence or f"{base}{IMAGE_DISABLED_SUFFIX}" not in evidence
    ]
    if missing_pairs:
        raise ReportError(
            "wall samples are missing enabled/disabled pairs: "
            + ", ".join(missing_pairs)
        )
    for base in pairs:
        disabled = f"{base}{IMAGE_DISABLED_SUFFIX}"
        actual = [
            (observation["row"], observation["repetition"])
            for observation in checked_observations
            if observation["row"] in {base, disabled}
        ]
        expected: list[tuple[str, int]] = []
        for repetition in range(1, repetitions + 1):
            if repetition % 2 == 1:
                expected.extend(((base, repetition), (disabled, repetition)))
            else:
                expected.extend(((disabled, repetition), (base, repetition)))
        if actual != expected:
            raise ReportError(f"wall pair {base!r} does not follow AB/BA order")
    decoded["wall_rows_ms"] = {
        name: summary["median_ms"] for name, summary in evidence.items()
    }
    decoded["wall_evidence"] = evidence
    decoded["wall_observations"] = checked_observations
    decoded["wall_schedule"] = {
        "paired_order": "AB/BA alternating per repetition, enabled first",
        "required_pairs": list(pairs),
    }
    decode_report(encode_report(decoded))
    return decoded


def _non_negative_number(value: Any, field: str) -> float:
    if isinstance(value, bool):
        raise ReportError(f"{field} must be a non-negative number")
    try:
        number = float(value)
    except (TypeError, ValueError) as error:
        raise ReportError(f"{field} must be a non-negative number") from error
    if not math.isfinite(number) or number < 0:
        raise ReportError(f"{field} must be a non-negative number")
    return number


def _non_negative_integer(value: Any, field: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ReportError(f"{field} must be a non-negative integer")
    return value


def _population_sha256(values: Iterable[Any]) -> str:
    canonical = json.dumps(
        sorted(values), ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def parse_boot_diagnostics(text: str) -> dict[str, Any]:
    """Aggregate one JSON tracing transcript from a complete successful boot."""

    admissions = {"accepted": 0, "raw_fallback": 0, "not_considered": 0}
    fallback_reasons: dict[str, int] = defaultdict(int)
    timings = {
        "resolve": 0.0,
        "archive_read": 0.0,
        "parse": 0.0,
        "lower": 0.0,
        "prepare": 0.0,
        "publish": 0.0,
    }
    prepared_modules: list[str] = []
    resolved_modules: list[str] = []
    embedded_resolved_modules: list[str] = []
    resolved_records: list[tuple[str, str, int]] = []
    raw_modules: list[str] = []
    archive_modules: list[str] = []
    archive_records: list[tuple[str, str, int, int]] = []
    published_modules: list[str] = []
    resolved_sources: dict[str, int] = defaultdict(int)
    compression_counts: dict[str, int] = defaultdict(int)
    resolved_bytes = 0
    archive_compressed_bytes = 0
    archive_uncompressed_bytes = 0

    for line_number, line in enumerate(text.splitlines(), 1):
        try:
            event = json.loads(line)
        except json.JSONDecodeError as error:
            if "dreamvm_code_server" in line:
                raise ReportError(
                    f"malformed relevant diagnostic JSON on line {line_number}: {error}"
                ) from error
            continue
        if not isinstance(event, dict):
            continue
        target = event.get("target")
        fields = event.get("fields")
        if not isinstance(fields, dict):
            continue
        message = fields.get("message")
        if target == "dreamvm_code_server::load" and message == "module resolved":
            module = fields.get("module")
            source = fields.get("source")
            if not isinstance(module, str) or not module:
                raise ReportError(f"diagnostic line {line_number} has no resolved module")
            if source not in {
                "embedded_archive",
                "filesystem",
                "ez_archive",
                "primary_archive",
            }:
                raise ReportError(
                    f"diagnostic line {line_number} has unknown source {source!r}"
                )
            resolved_modules.append(module)
            resolved_sources[source] += 1
            if source == "embedded_archive":
                embedded_resolved_modules.append(module)
            module_bytes = _non_negative_integer(
                fields.get("bytes"), f"diagnostic line {line_number} resolved bytes"
            )
            resolved_bytes += module_bytes
            resolved_records.append((module, source, module_bytes))
            timings["resolve"] += _non_negative_number(
                fields.get("resolve_us"), f"diagnostic line {line_number} resolve_us"
            )
        elif target == "dreamvm_code_server::load" and message == "embedded module read":
            module = fields.get("module")
            compression = fields.get("compression")
            if not isinstance(module, str) or not module:
                raise ReportError(f"diagnostic line {line_number} has no archive module")
            if compression not in {"stored", "deflated", "other"}:
                raise ReportError(
                    f"diagnostic line {line_number} has unknown compression {compression!r}"
                )
            archive_modules.append(module)
            compression_counts[compression] += 1
            compressed_bytes = _non_negative_integer(
                fields.get("compressed_bytes"),
                f"diagnostic line {line_number} compressed_bytes",
            )
            uncompressed_bytes = _non_negative_integer(
                fields.get("uncompressed_bytes"),
                f"diagnostic line {line_number} uncompressed_bytes",
            )
            archive_compressed_bytes += compressed_bytes
            archive_uncompressed_bytes += uncompressed_bytes
            archive_records.append(
                (module, compression, compressed_bytes, uncompressed_bytes)
            )
            timings["archive_read"] += _non_negative_number(
                fields.get("entry_read_us"),
                f"diagnostic line {line_number} entry_read_us",
            )
        elif target == "dreamvm_code_server::load" and message == "module prepared":
            module = fields.get("module")
            admission = fields.get("admission")
            if not isinstance(module, str) or not module:
                raise ReportError(f"diagnostic line {line_number} has no prepared module")
            if admission not in admissions:
                raise ReportError(
                    f"diagnostic line {line_number} has unknown admission {admission!r}"
                )
            prepared_modules.append(module)
            admissions[admission] += 1
            timings["prepare"] += _non_negative_number(
                fields.get("prepare_us"), f"diagnostic line {line_number} prepare_us"
            )
        elif target == "dreamvm_code_server::load" and message == "load":
            module = fields.get("module")
            if not isinstance(module, str) or not module:
                raise ReportError(f"diagnostic line {line_number} has no raw module")
            raw_modules.append(module)
            timings["parse"] += _non_negative_number(
                fields.get("parse_us"), f"diagnostic line {line_number} parse_us"
            )
            timings["lower"] += _non_negative_number(
                fields.get("lower_us"), f"diagnostic line {line_number} lower_us"
            )
        elif (
            target == "dreamvm_code_server::load"
            and message == "module generation published"
        ):
            module = fields.get("module")
            outcome = fields.get("outcome")
            if not isinstance(module, str) or not module:
                raise ReportError(f"diagnostic line {line_number} has no published module")
            if outcome not in {"loaded", "upgraded"}:
                raise ReportError(
                    f"diagnostic line {line_number} has unknown publication {outcome!r}"
                )
            published_modules.append(module)
            timings["publish"] += _non_negative_number(
                fields.get("publish_us"), f"diagnostic line {line_number} publish_us"
            )
        elif (
            target == "dreamvm_code_server::boot_image"
            and message == "boot-image admission fell back to selected raw BEAM"
        ):
            reason = fields.get("reason")
            if not isinstance(reason, str) or not reason:
                raise ReportError(f"diagnostic line {line_number} has no fallback reason")
            fallback_reasons[reason] += 1

    if not prepared_modules:
        raise ReportError("diagnostic transcript has no prepared modules")
    if not resolved_modules:
        raise ReportError("diagnostic transcript has no resolved modules")
    if not published_modules:
        raise ReportError("diagnostic transcript has no published generations")
    expected_raw = admissions["raw_fallback"] + admissions["not_considered"]
    if len(raw_modules) != expected_raw:
        raise ReportError(
            "diagnostic raw load count does not match raw_fallback + not_considered"
        )
    if sum(fallback_reasons.values()) != admissions["raw_fallback"]:
        raise ReportError("diagnostic fallback reasons do not match raw_fallback count")
    if sorted(archive_modules) != sorted(embedded_resolved_modules):
        raise ReportError(
            "diagnostic embedded archive reads do not match embedded resolutions by module"
        )
    return {
        "prepared_modules": len(prepared_modules),
        "unique_modules": len(set(prepared_modules)),
        "resolved_modules": len(resolved_modules),
        "unique_resolved_modules": len(set(resolved_modules)),
        "published_generations": len(published_modules),
        "unique_published_modules": len(set(published_modules)),
        "module_population_sha256": {
            "resolved": _population_sha256(resolved_modules),
            "prepared": _population_sha256(prepared_modules),
            "published": _population_sha256(published_modules),
        },
        "record_population_sha256": {
            "resolved": _population_sha256(resolved_records),
            "embedded_reads": _population_sha256(archive_records),
        },
        "resolved_sources": dict(sorted(resolved_sources.items())),
        "compression_counts": dict(sorted(compression_counts.items())),
        "bytes": {
            "resolved": resolved_bytes,
            "archive_compressed": archive_compressed_bytes,
            "archive_uncompressed": archive_uncompressed_bytes,
        },
        "admission_counts": admissions,
        "fallback_reasons": dict(sorted(fallback_reasons.items())),
        "timings_us": {name: round(value, 6) for name, value in timings.items()},
        # Kept only until paired validation below, then omitted from the report.
        "_module_populations": {
            "resolved": sorted(resolved_modules),
            "prepared": sorted(prepared_modules),
            "published": sorted(published_modules),
        },
        "_record_populations": {
            "resolved": sorted(resolved_records),
            "embedded_reads": sorted(archive_records),
        },
    }


def add_boot_diagnostics(
    report: dict[str, Any], enabled_text: str, disabled_text: str
) -> dict[str, Any]:
    """Add paired same-binary boot-image admission diagnostics."""

    decoded = decode_report(encode_report(report))
    enabled = parse_boot_diagnostics(enabled_text)
    disabled = parse_boot_diagnostics(disabled_text)
    if enabled["admission_counts"]["accepted"] <= 0:
        raise ReportError("enabled diagnostic transcript accepted no image modules")
    if disabled["admission_counts"]["accepted"] != 0:
        raise ReportError("disabled diagnostic transcript accepted image modules")
    if disabled["admission_counts"]["raw_fallback"] != 0:
        raise ReportError("disabled diagnostic transcript unexpectedly consulted an image")
    if (
        enabled["prepared_modules"] != disabled["prepared_modules"]
        or enabled["unique_modules"] != disabled["unique_modules"]
        or enabled["resolved_modules"] != disabled["resolved_modules"]
        or enabled["unique_resolved_modules"] != disabled["unique_resolved_modules"]
        or enabled["published_generations"] != disabled["published_generations"]
        or enabled["unique_published_modules"] != disabled["unique_published_modules"]
        or enabled["module_population_sha256"]
        != disabled["module_population_sha256"]
        or enabled["_module_populations"] != disabled["_module_populations"]
        or enabled["record_population_sha256"]
        != disabled["record_population_sha256"]
        or enabled["_record_populations"] != disabled["_record_populations"]
    ):
        raise ReportError(
            "enabled and disabled boots have different populations across resolution, "
            "archive-read, preparation, or publication"
        )
    enabled.pop("_module_populations")
    disabled.pop("_module_populations")
    enabled.pop("_record_populations")
    disabled.pop("_record_populations")
    decoded["boot_image_diagnostics"] = {
        "enabled": enabled,
        "disabled": disabled,
    }
    return decoded


def _logical_perf_event(raw: str) -> str | None:
    event = raw.strip().lower()
    if "task-clock" in event:
        return "task-clock"
    if "instructions" in event:
        return "instructions"
    if "cycles" in event and "ref-cycles" not in event:
        return "cycles"
    return None


def parse_perf_stat(text: str) -> dict[str, Any]:
    """Parse ``perf stat -x,`` output, summing numeric hybrid-PMU rows."""

    expected = ("instructions", "cycles", "task-clock")
    totals: dict[str, float] = defaultdict(float)
    rows: dict[str, int] = defaultdict(int)
    unavailable: dict[str, int] = defaultdict(int)
    repeat_observations: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for line in text.splitlines():
        fields = [field.strip() for field in line.strip().split(",")]
        if len(fields) < 5:
            continue
        event = _logical_perf_event(fields[2])
        if event is None:
            continue
        if any(
            "not counted" in field.lower() or "not supported" in field.lower()
            for field in fields
        ):
            unavailable[event] += 1
            continue
        value = _non_negative_number(fields[0].replace(" ", ""), f"perf {event}")
        repeat_noise = None
        if len(fields) >= 6 and fields[5].endswith("%"):
            percentage_text = fields[4].removesuffix("%").strip()
            repeat_noise = _non_negative_number(
                fields[5].removesuffix("%").strip(),
                f"perf {event} repeat relative standard deviation",
            )
        elif len(fields) >= 6 and fields[3].endswith("%"):
            # perf 7.1 places repeat variance before runtime/running instead.
            percentage_text = fields[5].removesuffix("%").strip()
            repeat_noise = _non_negative_number(
                fields[3].removesuffix("%").strip(),
                f"perf {event} repeat relative standard deviation",
            )
        else:
            percentage_text = fields[4].removesuffix("%").strip()
        percentage = _non_negative_number(
            percentage_text, f"perf {event} running percentage"
        )
        if percentage > 100:
            raise ReportError(f"perf {event} running percentage exceeds 100")
        if percentage < MIN_RUNNING_PERCENT:
            raise ReportError(
                f"perf multiplexed {event}: running percentage {percentage:.2f}%"
            )
        totals[event] += value
        rows[event] += 1
        if repeat_noise is not None:
            repeat_observations[event].append(
                {
                    "event": fields[2],
                    "relative_standard_deviation_percent": repeat_noise,
                    "running_percent": percentage,
                }
            )
    not_counted = [
        event for event in expected if rows[event] == 0 and unavailable[event]
    ]
    if not_counted:
        raise ReportError(f"perf did not count events: {', '.join(not_counted)}")
    missing = [event for event in expected if rows[event] == 0]
    if missing:
        raise ReportError(f"perf output is missing events: {', '.join(missing)}")
    if any(totals[event] <= 0 for event in expected):
        raise ReportError("perf counters must all be positive")
    result: dict[str, Any] = {event: totals[event] for event in expected}
    if repeat_observations:
        result["repeat_observations"] = {
            event: repeat_observations[event]
            for event in expected
            if repeat_observations[event]
        }
    return result


def parse_resource_summary(payload: str) -> dict[str, Any]:
    """Validate the exact-child resource summary emitted by the shell rig."""

    try:
        summary = json.loads(payload)
    except json.JSONDecodeError as error:
        raise ReportError(f"malformed resource summary: {error}") from error
    if not isinstance(summary, dict):
        raise ReportError("resource summary must be a JSON object")
    repetitions = summary.get("repetitions")
    if isinstance(repetitions, bool) or not isinstance(repetitions, int) or repetitions <= 0:
        raise ReportError("resource summary repetitions must be a positive integer")
    result: dict[str, Any] = {"repetitions": repetitions}
    for field in (
        "wall_ms_median",
        "minor_faults_median",
        "major_faults_median",
        "max_rss_kb",
    ):
        result[field] = _non_negative_number(summary.get(field), f"resource {field}")
    return result


def add_full_evidence(
    report: dict[str, Any],
    enabled_perf: str,
    disabled_perf: str,
    enabled_resources: str,
    disabled_resources: str,
) -> dict[str, Any]:
    """Add optional counter and exact-child resource observations."""

    decoded = decode_report(encode_report(report))
    decoded["full_evidence"] = {
        "enabled": {
            "perf": parse_perf_stat(enabled_perf),
            "resources": parse_resource_summary(enabled_resources),
        },
        "disabled": {
            "perf": parse_perf_stat(disabled_perf),
            "resources": parse_resource_summary(disabled_resources),
        },
    }
    return decoded


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="command", required=True)

    build = subcommands.add_parser("build", help="parse outputs and emit one JSON report")
    build.add_argument("--bench-output", action="append", required=True, type=Path)
    build.add_argument("--row", action="append", required=True)
    build.add_argument("--subject-json", required=True)

    value = subcommands.add_parser("value", help="print one row from a JSON report")
    value.add_argument("--report", required=True, type=Path)
    value.add_argument("--row", required=True)
    value.add_argument("--precision", type=int, default=3)

    wall = subcommands.add_parser("add-wall", help="add named wall-clock rows")
    wall.add_argument("--report", required=True, type=Path)
    wall.add_argument(
        "--samples-file",
        required=True,
        type=Path,
        help="read ordered sequence/name/repetition/milliseconds TSV observations",
    )
    wall.add_argument(
        "--require-pair",
        action="append",
        default=[],
        metavar="BASE",
        help="require BASE and BASE_image_disabled rows",
    )

    diagnostics = subcommands.add_parser(
        "add-diagnostics", help="add paired boot-image trace summaries"
    )
    diagnostics.add_argument("--report", required=True, type=Path)
    diagnostics.add_argument("--enabled-log", required=True, type=Path)
    diagnostics.add_argument("--disabled-log", required=True, type=Path)

    evidence = subcommands.add_parser(
        "add-full-evidence", help="add paired perf and resource observations"
    )
    evidence.add_argument("--report", required=True, type=Path)
    evidence.add_argument("--enabled-perf", required=True, type=Path)
    evidence.add_argument("--disabled-perf", required=True, type=Path)
    evidence.add_argument("--enabled-resources", required=True, type=Path)
    evidence.add_argument("--disabled-resources", required=True, type=Path)

    subcommands.add_parser(
        "monotonic-clock",
        help="serve one monotonic nanosecond timestamp per standard-input line",
    )

    return parser.parse_args()


def main() -> int:
    args = _parse_args()
    try:
        if args.command == "monotonic-clock":
            sys = __import__("sys")
            serve_monotonic_clock(sys.stdin, sys.stdout)
            return 0

        if args.command == "build":
            texts = [path.read_text(encoding="utf-8", errors="replace") for path in args.bench_output]
            subject = json.loads(args.subject_json)
            print(encode_report(build_report(texts, args.row, subject)))
            return 0

        report = decode_report(args.report.read_text(encoding="utf-8"))
        if args.command == "add-wall":
            observations = parse_wall_observations_tsv(
                args.samples_file.read_text(encoding="utf-8")
            )
            print(
                encode_report(
                    add_wall_observations(report, observations, args.require_pair)
                )
            )
            return 0

        if args.command == "add-diagnostics":
            print(
                encode_report(
                    add_boot_diagnostics(
                        report,
                        args.enabled_log.read_text(encoding="utf-8", errors="replace"),
                        args.disabled_log.read_text(encoding="utf-8", errors="replace"),
                    )
                )
            )
            return 0
        if args.command == "add-full-evidence":
            print(
                encode_report(
                    add_full_evidence(
                        report,
                        args.enabled_perf.read_text(encoding="utf-8", errors="replace"),
                        args.disabled_perf.read_text(encoding="utf-8", errors="replace"),
                        args.enabled_resources.read_text(encoding="utf-8"),
                        args.disabled_resources.read_text(encoding="utf-8"),
                    )
                )
            )
            return 0

        try:
            raw_value = report["rows_ms"].get(args.row)
            if raw_value is None:
                raw_value = report.get("wall_rows_ms", {})[args.row]
            value = float(raw_value)
        except (KeyError, TypeError, ValueError) as error:
            raise ReportError(f"report has no numeric row {args.row!r}") from error
        print(f"{value:.{args.precision}f}")
        return 0
    except (OSError, json.JSONDecodeError, ReportError) as error:
        parser_name = Path(__file__).name
        print(f"{parser_name}: {error}", file=__import__("sys").stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
