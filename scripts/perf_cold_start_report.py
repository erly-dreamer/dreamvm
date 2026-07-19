#!/usr/bin/env python3
"""Deterministic parsing and report assembly for the cold-start rig."""

from __future__ import annotations

import argparse
from collections import defaultdict
import hashlib
import json
import math
import re
from pathlib import Path
from typing import Any, Iterable


SCHEMA_VERSION = 3
PROVENANCE_PREFIX = "DREAM_COLD_START_PROVENANCE "
IMAGE_DISABLED_SUFFIX = "_image_disabled"
ANSI_ESCAPE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))")
NUMBER = r"(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
UNIT = r"(?:ns|us|µs|μs|ms|s)"
TIME_ESTIMATE = re.compile(
    rf"time:\s*\[\s*{NUMBER}\s+{UNIT}\s+({NUMBER})\s+({UNIT})\s+"
    rf"{NUMBER}\s+{UNIT}\s*\]"
)
MIN_RUNNING_PERCENT = 99.0


class ReportError(ValueError):
    """The benchmark output or assembled report is incomplete or ambiguous."""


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


def parse_criterion_rows(texts: Iterable[str], rows: Iterable[str]) -> dict[str, float]:
    """Return exact Criterion row point estimates normalized to milliseconds."""

    expected = tuple(rows)
    if not expected or len(set(expected)) != len(expected):
        raise ReportError("expected Criterion row names must be unique and non-empty")

    found: dict[str, list[float]] = {row: [] for row in expected}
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
                found[row].append(_milliseconds(match.group(1), match.group(2)))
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
    return {
        "schema_version": SCHEMA_VERSION,
        "rows_ms": parse_criterion_rows(outputs, rows),
        "provenance": {
            "subject": subject,
            "embedded_archive": archive,
        },
    }


def encode_report(report: dict[str, Any]) -> str:
    """Encode a report canonically for artifacts and round-trip tests."""

    return json.dumps(report, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def decode_report(payload: str) -> dict[str, Any]:
    """Decode and minimally validate a previously assembled report."""

    try:
        report = json.loads(payload)
    except json.JSONDecodeError as error:
        raise ReportError(f"malformed cold-start report: {error}") from error
    if not isinstance(report, dict) or report.get("schema_version") != SCHEMA_VERSION:
        raise ReportError(f"cold-start report must use schema version {SCHEMA_VERSION}")
    if not isinstance(report.get("rows_ms"), dict):
        raise ReportError("cold-start report is missing rows_ms")
    provenance = report.get("provenance")
    if not isinstance(provenance, dict):
        raise ReportError("cold-start report is missing provenance")
    return report


def add_wall_rows(
    report: dict[str, Any],
    rows: dict[str, float],
    required_pairs: Iterable[str] = (),
) -> dict[str, Any]:
    """Return a report extended with explicitly named wall-clock rows."""

    decoded = decode_report(encode_report(report))
    if not rows or any(
        not name
        or isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or value < 0
        for name, value in rows.items()
    ):
        raise ReportError("wall-clock rows must be a non-empty numeric mapping")
    missing_pairs = [
        base
        for base in required_pairs
        if base not in rows or f"{base}{IMAGE_DISABLED_SUFFIX}" not in rows
    ]
    if missing_pairs:
        raise ReportError(
            "wall-clock rows are missing enabled/disabled pairs: "
            + ", ".join(missing_pairs)
        )
    decoded["wall_rows_ms"] = dict(rows)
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


def parse_perf_stat(text: str) -> dict[str, float]:
    """Parse ``perf stat -x,`` output, summing numeric hybrid-PMU rows."""

    expected = ("instructions", "cycles", "task-clock")
    totals: dict[str, float] = defaultdict(float)
    rows: dict[str, int] = defaultdict(int)
    unavailable: dict[str, int] = defaultdict(int)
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
        percentage_text = fields[4].removesuffix("%").strip()
        percentage = _non_negative_number(percentage_text, f"perf {event} running percentage")
        if percentage > 100:
            raise ReportError(f"perf {event} running percentage exceeds 100")
        if percentage < MIN_RUNNING_PERCENT:
            raise ReportError(
                f"perf multiplexed {event}: running percentage {percentage:.2f}%"
            )
        totals[event] += value
        rows[event] += 1
    not_counted = [event for event in expected if rows[event] == 0 and unavailable[event]]
    if not_counted:
        raise ReportError(f"perf did not count events: {', '.join(not_counted)}")
    missing = [event for event in expected if rows[event] == 0]
    if missing:
        raise ReportError(f"perf output is missing events: {', '.join(missing)}")
    if any(totals[event] <= 0 for event in expected):
        raise ReportError("perf counters must all be positive")
    return {event: totals[event] for event in expected}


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
    wall.add_argument("--row", action="append", required=True, metavar="NAME=MS")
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

    return parser.parse_args()


def main() -> int:
    args = _parse_args()
    try:
        if args.command == "build":
            texts = [path.read_text(encoding="utf-8", errors="replace") for path in args.bench_output]
            subject = json.loads(args.subject_json)
            print(encode_report(build_report(texts, args.row, subject)))
            return 0

        report = decode_report(args.report.read_text(encoding="utf-8"))
        if args.command == "add-wall":
            rows: dict[str, float] = {}
            for raw in args.row:
                name, separator, value = raw.partition("=")
                if not separator or name in rows:
                    raise ReportError(f"invalid or duplicate wall-clock row {raw!r}")
                try:
                    rows[name] = float(value)
                except ValueError as error:
                    raise ReportError(f"wall-clock row {raw!r} is not numeric") from error
            print(encode_report(add_wall_rows(report, rows, args.require_pair)))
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
            value = float(report["rows_ms"][args.row])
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
