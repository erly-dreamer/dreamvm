#!/usr/bin/env python3
"""Deterministic parsing and report assembly for the cold-start rig."""

from __future__ import annotations

import argparse
import json
import math
import re
from pathlib import Path
from typing import Any, Iterable


SCHEMA_VERSION = 1
PROVENANCE_PREFIX = "DREAM_COLD_START_PROVENANCE "
ANSI_ESCAPE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))")
NUMBER = r"(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?"
UNIT = r"(?:ns|us|µs|μs|ms|s)"
TIME_ESTIMATE = re.compile(
    rf"time:\s*\[\s*{NUMBER}\s+{UNIT}\s+({NUMBER})\s+({UNIT})\s+"
    rf"{NUMBER}\s+{UNIT}\s*\]"
)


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


def add_wall_rows(report: dict[str, Any], rows: dict[str, float]) -> dict[str, Any]:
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
    decoded["wall_rows_ms"] = dict(rows)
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
            print(encode_report(add_wall_rows(report, rows)))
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
