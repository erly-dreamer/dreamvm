#!/usr/bin/env python3
"""Offline unit tests for ``perf_cold_start_report.py``."""

from __future__ import annotations

import sys
import hashlib
import json
import tempfile
import unittest
from unittest import mock
from io import StringIO
from pathlib import Path


sys.path.insert(0, str(Path(__file__).resolve().parent))

from perf_cold_start_report import (  # noqa: E402
    ReportError,
    add_full_evidence,
    add_spot_diagnostic,
    add_spot_binary_verification,
    add_spot_full_evidence,
    add_spot_wall,
    add_wall_observations,
    build_report,
    build_spot_report,
    decode_report,
    decode_spot_report,
    encode_report,
    parse_boot_diagnostics,
    parse_criterion_estimates,
    parse_criterion_rows,
    parse_perf_stat,
    parse_wall_observations_tsv,
    serve_monotonic_clock,
)


FIXTURES = Path(__file__).resolve().parent / "fixtures/cold-start-production-default-spot"
ROWS = [
    "cold_start_integrated/disk_otp_boot_to_ready",
    "cold_start_integrated/embedded_otp_bundle_construct",
    "cold_start_integrated/embedded_otp_boot_to_ready_image_disabled",
]


class MonotonicClockTests(unittest.TestCase):
    def test_one_timestamp_is_emitted_per_request(self) -> None:
        values = iter([123, 456, 789])
        output = StringIO()

        serve_monotonic_clock(["\n", "\n", "\n"], output, lambda: next(values))

        self.assertEqual(output.getvalue(), "123\n456\n789\n")

    def test_default_clock_does_not_move_backward(self) -> None:
        output = StringIO()

        serve_monotonic_clock(["\n", "\n"], output)

        first, second = (int(value) for value in output.getvalue().splitlines())
        self.assertLessEqual(first, second)


def row(name: str, low: str, middle: str, high: str, unit: str) -> str:
    return f"{name}\n  time:   [{low} {unit} {middle} {unit} {high} {unit}]\n"


def subject(policy: str = "deflated") -> dict[str, object]:
    return {
        "git_revision": "deadbeef",
        "otp_root": "/opt/otp 29",
        "otp_zip_policy": policy,
        "wall_repetitions": 3,
    }


def wall_observations(
    row_name: str = "gleam_run_warm", milliseconds: tuple[float, ...] = (1.0, 3.0, 100.0)
) -> list[dict[str, object]]:
    return [
        {
            "sequence": repetition,
            "row": row_name,
            "repetition": repetition,
            "milliseconds": elapsed,
        }
        for repetition, elapsed in enumerate(milliseconds, 1)
    ]


class CriterionParserTests(unittest.TestCase):
    def test_units_ansi_carriage_returns_and_substrings(self) -> None:
        output = "".join(
            [
                row(ROWS[0], "450", "500", "550", "ns"),
                "cold_start_integrated/not_disk_otp_boot_to_ready\n  time: [1 ms 2 ms 3 ms]\n",
                row(ROWS[1], "0.08", "0.09", "0.10", "s"),
                "\x1b[32m"
                + row(ROWS[2], "950", "1000", "1050", "µs").replace("\n", "\r")
                + "\x1b[0m",
            ]
        )
        parsed = parse_criterion_rows([output], ROWS)
        self.assertEqual(parsed[ROWS[0]], 0.0005)
        self.assertEqual(parsed[ROWS[1]], 90.0)
        self.assertEqual(parsed[ROWS[2]], 1.0)
        estimates = parse_criterion_estimates([output], ROWS)
        self.assertEqual(
            estimates[ROWS[2]], {"lower": 0.95, "point": 1.0, "upper": 1.05}
        )
        self.assertEqual(
            parse_criterion_rows([row(ROWS[0], "8", "9", "10", "us")], [ROWS[0]]),
            {ROWS[0]: 0.009},
        )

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

    def test_unordered_interval_is_rejected(self) -> None:
        output = row(ROWS[0], "3", "2", "1", "ms")
        with self.assertRaisesRegex(ReportError, "unordered confidence interval"):
            parse_criterion_estimates([output], [ROWS[0]])


