#!/usr/bin/env python3
"""Offline unit tests for ``perf_cold_start_report.py``."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path


sys.path.insert(0, str(Path(__file__).resolve().parent))

from perf_cold_start_report import (  # noqa: E402
    ReportError,
    add_wall_rows,
    build_report,
    decode_report,
    encode_report,
    parse_criterion_rows,
)


ROWS = [
    "cold_start/scheduler_init",
    "cold_start/kernel_boot_to_ready",
    "cold_start_integrated/disk_otp_boot_to_ready",
    "cold_start_integrated/embedded_otp_bundle_construct",
    "cold_start_integrated/embedded_otp_boot_to_ready",
]


def row(name: str, low: str, middle: str, high: str, unit: str) -> str:
    return f"{name}\n  time:   [{low} {unit} {middle} {unit} {high} {unit}]\n"


def provenance(policy: str = "deflated") -> str:
    return (
        'DREAM_COLD_START_PROVENANCE {"kind":"embedded_otp",'
        '"archive_sha256":"abc","archive_bytes":42,"ebin_dirs":3,'
        f'"archive_source":"packed-root","zip_policy":"{policy}",'
        '"stored":{"entries":0,"compressed_bytes":0,"uncompressed_bytes":0},'
        '"deflated":{"entries":7,"compressed_bytes":31,'
        '"uncompressed_bytes":52}}\n'
    )


def subject(policy: str = "deflated") -> dict[str, str]:
    return {
        "git_revision": "deadbeef",
        "otp_root": "/opt/otp 29",
        "otp_zip_policy": policy,
    }


class CriterionParserTests(unittest.TestCase):
    def test_units_ansi_carriage_returns_and_substrings(self) -> None:
        output = "".join(
            [
                row(ROWS[0], "450", "500", "550", "ns"),
                "cold_start/not_kernel_boot_to_ready\n  time: [1 ms 2 ms 3 ms]\n",
                row(ROWS[1], "0.08", "0.09", "0.10", "s"),
                row(ROWS[2], "80", "90", "100", "ms"),
                "\x1b[32m" + row(ROWS[3], "950", "1000", "1050", "us") + "\x1b[0m",
                row(ROWS[4], "850", "900", "950", "µs").replace("\n", "\r"),
            ]
        )
        parsed = parse_criterion_rows([output], ROWS)
        self.assertEqual(parsed[ROWS[0]], 0.0005)
        self.assertEqual(parsed[ROWS[1]], 90.0)
        self.assertEqual(parsed[ROWS[2]], 90.0)
        self.assertEqual(parsed[ROWS[3]], 1.0)
        self.assertEqual(parsed[ROWS[4]], 0.9)

    def test_duplicate_row_is_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") * 2
        with self.assertRaisesRegex(ReportError, "duplicate Criterion rows"):
            parse_criterion_rows([output], [ROWS[0]])

    def test_missing_row_is_rejected(self) -> None:
        with self.assertRaisesRegex(ReportError, "missing Criterion rows"):
            parse_criterion_rows(["unrelated\n"], [ROWS[0]])

    def test_malformed_estimate_is_rejected(self) -> None:
        output = f"{ROWS[0]}\n  time: [not a criterion estimate]\n"
        with self.assertRaisesRegex(ReportError, "malformed time estimate"):
            parse_criterion_rows([output], [ROWS[0]])


class ReportTests(unittest.TestCase):
    def test_provenance_round_trip(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance()
        report_subject = subject()
        report = build_report([output], [ROWS[0]], report_subject)
        report = add_wall_rows(
            report,
            {"embedded_cli_erl_halt": 10.0, "disk_cli_erl_halt": 11.0},
        )
        self.assertEqual(decode_report(encode_report(report)), report)
        self.assertEqual(report["provenance"]["subject"], report_subject)
        self.assertEqual(
            report["provenance"]["embedded_archive"]["archive_sha256"], "abc"
        )
        self.assertEqual(report["wall_rows_ms"]["embedded_cli_erl_halt"], 10.0)

    def test_duplicate_or_missing_provenance_is_rejected(self) -> None:
        timed = row(ROWS[0], "1", "2", "3", "ms")
        with self.assertRaisesRegex(ReportError, "found 0"):
            build_report([timed], [ROWS[0]], {})
        record = provenance()
        with self.assertRaisesRegex(ReportError, "found 2"):
            build_report([timed + record + record], [ROWS[0]], subject())

    def test_malformed_provenance_is_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms")
        output += "DREAM_COLD_START_PROVENANCE {bad json}\n"
        with self.assertRaisesRegex(ReportError, "malformed benchmark provenance"):
            build_report([output], [ROWS[0]], {})

    def test_invalid_wall_values_are_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms")
        output += provenance()
        report = build_report([output], [ROWS[0]], subject())
        for value in [float("nan"), float("inf"), -0.1]:
            with self.subTest(value=value):
                with self.assertRaisesRegex(ReportError, "numeric mapping"):
                    add_wall_rows(report, {"bad": value})

    def test_policy_mismatch_is_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance(
            "boot-beams-stored"
        )
        with self.assertRaisesRegex(ReportError, "does not match"):
            build_report([output], [ROWS[0]], subject("deflated"))

    def test_invalid_method_statistics_are_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance().replace(
            '"entries":0', '"entries":-1', 1
        )
        with self.assertRaisesRegex(ReportError, "stored.entries"):
            build_report([output], [ROWS[0]], subject())


if __name__ == "__main__":
    unittest.main()
