#!/usr/bin/env python3
"""Canned tests for native_cost_calibration.py; no live perf access required."""

from __future__ import annotations

import copy
import importlib.util
import json
import subprocess
import unittest
from pathlib import Path
from unittest import mock


SCRIPT = Path(__file__).with_name("native_cost_calibration.py")
SPEC = importlib.util.spec_from_file_location("native_cost_calibration", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
calibration = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(calibration)


IDENTITY = '["stateless","sample","work",1,"sample::work","sample"]'
FINGERPRINT = "b" * 64
INVENTORY = "a" * 64


def census() -> dict:
    return {
        "schema_version": 1,
        "semantic_hash_basis": "dreamvm.native-costs.entry-semantics.v1",
        "semantic_inventory_sha256": INVENTORY,
        "executable": {"sha256": "c" * 64, "size_bytes": 1234},
        "build": None,
        "entries": [
            {
                "identity": IDENTITY,
                "fingerprint_sha256": FINGERPRINT,
                "pole": "stateless",
                "authoring_surface": "dream-bif",
                "cost_origin": "default",
                "evaluated_shape": "constant",
                "evaluated_constant": 1,
                "schedule": "normal",
                "charge_owner": "descriptor",
                "capability": None,
                "disposition": "eligible-default-advisory",
                "arity": 1,
            }
        ],
    }


def sidecar() -> dict:
    return {
        "schema_version": 2,
        "semantic_inventory_sha256": INVENTORY,
        "cases": [
            {
                "id": f"case-{work_units}",
                "identity": IDENTITY,
                "fingerprint_sha256": FINGERPRINT,
                "execution_contract": "repeatable-side-effect-free",
                "axis": {"name": "items", "unit": "element"},
                "work_units": work_units,
                # ETF external term format: a proper one-element list containing nil.
                "args_etf_hex": "836c000000016a6a",
            }
            for work_units in (1, 10, 100)
        ],
    }


def fit(instructions: float) -> dict:
    return {
        "instructions_per_call": instructions,
        "fixed_instructions": 100.0,
        "r_squared": 1.0,
        "residual_sum_squares": 0.0,
        "relative_spread_by_iterations": {"1000": 0.0},
        "relative_slope_spread": 0.0,
    }


def explicit_census() -> dict:
    result = census()
    entry = result["entries"][0]
    entry["cost_origin"] = "explicit"
    entry["disposition"] = "source-explicit-authoritative"
    return result


def measured(work_units: int) -> dict:
    body = 20.0 + 2.0 * work_units
    return {
        "id": f"case-{work_units}",
        "work_units": work_units,
        "args_etf_sha256": calibration.sha256_hex_bytes(
            bytes.fromhex("836c000000016a6a")
        ),
        "target": fit(body + 5.0),
        "control": fit(5.0),
        "body_instructions_per_call": body,
        "outcome_etf_sha256": "e" * 64,
        "raw_runs": [],
    }


def host_provenance() -> dict:
    return {
        "platform": {"system": "Linux", "kernel_release": "test", "machine": "x86_64"},
        "cpu": {"available": True, "model": "Test CPU"},
        "process_affinity": {"available": True, "cpus": [0], "display": "0"},
        "perf": {"available": True, "version": "test"},
        "rustc": {"available": False, "diagnostic": "test fixture"},
    }


class PerfCsvTests(unittest.TestCase):
    def test_parses_complete_perf_csv(self) -> None:
        result = calibration.parse_perf_stat(
            "\n".join(
                (
                    "1000,,instructions:u,1000000,100.00,,0.50,insn per cycle",
                    "2000,,cycles:u,1000000,100.00%,,2.00,GHz",
                    "10.5,msec,task-clock:u,1000000,100.00,",
                )
            )
        )
        self.assertEqual(
            result, {"instructions": 1000.0, "cycles": 2000.0, "task-clock": 10.5}
        )

    def test_sums_hybrid_pmu_rows(self) -> None:
        result = calibration.parse_perf_stat(
            "\n".join(
                (
                    "600,,cpu_core/instructions/u,1000000,100.00,",
                    "400,,cpu_atom/instructions/u,1000000,100.00,",
                    "<not counted>,,cpu_lowpower/instructions/u,0,0.00,,",
                    "1200,,cpu_core/cycles/u,1000000,100.00,",
                    "800,,cpu_atom/cycles/u,1000000,100.00,",
                    "<not counted>,,cpu_lowpower/cycles/u,0,0.00,,",
                    "8,msec,task-clock:u,1000000,100.00,",
                )
            )
        )
        self.assertEqual(result["instructions"], 1000.0)
        self.assertEqual(result["cycles"], 2000.0)

    def test_rejects_incomplete_unavailable_and_multiplexed_counters(self) -> None:
        with self.assertRaisesRegex(calibration.CalibrationError, "missing events"):
            calibration.parse_perf_stat("1000,,instructions:u,1000000,100.00,")
        with self.assertRaisesRegex(calibration.CalibrationError, "did not count"):
            calibration.parse_perf_stat(
                "\n".join(
                    (
                        "<not counted>,,instructions:u,1000000,100.00,",
                        "2000,,cycles:u,1000000,100.00,",
                        "10,msec,task-clock:u,1000000,100.00,",
                    )
                )
            )
        with self.assertRaisesRegex(calibration.CalibrationError, "multiplexed"):
            calibration.parse_perf_stat(
                "\n".join(
                    (
                        "1000,,instructions:u,1000000,80.00%,,0.50,insn per cycle",
                        "2000,,cycles:u,1000000,100.00,",
                        "10,msec,task-clock:u,1000000,100.00,",
                    )
                )
            )


class EvidenceTests(unittest.TestCase):
    def test_counter_slope_is_stable_and_rejects_noise(self) -> None:
        samples = {
            iterations: [
                {
                    "instructions": 500.0 + 7.0 * iterations + offset,
                    "cycles": 1.0,
                    "task-clock": 1.0,
                }
                for offset in (-1.0, 0.0, 1.0)
            ]
            for iterations in (100, 200, 400)
        }
        result = calibration.counter_slope(samples, 0.02)
        self.assertAlmostEqual(result["instructions_per_call"], 7.0)
        self.assertAlmostEqual(result["relative_slope_spread"], 0.0)

        noisy = copy.deepcopy(samples)
        noisy[400][2]["instructions"] += 1000.0
        with self.assertRaisesRegex(calibration.CalibrationError, "noisy"):
            calibration.counter_slope(noisy, 0.02)

    def test_classifies_flat_growing_and_indeterminate_work(self) -> None:
        self.assertEqual(
            calibration.classify_work([(1, 100.0), (10, 104.0), (100, 98.0)])["classification"],
            "flat",
        )
        self.assertEqual(
            calibration.classify_work([(1, 12.0), (10, 30.0), (100, 210.0)])[
                "classification"
            ],
            "growing",
        )
        self.assertEqual(
            calibration.classify_work([(1, 10.0), (10, 100.0), (100, 20.0)])[
                "classification"
            ],
            "indeterminate",
        )

    def test_sidecar_binding_and_observation_are_fail_closed(self) -> None:
        checked = calibration.validate_census_and_sidecar(census(), sidecar())
        self.assertEqual(len(checked), 3)

        checked = calibration.validate_census_and_sidecar(explicit_census(), sidecar())
        self.assertEqual(len(checked), 3)

        stale = sidecar()
        stale["semantic_inventory_sha256"] = "f" * 64
        with self.assertRaisesRegex(calibration.CalibrationError, "stale"):
            calibration.validate_census_and_sidecar(census(), stale)

        missing_contract = sidecar()
        del missing_contract["cases"][0]["execution_contract"]
        with self.assertRaisesRegex(calibration.CalibrationError, "execution_contract"):
            calibration.validate_census_and_sidecar(explicit_census(), missing_contract)

        ineligible = explicit_census()
        ineligible["entries"][0]["evaluated_shape"] = "dynamic-callback"
        ineligible["entries"][0]["evaluated_constant"] = None
        with self.assertRaisesRegex(calibration.CalibrationError, "not observable"):
            calibration.validate_census_and_sidecar(ineligible, sidecar())

        mismatched_policy = explicit_census()
        mismatched_policy["entries"][0]["disposition"] = "eligible-default-advisory"
        with self.assertRaisesRegex(calibration.CalibrationError, "not observable"):
            calibration.validate_census_and_sidecar(mismatched_policy, sidecar())

        for field, value in (
            ("pole", "process"),
            ("authoring_surface", "rustler"),
            ("schedule", "dirty-cpu"),
            ("charge_owner", "descriptor-and-continuation"),
            ("capability", "network"),
        ):
            ineligible = explicit_census()
            ineligible["entries"][0][field] = value
            with self.assertRaisesRegex(calibration.CalibrationError, "not observable"):
                calibration.validate_census_and_sidecar(ineligible, sidecar())

    def test_evidence_is_canonical_and_never_recommends_a_cost(self) -> None:
        packet = calibration.build_evidence(
            census(),
            sidecar(),
            [measured(work_units) for work_units in (1, 10, 100)],
            verified_executable_sha256="c" * 64,
            host_provenance=host_provenance(),
            base_iterations=1000,
            rounds=3,
            noise_threshold=0.02,
        )
        self.assertEqual(packet["schema_version"], 2)
        self.assertEqual(
            packet["evidence_basis"],
            "dreamvm.native-costs.advisory-work-evidence.v2",
        )
        self.assertEqual(packet["entries"][0]["classification"], "growing")
        self.assertEqual(
            packet["entries"][0]["policy_disposition"],
            "eligible-default-advisory",
        )
        self.assertEqual(
            packet["entries"][0]["observation_disposition"],
            "advisory-physical-work-only",
        )
        self.assertIsNone(packet["entries"][0]["recommended_descriptor_cost"])
        self.assertEqual(
            packet["entries"][0]["recommendation_status"],
            "no-policy-recommendation",
        )
        digest = packet.pop("evidence_sha256")
        self.assertEqual(digest, calibration.sha256_json(packet))

        explicit_packet = calibration.build_evidence(
            explicit_census(),
            sidecar(),
            [measured(work_units) for work_units in (1, 10, 100)],
            verified_executable_sha256="c" * 64,
            host_provenance=host_provenance(),
            base_iterations=1000,
            rounds=3,
            noise_threshold=0.02,
        )
        self.assertEqual(
            explicit_packet["entries"][0]["policy_disposition"],
            "source-explicit-authoritative",
        )
        self.assertIsNone(
            explicit_packet["entries"][0]["recommended_descriptor_cost"]
        )

        changed = [measured(work_units) for work_units in (1, 10, 100)]
        changed[0]["work_units"] = 2
        with self.assertRaisesRegex(calibration.CalibrationError, "changed work_units"):
            calibration.build_evidence(
                census(),
                sidecar(),
                changed,
                verified_executable_sha256="c" * 64,
                host_provenance=host_provenance(),
                base_iterations=1000,
                rounds=3,
                noise_threshold=0.02,
            )

    def test_host_and_tool_provenance_is_normalized(self) -> None:
        def completed(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
            if command == ["perf-test", "--version"]:
                return subprocess.CompletedProcess(command, 0, "perf version 7.1.3-1\n", "")
            if command == ["rustc-test", "-vV"]:
                return subprocess.CompletedProcess(
                    command,
                    0,
                    "\n".join(
                        (
                            "rustc 1.88.0 (test 2026-06-23)",
                            "binary: rustc",
                            "commit-hash: 0123456789abcdef",
                            "commit-date: 2026-06-23",
                            "host: x86_64-unknown-linux-gnu",
                            "release: 1.88.0",
                            "LLVM version: 20.1.7",
                        )
                    ),
                    "",
                )
            raise AssertionError(command)

        with (
            mock.patch.object(calibration.subprocess, "run", side_effect=completed),
            mock.patch.object(calibration.platform, "system", return_value="Linux"),
            mock.patch.object(calibration.platform, "release", return_value="6.15-test"),
            mock.patch.object(calibration.platform, "machine", return_value="x86_64"),
        ):
            result = calibration.collect_host_provenance(
                "perf-test",
                "rustc-test",
                cpuinfo_text="model name : Example CPU 9000\n",
                affinity={0, 1, 3, 4, 5},
            )

        self.assertEqual(result["perf"]["version"], "7.1.3-1")
        self.assertEqual(result["rustc"]["llvm_version"], "20.1.7")
        self.assertEqual(result["cpu"]["model"], "Example CPU 9000")
        self.assertEqual(result["process_affinity"]["display"], "0-1,3-5")
        self.assertEqual(result["platform"]["kernel_release"], "6.15-test")
        self.assertNotIn("path", calibration.canonical_json(result))

        built = census()
        built["build"] = {
            "runtime_profile": "otp",
            "rust_target": "x86_64-unknown-linux-gnu",
            "manifest_sha256": "1" * 64,
            "lockfile_sha256": "2" * 64,
            "otp_archive_sha256": "3" * 64,
            "elixir_archive_sha256": None,
        }
        normalized = calibration.census_build_provenance(built)
        self.assertEqual(normalized["runtime_profile"], "otp")
        self.assertEqual(normalized["rust_target"], "x86_64-unknown-linux-gnu")

    def test_collect_rejects_executable_drift_after_measurement(self) -> None:
        census_result = subprocess.CompletedProcess(
            ["dreamvm", "inspect", "native-costs", "--json"],
            0,
            json.dumps(census()),
            "",
        )
        with (
            mock.patch.object(calibration.subprocess, "run", return_value=census_result),
            mock.patch.object(
                calibration, "sha256_file", side_effect=["c" * 64, "f" * 64]
            ) as digest,
            mock.patch.object(
                calibration, "collect_host_provenance", return_value=host_provenance()
            ),
            mock.patch.object(calibration, "measure_case", return_value={}),
        ):
            with self.assertRaisesRegex(calibration.CalibrationError, "changed after measurement"):
                calibration.collect(
                    Path("/tmp/dreamvm-test-fixture"),
                    sidecar(),
                    perf="perf-test",
                    base_iterations=100,
                    rounds=3,
                    noise_threshold=0.02,
                )
        self.assertEqual(digest.call_count, 2)


if __name__ == "__main__":
    unittest.main()
