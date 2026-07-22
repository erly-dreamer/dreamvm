#!/usr/bin/env python3
"""Offline unit tests for ``perf_cold_start_report.py``."""

from __future__ import annotations

import sys
import hashlib
import json
import tempfile
import unittest
from io import StringIO
from pathlib import Path


sys.path.insert(0, str(Path(__file__).resolve().parent))

from perf_cold_start_report import (  # noqa: E402
    ReportError,
    add_boot_diagnostics,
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
    "cold_start/scheduler_init",
    "cold_start/kernel_boot_to_ready",
    "cold_start_integrated/disk_otp_boot_to_ready",
    "cold_start_integrated/embedded_otp_bundle_construct",
    "cold_start_integrated/embedded_otp_boot_to_ready",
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


def provenance(policy: str = "deflated") -> str:
    return (
        'DREAM_COLD_START_PROVENANCE {"kind":"embedded_otp",'
        '"archive_sha256":"abc","archive_bytes":42,"ebin_dirs":3,'
        '"boot_image":{"sha256":"'
        + "ab" * 32
        + '","bytes":123,"modules":17},'
        '"production_boot_image_attached":false,'
        '"enabled_row_activation":"DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",'
        f'"archive_source":"packed-root","zip_policy":"{policy}",'
        '"stored":{"entries":0,"compressed_bytes":0,"uncompressed_bytes":0},'
        '"deflated":{"entries":7,"compressed_bytes":31,'
        '"uncompressed_bytes":52}}\n'
    )


def subject(policy: str = "deflated") -> dict[str, object]:
    return {
        "git_revision": "deadbeef",
        "otp_root": "/opt/otp 29",
        "otp_zip_policy": policy,
        "production_boot_image_attached": False,
        "enabled_row_activation": "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1",
        "wall_repetitions": 3,
        "wall_pair_schedule": "AB/BA alternating per repetition, enabled first",
    }


def paired_observations(base: str = "gleam_run_warm") -> list[dict[str, object]]:
    disabled = f"{base}_image_disabled"
    rows = [base, disabled, disabled, base, base, disabled]
    repetitions = [1, 1, 2, 2, 3, 3]
    milliseconds = [1.0, 2.0, 4.0, 3.0, 100.0, 6.0]
    return [
        {
            "sequence": sequence,
            "row": row_name,
            "repetition": repetition,
            "milliseconds": elapsed,
        }
        for sequence, (row_name, repetition, elapsed) in enumerate(
            zip(rows, repetitions, milliseconds), 1
        )
    ]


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
                row(ROWS[5], "1.1", "1.2", "1.3", "ms"),
            ]
        )
        parsed = parse_criterion_rows([output], ROWS)
        self.assertEqual(parsed[ROWS[0]], 0.0005)
        self.assertEqual(parsed[ROWS[1]], 90.0)
        self.assertEqual(parsed[ROWS[2]], 90.0)
        self.assertEqual(parsed[ROWS[3]], 1.0)
        self.assertEqual(parsed[ROWS[4]], 0.9)
        self.assertEqual(parsed[ROWS[5]], 1.2)
        estimates = parse_criterion_estimates([output], ROWS)
        self.assertEqual(
            estimates[ROWS[3]], {"lower": 0.95, "point": 1.0, "upper": 1.05}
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


class ReportTests(unittest.TestCase):
    def test_provenance_round_trip(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance()
        report_subject = subject()
        report = build_report([output], [ROWS[0]], report_subject)
        report = add_wall_observations(
            report, paired_observations(), ["gleam_run_warm"]
        )
        self.assertEqual(decode_report(encode_report(report)), report)
        self.assertEqual(report["provenance"]["subject"], report_subject)
        self.assertEqual(
            report["provenance"]["embedded_archive"]["archive_sha256"], "abc"
        )
        self.assertEqual(report["wall_rows_ms"]["gleam_run_warm"], 3.0)
        self.assertEqual(
            report["criterion_estimates_ms"][ROWS[0]],
            {"lower": 1.0, "point": 2.0, "upper": 3.0},
        )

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

    def test_invalid_criterion_payload_is_rejected_on_decode(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms")
        output += provenance()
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

    def test_policy_mismatch_is_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance(
            "boot-beams-stored"
        )
        with self.assertRaisesRegex(ReportError, "does not match"):
            build_report([output], [ROWS[0]], subject("deflated"))

    def test_production_image_semantics_are_required_in_provenance(self) -> None:
        timed = row(ROWS[0], "1", "2", "3", "ms")
        attached = provenance().replace(
            '"production_boot_image_attached":false',
            '"production_boot_image_attached":true',
        )
        with self.assertRaisesRegex(ReportError, "detached production image"):
            build_report([timed + attached], [ROWS[0]], subject())

        wrong_subject = subject()
        wrong_subject["enabled_row_activation"] = "old-seam"
        with self.assertRaisesRegex(ReportError, "enabled-row activation"):
            build_report([timed + provenance()], [ROWS[0]], wrong_subject)

    def test_invalid_method_statistics_are_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance().replace(
            '"entries":0', '"entries":-1', 1
        )
        with self.assertRaisesRegex(ReportError, "stored.entries"):
            build_report([output], [ROWS[0]], subject())

    def test_invalid_boot_image_provenance_is_rejected(self) -> None:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance().replace(
            '"modules":17', '"modules":0'
        )
        with self.assertRaisesRegex(ReportError, "boot_image.modules"):
            build_report([output], [ROWS[0]], subject())


class ProductionDefaultSpotTests(unittest.TestCase):
    def fixture(self, name: str) -> str:
        return (FIXTURES / name).read_text(encoding="utf-8")

    def base(self) -> dict[str, object]:
        return build_spot_report(
            [self.fixture("criterion.txt")],
            __import__("json").loads(self.fixture("subject.json")),
        )

    def complete(self) -> dict[str, object]:
        report = add_spot_diagnostic(self.base(), self.fixture("diagnostic.jsonl"))
        report = add_spot_wall(
            report, parse_wall_observations_tsv(self.fixture("wall.tsv"))
        )
        report = add_spot_full_evidence(
            report, self.fixture("perf.csv"), self.fixture("resources.json")
        )
        subject_payload = report["provenance"]["subject"]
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
            report["provenance"]["subject"]["scrubbed_environment"],
            {
                "DREAM_EMBED_OTP_ROOT": None,
                "DREAM_EMBED_OTP_ARCHIVE": None,
                "DREAM_EMBED_OTP_BOOT_IMAGE": None,
                "DREAM_EMBED_OTP_ZIP_POLICY": None,
                "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE": None,
            },
        )
        self.assertIsNone(report["provenance"]["subject"]["otp_zip_selector"])
        self.assertEqual(
            report["production_diagnostic"]["admission_counts"],
            {"accepted": 0, "raw_fallback": 0, "not_considered": 1},
        )
        self.assertEqual(len(report["production_wall"]["observations"]), 10)
        self.assertEqual(
            [item["repetition"] for item in report["production_wall"]["observations"]],
            list(range(1, 11)),
        )
        self.assertEqual(set(report["production_full_evidence"]), {"perf", "resources"})
        self.assertNotIn("boot_image_diagnostics", report)
        self.assertNotIn("enabled", report["production_full_evidence"])

    def test_selector_or_enabled_execution_cannot_enter_spot_provenance(self) -> None:
        subject_payload = __import__("json").loads(self.fixture("subject.json"))
        subject_payload["otp_zip_selector"] = "boot-beams-stored"
        with self.assertRaisesRegex(ReportError, "absent OTP ZIP selector"):
            build_spot_report([self.fixture("criterion.txt")], subject_payload)

        with self.assertRaisesRegex(ReportError, "accepted image modules"):
            add_spot_diagnostic(
                self.base(),
                self.fixture("diagnostic.jsonl").replace(
                    '"admission":"not_considered"', '"admission":"accepted"'
                ).replace(
                    '{"target":"dreamvm_code_server::load","fields":{"message":"load","module":"erl_eval","parse_us":10,"lower_us":20}}\n',
                    "",
                ),
            )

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
        del report["provenance"]
        with self.assertRaisesRegex(ReportError, "top-level shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        del report["provenance"]["subject"]["otp_pin"]
        with self.assertRaisesRegex(ReportError, "subject.*invalid shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["provenance"]["subject"]["built_binary"]["bytes"] += 1
        with self.assertRaisesRegex(ReportError, "snapshot does not match"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        del report["provenance"]["embedded_archive"]["ebin_dirs"]
        with self.assertRaisesRegex(ReportError, "archive.*invalid shape"):
            decode_spot_report(encode_report(report), complete=True)

        report = self.complete()
        report["production_diagnostic"] = {
            "admission_counts": {"accepted": 0, "raw_fallback": 0, "not_considered": 1}
        }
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

    def test_historical_and_spot_schemas_remain_distinct(self) -> None:
        with self.assertRaisesRegex(ReportError, "schema version 4"):
            decode_report(encode_report(self.base()))
        historical = build_report(
            [row(ROWS[0], "1", "2", "3", "ms") + provenance()],
            [ROWS[0]],
            subject(),
        )
        with self.assertRaisesRegex(ReportError, "top-level shape"):
            decode_spot_report(encode_report(historical))


def trace_event(target: str, **fields: object) -> str:
    return __import__("json").dumps({"target": target, "fields": fields}) + "\n"


def diagnostic(
    admission: str,
    module: str = "erl_eval",
    *,
    source: str | None = None,
    compression: str = "deflated",
    compressed_bytes: int = 60,
    uncompressed_bytes: int = 100,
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
            compressed_bytes=compressed_bytes,
            uncompressed_bytes=uncompressed_bytes,
            entry_read_us=7,
        )
    output += trace_event(
        "dreamvm_code_server::load",
        message="module prepared",
        module=module,
        admission=admission,
        prepare_us=30,
    )
    if admission != "accepted":
        output += trace_event(
            "dreamvm_code_server::load",
            message="load",
            module=module,
            parse_us=10,
            lower_us=20,
        )
    if admission == "raw_fallback":
        output += trace_event(
            "dreamvm_code_server::boot_image",
            message="boot-image admission fell back to selected raw BEAM",
            module=module,
            reason="raw digest mismatch",
        )
    output += trace_event(
        "dreamvm_code_server::load",
        message="module generation published",
        module=module,
        outcome="loaded",
        publish_us=3,
    )
    return output


class EvidenceTests(unittest.TestCase):
    def report(self) -> dict[str, object]:
        output = row(ROWS[0], "1", "2", "3", "ms") + provenance()
        return build_report([output], [ROWS[0]], subject())

    def test_paired_diagnostics_aggregate_admission_and_stage_totals(self) -> None:
        enabled = diagnostic("accepted") + diagnostic("not_considered", "file")
        disabled = diagnostic("not_considered") + diagnostic("not_considered", "file")
        report = add_boot_diagnostics(self.report(), enabled, disabled)
        self.assertEqual(
            report["boot_image_diagnostics"]["enabled"]["admission_counts"],
            {"accepted": 1, "raw_fallback": 0, "not_considered": 1},
        )
        self.assertEqual(
            report["boot_image_diagnostics"]["disabled"]["timings_us"],
            {
                "resolve": 10.0,
                "archive_read": 7.0,
                "parse": 20.0,
                "lower": 40.0,
                "prepare": 60.0,
                "publish": 6.0,
            },
        )
        self.assertEqual(
            report["boot_image_diagnostics"]["enabled"]["compression_counts"],
            {"deflated": 1},
        )
        self.assertEqual(
            report["boot_image_diagnostics"]["enabled"]["published_generations"],
            2,
        )
        populations = report["boot_image_diagnostics"]["enabled"]
        self.assertNotIn("_module_populations", populations)
        self.assertEqual(
            set(populations["module_population_sha256"]),
            {"resolved", "prepared", "published"},
        )
        self.assertTrue(
            all(
                len(digest) == 64
                for digest in populations["module_population_sha256"].values()
            )
        )
        self.assertEqual(
            set(populations["record_population_sha256"]),
            {"resolved", "embedded_reads"},
        )
        self.assertTrue(
            all(
                len(digest) == 64
                for digest in populations["record_population_sha256"].values()
            )
        )

    def test_fallback_reason_histogram_is_preserved(self) -> None:
        parsed = parse_boot_diagnostics(
            diagnostic("raw_fallback") + diagnostic("raw_fallback", "file")
        )
        self.assertEqual(parsed["admission_counts"]["raw_fallback"], 2)
        self.assertEqual(parsed["fallback_reasons"], {"raw digest mismatch": 2})

    def test_diagnostics_reject_incomplete_raw_and_fallback_records(self) -> None:
        raw_event = trace_event(
            "dreamvm_code_server::load",
            message="load",
            module="erl_eval",
            parse_us=10,
            lower_us=20,
        )
        with self.assertRaisesRegex(ReportError, "raw load count"):
            add_boot_diagnostics(
                self.report(),
                diagnostic("accepted"),
                diagnostic("not_considered").replace(raw_event, ""),
            )
        fallback_event = trace_event(
            "dreamvm_code_server::boot_image",
            message="boot-image admission fell back to selected raw BEAM",
            module="erl_eval",
            reason="raw digest mismatch",
        )
        with self.assertRaisesRegex(ReportError, "fallback reasons"):
            add_boot_diagnostics(
                self.report(),
                diagnostic("accepted"),
                diagnostic("raw_fallback").replace(fallback_event, ""),
            )

    def test_malformed_relevant_diagnostic_json_is_rejected(self) -> None:
        with self.assertRaisesRegex(ReportError, "malformed relevant diagnostic"):
            parse_boot_diagnostics("{dreamvm_code_server bad json}\n")

    def test_embedded_read_requires_an_embedded_resolution(self) -> None:
        with self.assertRaisesRegex(ReportError, "archive reads"):
            parse_boot_diagnostics(
                diagnostic("not_considered").replace(
                    '"source": "embedded_archive"', '"source": "filesystem"'
                )
            )

    def test_paired_diagnostics_require_the_same_module_populations(self) -> None:
        enabled = diagnostic("accepted", "erl_eval") + diagnostic(
            "not_considered", "file"
        )
        disabled = diagnostic("not_considered", "lists") + diagnostic(
            "not_considered", "file"
        )
        with self.assertRaisesRegex(ReportError, "different populations"):
            add_boot_diagnostics(self.report(), enabled, disabled)

    def test_paired_diagnostics_reject_per_module_source_swaps(self) -> None:
        enabled = diagnostic(
            "accepted", "erl_eval", source="embedded_archive"
        ) + diagnostic("not_considered", "file", source="filesystem")
        disabled = diagnostic(
            "not_considered", "erl_eval", source="filesystem"
        ) + diagnostic("not_considered", "file", source="embedded_archive")
        with self.assertRaisesRegex(ReportError, "different populations"):
            add_boot_diagnostics(self.report(), enabled, disabled)

    def test_paired_diagnostics_reject_archive_metadata_mismatch(self) -> None:
        enabled = diagnostic("accepted", compression="deflated")
        disabled = diagnostic(
            "not_considered",
            compression="stored",
            compressed_bytes=100,
            uncompressed_bytes=100,
        )
        with self.assertRaisesRegex(ReportError, "different populations"):
            add_boot_diagnostics(self.report(), enabled, disabled)

    def test_wall_observations_require_enabled_disabled_pairs(self) -> None:
        with self.assertRaisesRegex(ReportError, "enabled/disabled pairs"):
            add_wall_observations(
                self.report(),
                [
                    {
                        "sequence": repetition,
                        "row": "gleam_run_warm",
                        "repetition": repetition,
                        "milliseconds": 1.0,
                    }
                    for repetition in range(1, 4)
                ],
                ["gleam_run_warm"],
            )
        paired = add_wall_observations(
            self.report(), paired_observations(), ["gleam_run_warm"]
        )
        self.assertEqual(paired["wall_rows_ms"]["gleam_run_warm"], 3.0)

    def test_wall_observations_retain_order_population_and_robust_spread(self) -> None:
        observations = parse_wall_observations_tsv(
            "1\tgleam_run_warm\t1\t1.0\n"
            "2\tgleam_run_warm_image_disabled\t1\t2.0\n"
            "3\tgleam_run_warm_image_disabled\t2\t4.0\n"
            "4\tgleam_run_warm\t2\t3.0\n"
            "5\tgleam_run_warm\t3\t100.0\n"
            "6\tgleam_run_warm_image_disabled\t3\t6.0\n"
        )
        report = add_wall_observations(
            self.report(), observations, ["gleam_run_warm"]
        )
        self.assertEqual(report["wall_observations"], observations)
        self.assertEqual(
            report["wall_evidence"]["gleam_run_warm"]["samples_ms"],
            [1.0, 3.0, 100.0],
        )
        self.assertEqual(report["wall_rows_ms"]["gleam_run_warm"], 3.0)
        self.assertEqual(
            report["wall_evidence"]["gleam_run_warm"][
                "median_absolute_deviation_ms"
            ],
            2.0,
        )

    def test_wall_observations_reject_all_a_then_b_order(self) -> None:
        base = "gleam_run_warm"
        disabled = f"{base}_image_disabled"
        observations = [
            {
                "sequence": sequence,
                "row": row_name,
                "repetition": repetition,
                "milliseconds": 1.0,
            }
            for sequence, (row_name, repetition) in enumerate(
                [
                    (base, 1),
                    (base, 2),
                    (base, 3),
                    (disabled, 1),
                    (disabled, 2),
                    (disabled, 3),
                ],
                1,
            )
        ]
        with self.assertRaisesRegex(ReportError, "does not follow AB/BA order"):
            add_wall_observations(self.report(), observations, [base])

    def test_wall_observations_reject_wrong_repetition_population(self) -> None:
        observations = paired_observations()[:-2]
        with self.assertRaisesRegex(ReportError, "wall_repetitions"):
            add_wall_observations(
                self.report(), observations, ["gleam_run_warm"]
            )

    def test_decode_rejects_inconsistent_wall_summary_and_schedule(self) -> None:
        report = add_wall_observations(
            self.report(), paired_observations(), ["gleam_run_warm"]
        )
        report["wall_evidence"]["gleam_run_warm"]["median_ms"] = 9.0
        with self.assertRaisesRegex(ReportError, "inconsistent median_ms"):
            decode_report(encode_report(report))

        report = add_wall_observations(
            self.report(), paired_observations(), ["gleam_run_warm"]
        )
        report["wall_observations"][0]["row"] = "gleam_run_warm_image_disabled"
        with self.assertRaisesRegex(ReportError, "wall_repetitions|AB/BA"):
            decode_report(encode_report(report))

        report = add_wall_observations(
            self.report(), paired_observations(), ["gleam_run_warm"]
        )
        report["provenance"]["subject"]["wall_pair_schedule"] = "all A then B"
        with self.assertRaisesRegex(ReportError, "subject provenance"):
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
        report = add_full_evidence(self.report(), perf, perf, resources, resources)
        self.assertEqual(report["full_evidence"]["enabled"]["resources"]["max_rss_kb"], 99.0)


if __name__ == "__main__":
    unittest.main()