class CriterionOverflowTests(unittest.TestCase):
    def test_overflowing_estimates_are_rejected(self) -> None:
        with self.assertRaisesRegex(ReportError, "not finite"):
            parse_criterion_rows([row(ROWS[0], "1", "2", "1e999", "s")], [ROWS[0]])


class ReportTests(unittest.TestCase):
    def test_report_round_trip(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms")
        report_subject = subject()
        report = build_report([output], [ROWS[0]], report_subject)
        report = add_wall_observations(report, wall_observations())
        self.assertEqual(decode_report(encode_report(report)), report)
        self.assertEqual(
            set(report),
            {
                "schema_version",
                "rows_ms",
                "criterion_estimates_ms",
                "subject",
                "wall_rows_ms",
                "wall_evidence",
                "wall_observations",
            },
        )
        self.assertEqual(report["subject"], report_subject)
        self.assertEqual(report["wall_rows_ms"]["gleam_run_warm"], 3.0)
        self.assertEqual(
            report["criterion_estimates_ms"][ROWS[0]],
            {"lower": 1.0, "point": 2.0, "upper": 3.0},
        )

    def test_subject_requires_a_known_otp_zip_policy(self) -> None:
        timed = row(ROWS[0], "1", "2", "3", "ms")
        with self.assertRaisesRegex(ReportError, "otp_zip_policy"):
            build_report([timed], [ROWS[0]], {})
        with self.assertRaisesRegex(ReportError, "otp_zip_policy"):
            build_report([timed], [ROWS[0]], subject("stored-everything"))
        self.assertEqual(
            build_report([timed], [ROWS[0]], subject("boot-beams-stored"))["subject"][
                "otp_zip_policy"
            ],
            "boot-beams-stored",
        )

    def test_invalid_criterion_payload_is_rejected_on_decode(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms")
        report = build_report([output], [ROWS[0]], subject())
        report["criterion_estimates_ms"][ROWS[0]]["point"] = 4.0
        with self.assertRaisesRegex(ReportError, "unordered interval"):
            decode_report(encode_report(report))

        report = build_report([output], [ROWS[0]], subject())
        report["rows_ms"][ROWS[0]] = 2.5
        with self.assertRaisesRegex(ReportError, "does not match rows_ms"):
            decode_report(encode_report(report))

        report = build_report([output], [ROWS[0]], subject())
        report["criterion_estimates_ms"][ROWS[0]]["extra"] = 4.0
        with self.assertRaisesRegex(ReportError, "invalid interval shape"):
            decode_report(encode_report(report))

        report = build_report([output], [ROWS[0]], subject())
        report["criterion_estimates_ms"][ROWS[0]]["lower"] = float("nan")
        with self.assertRaisesRegex(ReportError, "finite non-negative"):
            decode_report(encode_report(report))

        report = build_report([output], [ROWS[0]], subject())
        del report["subject"]
        with self.assertRaisesRegex(ReportError, "missing its subject"):
            decode_report(encode_report(report))


class ProductionDefaultSpotTests(unittest.TestCase):
    def test_decode_requires_a_known_otp_zip_policy(self) -> None:
        report = build_report([row(ROWS[0], "1", "2", "3", "ms")], [ROWS[0]], subject())
        del report["subject"]["otp_zip_policy"]
        with self.assertRaisesRegex(ReportError, "otp_zip_policy"):
            decode_report(encode_report(report))
        report["subject"]["otp_zip_policy"] = []
        with self.assertRaisesRegex(ReportError, "otp_zip_policy"):
            decode_report(encode_report(report))

    def fixture(self, name: str) -> str:
        return (FIXTURES / name).read_text(encoding="utf-8")

    def base(self) -> dict[str, object]:
        return build_spot_report(
            [self.fixture("criterion.txt")],
            json.loads(self.fixture("subject.json")),
        )

    def complete(self) -> dict[str, object]:
        report = add_spot_diagnostic(self.base(), self.fixture("diagnostic.jsonl"))
        report = add_spot_wall(
            report, parse_wall_observations_tsv(self.fixture("wall.tsv"))
        )
        report = add_spot_full_evidence(
            report, self.fixture("perf.csv"), self.fixture("resources.json")
        )
        subject_payload = report["subject"]
        report["post_measurement_binary"] = {
            "path": subject_payload["dream_binary"],
            "sha256": subject_payload["dream_binary_sha256"],
            "bytes": subject_payload["dream_binary_bytes"],
        }
        return report

    def test_complete_fixture_pins_the_narrow_production_shape(self) -> None:
        report = self.complete()
        self.assertEqual(decode_spot_report(encode_report(report), complete=True), report)
        self.assertEqual(
            set(report["rows_ms"]),
            {"cold_start_integrated/embedded_otp_boot_to_ready_image_disabled"},
        )
        self.assertEqual(
            report["subject"]["scrubbed_environment"],
            {
                "DREAMVM_EMBED_OTP_ROOT": None,
                "DREAMVM_EMBED_OTP_ARCHIVE": None,
                "DREAMVM_EMBED_OTP_ZIP_POLICY": None,
            },
        )
        self.assertEqual(
            report["production_diagnostic"]["resolved_sources"],
            {"embedded_archive": 1},
        )
        self.assertEqual(
            report["production_diagnostic"]["compression_counts"], {"stored": 1}
        )
        self.assertEqual(len(report["production_wall"]["observations"]), 10)
        self.assertEqual(
            [item["repetition"] for item in report["production_wall"]["observations"]],
            list(range(1, 11)),
        )
        self.assertEqual(set(report["production_full_evidence"]), {"perf", "resources"})

    def test_embed_inputs_and_disk_resolution_cannot_enter_the_spot(self) -> None:
        subject_payload = json.loads(self.fixture("subject.json"))
        subject_payload["scrubbed_environment"]["DREAMVM_EMBED_OTP_ZIP_POLICY"] = "deflated"
        with self.assertRaisesRegex(ReportError, "every embedded input as scrubbed"):
            build_spot_report([self.fixture("criterion.txt")], subject_payload)

        disk_boot = "".join(
            line + "\n"
            for line in self.fixture("diagnostic.jsonl").splitlines()
            if '"embedded module read"' not in line
        ).replace('"source":"embedded_archive"', '"source":"filesystem"')
        with self.assertRaisesRegex(ReportError, "only from the embedded archive"):
            add_spot_diagnostic(self.base(), disk_boot)

    def test_spot_requires_ten_ordered_samples_and_full_evidence(self) -> None:
        observations = parse_wall_observations_tsv(self.fixture("wall.tsv"))
        with self.assertRaisesRegex(ReportError, "ten wall observations"):
            add_spot_wall(self.base(), observations[:-1])
        observations[1]["repetition"] = 3
        with self.assertRaisesRegex(ReportError, "out of order"):
            add_spot_wall(self.base(), observations)

        incomplete = add_spot_wall(
            add_spot_diagnostic(self.base(), self.fixture("diagnostic.jsonl")),
            parse_wall_observations_tsv(self.fixture("wall.tsv")),
        )
        with self.assertRaisesRegex(ReportError, "production_full_evidence"):
            decode_spot_report(encode_report(incomplete), complete=True)

    def test_complete_spot_schema_rejects_tampered_shapes_and_values(self) -> None:
        report = self.complete()
        report["unexpected"] = True
        with self.assertRaisesRegex(ReportError, "top-level shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        del report["subject"]
        with self.assertRaisesRegex(ReportError, "top-level shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        del report["subject"]["otp_pin"]
        with self.assertRaisesRegex(ReportError, "subject.*invalid shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["subject"]["built_binary"]["bytes"] += 1
        with self.assertRaisesRegex(ReportError, "snapshot does not match"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["production_diagnostic"] = {"prepared_modules": 1}
        with self.assertRaisesRegex(ReportError, "diagnostic.*invalid shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["production_full_evidence"]["perf"]["instructions"] = "many"
        with self.assertRaisesRegex(ReportError, "finite non-negative"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        del report["production_full_evidence"]["resources"]["max_rss_kb"]
        with self.assertRaisesRegex(ReportError, "resources.*invalid shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["production_wall"]["summary"]["median_ms"] = 1.0
        with self.assertRaisesRegex(ReportError, "inconsistent median_ms"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["post_measurement_binary"]["sha256"] = "d" * 64
        with self.assertRaisesRegex(ReportError, "changed during measurement"):
            decode_spot_report(encode_report(report), complete=True)

    def test_post_measurement_binary_is_rehashed_and_restatted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "dreamvm"
            binary.write_bytes(b"first binary")
            subject_payload = json.loads(self.fixture("subject.json"))
            subject_payload["dream_binary"] = str(binary.resolve())
            subject_payload["dream_binary_sha256"] = hashlib.sha256(
                binary.read_bytes()
            ).hexdigest()
            subject_payload["dream_binary_bytes"] = binary.stat().st_size
            subject_payload["built_binary"]["sha256"] = subject_payload[
                "dream_binary_sha256"
            ]
            subject_payload["built_binary"]["bytes"] = subject_payload[
                "dream_binary_bytes"
            ]
            report = build_spot_report(
                [self.fixture("criterion.txt")], subject_payload
            )
            report = add_spot_diagnostic(report, self.fixture("diagnostic.jsonl"))
            report = add_spot_wall(
                report, parse_wall_observations_tsv(self.fixture("wall.tsv"))
            )
            report = add_spot_full_evidence(
                report, self.fixture("perf.csv"), self.fixture("resources.json")
            )
            verified = add_spot_binary_verification(report, binary)
            decode_spot_report(encode_report(verified), complete=True)

            binary.write_bytes(b"changed binary")
            with self.assertRaisesRegex(ReportError, "changed during measurement"):
                add_spot_binary_verification(report, binary)

            # The recorded size comes from the hashed bytes, not a later stat.
            binary.write_bytes(b"first binary")
            with mock.patch.object(Path, "stat", side_effect=AssertionError("stat")):
                verified = add_spot_binary_verification(report, binary)
            self.assertEqual(
                verified["post_measurement_binary"]["bytes"], len(b"first binary")
            )

    def test_full_and_spot_schemas_remain_distinct(self) -> None:
        with self.assertRaisesRegex(ReportError, "schema version 5"):
            decode_report(encode_report(self.base()))
        historical = build_report(
            [row(ROWS[0], "1", "2", "3", "ms")],
            [ROWS[0]],
            subject(),
        )
        with self.assertRaisesRegex(ReportError, "top-level shape"):
            decode_spot_report(encode_report(historical))

    def test_non_mapping_rows_are_typed_errors(self) -> None:
        for field in ("rows_ms", "criterion_estimates_ms"):
            report = self.base()
            report[field] = 7
            with self.assertRaisesRegex(ReportError, field):
                decode_spot_report(encode_report(report))

    def test_wall_indices_must_be_integers(self) -> None:
        for field in ("sequence", "repetition"):
            report = self.complete()
            report["production_wall"]["observations"][1][field] = 2.0
            with self.assertRaisesRegex(ReportError, f"{field} must be an integer"):
                decode_spot_report(encode_report(report), complete=True)
        report = self.complete()
        report["production_wall"]["observations"][0]["sequence"] = True
        with self.assertRaisesRegex(ReportError, "sequence must be an integer"):
            decode_spot_report(encode_report(report), complete=True)

    def test_null_sections_are_rejected(self) -> None:
        report = self.complete()
        report["production_wall"] = None
        with self.assertRaisesRegex(ReportError, "production_wall must not be null"):
            decode_spot_report(encode_report(report), complete=True)

    def test_wall_constructor_rejects_extra_observation_fields(self) -> None:
        observations = parse_wall_observations_tsv(self.fixture("wall.tsv"))
        observations[0]["extra"] = 1
        base = add_spot_diagnostic(self.base(), self.fixture("diagnostic.jsonl"))
        with self.assertRaisesRegex(ReportError, "invalid shape"):
            add_spot_wall(base, observations)

    def test_spot_perf_rows_without_repeat_variance_are_rejected(self) -> None:
        perf = self.fixture("perf.csv") + "5,,cpu_atom/instructions/u,1000000,100.00,\n"
        with self.assertRaisesRegex(ReportError, "repeat variance is missing"):
            parse_perf_stat(perf)


def trace_event(target: str, **fields: object) -> str:
    return json.dumps({"target": target, "fields": fields}) + "\n"


def diagnostic(
    module: str = "erl_eval",
    *,
    source: str | None = None,
    compression: str = "deflated",
) -> str:
    source = source or ("filesystem" if module == "file" else "embedded_archive")
    output = trace_event(
        "dreamvm_code_server::load",
        message="module resolved",
        module=module,
        source=source,
        bytes=100,
        resolve_us=5,
    )
    if source == "embedded_archive":
        output += trace_event(
            "dreamvm_code_server::load",
            message="embedded module read",
            module=module,
            entry=f"lib/kernel/ebin/{module}.beam",
            compression=compression,
            compressed_bytes=60,
            uncompressed_bytes=100,
            entry_read_us=7,
        )
    output += trace_event(
        "dreamvm_code_server::load",
        message="module prepared",
        module=module,
    )
    return output


class EvidenceTests(unittest.TestCase):
    def report(self) -> dict[str, object]:
        return build_report([row(ROWS[0], "1", "2", "3", "ms")], [ROWS[0]], subject())

    def test_diagnostics_aggregate_sources_reads_and_stage_totals(self) -> None:
        parsed = parse_boot_diagnostics(diagnostic() + diagnostic("file"))
        self.assertEqual(parsed["prepared_modules"], 2)
        self.assertEqual(parsed["resolved_modules"], 2)
        self.assertEqual(
            parsed["resolved_sources"], {"embedded_archive": 1, "filesystem": 1}
        )
        self.assertEqual(parsed["compression_counts"], {"deflated": 1})
        self.assertEqual(
            parsed["bytes"],
            {"resolved": 200, "archive_compressed": 60, "archive_uncompressed": 100},
        )
        self.assertEqual(parsed["timings_us"], {"resolve": 10.0, "archive_read": 7.0})
        self.assertEqual(
            set(parsed["module_population_sha256"]), {"resolved", "prepared"}
        )
        self.assertEqual(
            set(parsed["record_population_sha256"]), {"resolved", "embedded_reads"}
        )
        digests = [
            *parsed["module_population_sha256"].values(),
            *parsed["record_population_sha256"].values(),
        ]
        self.assertTrue(all(len(digest) == 64 for digest in digests))

    def test_diagnostic_populations_identify_modules_and_records(self) -> None:
        base = parse_boot_diagnostics(diagnostic())
        renamed = parse_boot_diagnostics(diagnostic("lists"))
        recompressed = parse_boot_diagnostics(diagnostic(compression="stored"))
        self.assertNotEqual(
            base["module_population_sha256"], renamed["module_population_sha256"]
        )
        self.assertEqual(
            base["module_population_sha256"], recompressed["module_population_sha256"]
        )
        self.assertNotEqual(
            base["record_population_sha256"]["embedded_reads"],
            recompressed["record_population_sha256"]["embedded_reads"],
        )

    def test_diagnostics_require_prepared_and_resolved_modules(self) -> None:
        resolved_only = "".join(
            line + "\n"
            for line in diagnostic().splitlines()
            if '"module prepared"' not in line
        )
        with self.assertRaisesRegex(ReportError, "no prepared modules"):
            parse_boot_diagnostics(resolved_only)
        with self.assertRaisesRegex(ReportError, "no resolved modules"):
            parse_boot_diagnostics(
                trace_event(
                    "dreamvm_code_server::load",
                    message="module prepared",
                    module="erl_eval",
                )
            )

    def test_malformed_relevant_diagnostic_json_is_rejected(self) -> None:
        with self.assertRaisesRegex(ReportError, "malformed relevant diagnostic"):
            parse_boot_diagnostics("{dreamvm_code_server bad json}\n")

    def test_embedded_read_requires_an_embedded_resolution(self) -> None:
        with self.assertRaisesRegex(ReportError, "archive reads"):
            parse_boot_diagnostics(
                diagnostic().replace(
                    '"source": "embedded_archive"', '"source": "filesystem"'
                )
            )

    def test_wall_observations_retain_order_population_and_robust_spread(self) -> None:
        observations = parse_wall_observations_tsv(
            "1\tgleam_run_warm\t1\t1.0\n"
            "2\tgleam_run_warm\t2\t3.0\n"
            "3\tgleam_run_warm\t3\t100.0\n"
            "4\tdisk_cli_erl_halt\t1\t2.0\n"
            "5\tdisk_cli_erl_halt\t2\t4.0\n"
            "6\tdisk_cli_erl_halt\t3\t6.0\n"
        )
        report = add_wall_observations(self.report(), observations)
        self.assertEqual(report["wall_observations"], observations)
        self.assertEqual(
            report["wall_evidence"]["gleam_run_warm"]["samples_ms"],
            [1.0, 3.0, 100.0],
        )
        self.assertEqual(
            report["wall_rows_ms"], {"gleam_run_warm": 3.0, "disk_cli_erl_halt": 4.0}
        )
        self.assertEqual(
            report["wall_evidence"]["gleam_run_warm"][
                "median_absolute_deviation_ms"
            ],
            2.0,
        )

    def test_wall_observations_reject_wrong_repetition_population(self) -> None:
        with self.assertRaisesRegex(ReportError, "wall_repetitions"):
            add_wall_observations(self.report(), wall_observations()[:-1])
        observations = wall_observations()
        observations[1]["sequence"] = 3
        with self.assertRaisesRegex(ReportError, "contiguous"):
            add_wall_observations(self.report(), observations)

    def test_decode_rejects_inconsistent_wall_summary(self) -> None:
        report = add_wall_observations(self.report(), wall_observations())
        report["wall_evidence"]["gleam_run_warm"]["median_ms"] = 9.0
        with self.assertRaisesRegex(ReportError, "inconsistent median_ms"):
            decode_report(encode_report(report))

        report = add_wall_observations(self.report(), wall_observations())
        report["wall_rows_ms"]["gleam_run_warm"] = 9.0
        with self.assertRaisesRegex(ReportError, "does not match wall_rows_ms"):
            decode_report(encode_report(report))

        report = add_wall_observations(self.report(), wall_observations())
        report["wall_observations"][0]["row"] = "disk_cli_erl_halt"
        with self.assertRaisesRegex(ReportError, "wall_repetitions"):
            decode_report(encode_report(report))

        report = add_wall_observations(self.report(), wall_observations())
        del report["wall_evidence"]
        with self.assertRaisesRegex(ReportError, "incomplete wall evidence"):
            decode_report(encode_report(report))

    def test_wall_sample_tsv_is_strict(self) -> None:
        with self.assertRaisesRegex(ReportError, "SEQUENCE<TAB>NAME"):
            parse_wall_observations_tsv("not-tab-separated\n")

    def test_perf_parser_sums_hybrid_rows(self) -> None:
        parsed = parse_perf_stat(
            "\n".join(
                [
                    "100,,cpu_core/instructions/u,1000,100.00,",
                    "50,,cpu_atom/instructions/u,1000,100.00,",
                    "200,,cpu_core/cycles/u,1000,100.00,",
                    "10,msec,task-clock:u,1000,100.00,",
                ]
            )
        )
        self.assertEqual(
            parsed, {"instructions": 150.0, "cycles": 200.0, "task-clock": 10.0}
        )

    def test_perf_parser_retains_trailing_repeat_noise(self) -> None:
        parsed = parse_perf_stat(
            "\n".join(
                [
                    "100,,cpu_atom/instructions/u,1000,100.00,1.25%,",
                    "200,,cpu_atom/cycles/u,1000,100.00,2.50%,",
                    "10,msec,task-clock:u,1000,100.00,3.75%,",
                ]
            )
        )
        self.assertEqual(parsed["instructions"], 100.0)
        self.assertEqual(
            parsed["repeat_observations"]["instructions"],
            [
                {
                    "event": "cpu_atom/instructions/u",
                    "relative_standard_deviation_percent": 1.25,
                    "running_percent": 100.0,
                }
            ],
        )

    def test_perf_parser_accepts_perf_7_1_leading_repeat_noise(self) -> None:
        parsed = parse_perf_stat(
            "\n".join(
                [
                    "100,,cpu_atom/instructions/u,0.00%,7259056,100.00,,",
                    "200,,cpu_atom/cycles/u,0.98%,7259056,100.00,,",
                    "10,msec,task-clock:u,4.88%,7259056,100.00,,",
                ]
            )
        )
        self.assertEqual(
            parsed["repeat_observations"]["cycles"][0][
                "relative_standard_deviation_percent"
            ],
            0.98,
        )

    def test_perf_parser_rejects_multiplexed_events(self) -> None:
        perf = "\n".join(
            [
                "100,,instructions:u,1000,98.00,",
                "200,,cycles:u,1000,100.00,",
                "10,msec,task-clock:u,1000,100.00,",
            ]
        )
        with self.assertRaisesRegex(ReportError, "perf multiplexed instructions"):
            parse_perf_stat(perf)

    def test_full_evidence_round_trip(self) -> None:
        perf = "\n".join(
            [
                "100,,instructions:u,1000,100.00,",
                "200,,cycles:u,1000,100.00,",
                "10,msec,task-clock:u,1000,100.00,",
            ]
        )
        resources = (
            '{"repetitions":3,"wall_ms_median":4.5,'
            '"minor_faults_median":6,"major_faults_median":0,"max_rss_kb":99}'
        )
        report = add_full_evidence(self.report(), perf, resources)
        self.assertEqual(set(report["full_evidence"]), {"perf", "resources"})
        self.assertEqual(report["full_evidence"]["resources"]["max_rss_kb"], 99.0)
        self.assertEqual(decode_report(encode_report(report)), report)

    def test_present_full_evidence_is_validated_on_decode(self) -> None:
        perf = "\n".join(
            [
                "100,,instructions:u,1000,100.00,",
                "200,,cycles:u,1000,100.00,",
                "10,msec,task-clock:u,1000,100.00,",
            ]
        )
        resources = (
            '{"repetitions":3,"wall_ms_median":4.5,'
            '"minor_faults_median":6,"major_faults_median":0,"max_rss_kb":99}'
        )
        report = add_full_evidence(self.report(), perf, resources)
        report["full_evidence"]["perf"]["cycles"] = -1
        with self.assertRaisesRegex(ReportError, "finite non-negative"):
            decode_report(encode_report(report))
        report["full_evidence"]["perf"]["cycles"] = 10**309
        with self.assertRaisesRegex(ReportError, "finite non-negative"):
            decode_report(encode_report(report))
        report = add_full_evidence(self.report(), perf, resources)
        report["full_evidence"]["resources"] = None
        with self.assertRaisesRegex(ReportError, "invalid shape"):
            decode_report(encode_report(report))
        with self.assertRaisesRegex(ReportError, "require 3 repetitions"):
            add_full_evidence(
                self.report(), perf, resources.replace('"repetitions":3', '"repetitions":4')
            )


if __name__ == "__main__":
    unittest.main()
