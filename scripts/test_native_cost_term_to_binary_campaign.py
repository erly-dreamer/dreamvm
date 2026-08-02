#!/usr/bin/env python3
"""Canned tests for the erlang:term_to_binary/1 campaign tooling."""

from __future__ import annotations

import copy
import importlib.util
import math
import unittest
from pathlib import Path
from unittest import mock


SCRIPT = Path(__file__).with_name("native_cost_term_to_binary_campaign.py")
SPEC = importlib.util.spec_from_file_location("native_cost_term_to_binary_campaign", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
CAMPAIGN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAMPAIGN)


INVENTORY = "a" * 64
FINGERPRINT = "b" * 64
EXECUTABLE = "c" * 64
IDENTITY = (
    '["stateless","erlang","term_to_binary",1,"dreamvm-bif-erlang",'
    '"dreamvm_bif_erlang::term_to_binary"]'
)


def oracle() -> dict:
    return CAMPAIGN.load_oracle(CAMPAIGN.ORACLE_PATH)


def census() -> dict:
    return {
        "schema_version": 1,
        "semantic_hash_basis": "dreamvm.native-costs.entry-semantics.v1",
        "semantic_inventory_sha256": INVENTORY,
        "executable": {"sha256": EXECUTABLE, "size_bytes": 1234},
        "build": None,
        "entries": [
            {
                **CAMPAIGN.EXPECTED_ENTRY,
                "identity": IDENTITY,
                "fingerprint_sha256": FINGERPRINT,
            }
        ],
    }


def fit(instructions: float) -> dict:
    return {
        "instructions_per_call": instructions,
        "fixed_instructions": 1_000_000.0,
        "r_squared": 1.0,
        "residual_sum_squares": 0.0,
        "relative_spread_by_iterations": {
            str(iterations): 0.0 for iterations in CAMPAIGN.ITERATION_COUNTS
        },
        "relative_slope_spread": 0.0,
    }


def raw_runs(outcome: str, target_slope: float, control_slope: float) -> list[dict]:
    return [
        {
            "round": round_index,
            "iterations": iterations,
            "mode": mode,
            "counters": {
                "instructions": 1_000_000.0
                + (target_slope if mode == "target" else control_slope)
                * iterations,
                "cycles": float(500_000 + iterations),
                "task-clock": 10.0,
            },
            "outcome_etf_sha256": (
                outcome if mode == "target" else CAMPAIGN.CONTROL_OUTCOME_ETF_SHA256
            ),
        }
        for round_index in range(CAMPAIGN.ROUNDS)
        for iterations in CAMPAIGN.ITERATION_COUNTS
        for mode in ("target", "control")
    ]


def measured(case: dict) -> dict:
    body = 600.0 + 20.0 * case["work_units"]
    return {
        "id": case["id"],
        "work_units": case["work_units"],
        "args_etf_sha256": case["args_etf_sha256"],
        "target": fit(body + 90.0),
        "control": fit(90.0),
        "body_instructions_per_call": body,
        "outcome_etf_sha256": case["outcome_etf_sha256"],
        "raw_runs": raw_runs(case["outcome_etf_sha256"], body + 90.0, 90.0),
    }


def host_provenance() -> dict:
    return {
        "platform": {"system": "Linux", "kernel_release": "test", "machine": "x86_64"},
        "cpu": {"available": True, "model": "Test CPU"},
        "process_affinity": {"available": True, "cpus": [0], "display": "0"},
        "perf": {"available": True, "version": "test"},
        "rustc": {"available": False, "diagnostic": "test fixture"},
    }


def evidence() -> tuple[dict, dict, dict]:
    current_census = census()
    current_oracle = oracle()
    sidecar = CAMPAIGN.build_sidecar(current_census, current_oracle)
    packet = CAMPAIGN.calibration.build_evidence(
        current_census,
        sidecar,
        [measured(case) for case in current_oracle["cases"]],
        verified_executable_sha256=EXECUTABLE,
        host_provenance=host_provenance(),
        base_iterations=CAMPAIGN.BASE_ITERATIONS,
        rounds=CAMPAIGN.ROUNDS,
        noise_threshold=CAMPAIGN.NOISE_THRESHOLD,
    )
    return current_census, sidecar, packet


def rehash(packet: dict) -> None:
    packet.pop("evidence_sha256", None)
    packet["evidence_sha256"] = CAMPAIGN.calibration.sha256_json(packet)


class TermToBinaryCampaignTest(unittest.TestCase):
    def test_oracle_pins_the_canonical_reviewed_terms(self) -> None:
        current = oracle()

        self.assertEqual(
            [case["work_units"] for case in current["cases"]],
            list(CAMPAIGN.CASE_CELLS),
        )
        for case in current["cases"]:
            cells = case["work_units"]
            with self.subTest(cells=cells):
                args = CAMPAIGN.args_etf(cells)
                self.assertEqual(args[:6], b"\x83\x6c\x00\x00\x00\x01")
                self.assertEqual(args[-1:], b"\x6a")
                self.assertEqual(case, CAMPAIGN.expected_oracle_case(cells))

    def test_builds_the_exact_census_bound_sidecar(self) -> None:
        sidecar = CAMPAIGN.build_sidecar(census(), oracle())

        self.assertEqual(sidecar["semantic_inventory_sha256"], INVENTORY)
        self.assertEqual(
            [case["work_units"] for case in sidecar["cases"]],
            list(CAMPAIGN.CASE_CELLS),
        )
        self.assertEqual(
            {case["identity"] for case in sidecar["cases"]}, {IDENTITY}
        )
        self.assertEqual(
            {case["fingerprint_sha256"] for case in sidecar["cases"]},
            {FINGERPRINT},
        )
        self.assertEqual(
            {case["execution_contract"] for case in sidecar["cases"]},
            {"repeatable-side-effect-free"},
        )
        self.assertEqual(
            {tuple(case["axis"].values()) for case in sidecar["cases"]},
            {("proper-list cells", "cell")},
        )

    def test_selection_fails_closed_on_policy_or_identity_drift(self) -> None:
        for field, value in (
            ("arity", 2),
            ("declared_cost", "2"),
            ("cost_origin", "default"),
            ("disposition", "eligible-default-advisory"),
            ("schedule", "dirty-cpu"),
            ("charge_owner", "body"),
            ("capability", "filesystem"),
        ):
            changed = census()
            changed["entries"][0][field] = value
            with self.subTest(field=field):
                with self.assertRaisesRegex(
                    CAMPAIGN.calibration.CalibrationError, "exactly one"
                ):
                    CAMPAIGN.build_sidecar(changed, oracle())

        duplicate = census()
        duplicate["entries"].append(copy.deepcopy(duplicate["entries"][0]))
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "exactly one"
        ):
            CAMPAIGN.build_sidecar(duplicate, oracle())

    def test_rejects_missing_inventory_and_fingerprint(self) -> None:
        missing_inventory = census()
        missing_inventory["semantic_inventory_sha256"] = None
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "inventory fingerprint"
        ):
            CAMPAIGN.build_sidecar(missing_inventory, oracle())

        missing_fingerprint = census()
        missing_fingerprint["entries"][0]["fingerprint_sha256"] = ""
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "omitted fingerprint"
        ):
            CAMPAIGN.build_sidecar(missing_fingerprint, oracle())

    def test_otp_output_must_match_release_and_every_hash(self) -> None:
        current = oracle()
        output = [f"otp_version\t{CAMPAIGN.OTP_RELEASE}"]
        output.extend(
            "\t".join(
                (
                    "case",
                    str(case["work_units"]),
                    case["raw_result_sha256"].upper(),
                    case["outcome_etf_sha256"].upper(),
                )
            )
            for case in current["cases"]
        )
        result = CAMPAIGN.parse_otp_output("\n".join(output), current)
        self.assertEqual(result["status"], "oracle-matches")

        output[0] = "otp_version\t29.0.0"
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "requires OTP"
        ):
            CAMPAIGN.parse_otp_output("\n".join(output), current)

    @mock.patch.object(CAMPAIGN.subprocess, "run")
    def test_verify_otp_invokes_one_bounded_probe(self, run: mock.Mock) -> None:
        current = oracle()
        lines = [f"otp_version\t{CAMPAIGN.OTP_RELEASE}"] + [
            f"case\t{case['work_units']}\t{case['raw_result_sha256']}\t"
            f"{case['outcome_etf_sha256']}"
            for case in current["cases"]
        ]
        run.return_value = mock.Mock(returncode=0, stdout="\n".join(lines), stderr="")

        result = CAMPAIGN.verify_otp_oracle(current, "/pinned/erl")

        self.assertEqual(result["case_count"], len(CAMPAIGN.CASE_CELLS))
        command = run.call_args.args[0]
        self.assertEqual(command[:3], ["/pinned/erl", "-noshell", "-eval"])
        self.assertEqual(run.call_args.kwargs["timeout"], 60)

    def test_verifies_exact_observational_evidence_and_affine_gates(self) -> None:
        current_census, sidecar, packet = evidence()

        result = CAMPAIGN.verify_evidence(
            current_census, sidecar, packet, oracle()
        )

        self.assertEqual(result["status"], "accepted-observational")
        self.assertEqual(result["policy_disposition"], "source-explicit-authoritative")
        self.assertEqual(
            result["observation_disposition"], "advisory-physical-work-only"
        )
        self.assertEqual(result["recommendation_status"], "no-policy-recommendation")
        self.assertIsNone(result["recommended_descriptor_cost"])
        self.assertGreaterEqual(
            result["full_fit"]["r_squared"], CAMPAIGN.AFFINE_MIN_R_SQUARED
        )
        self.assertGreaterEqual(
            result["sensitivity_fit"]["r_squared"], CAMPAIGN.AFFINE_MIN_R_SQUARED
        )

    def test_verifier_rejects_policy_method_or_semantic_drift(self) -> None:
        for mutate, error in (
            (
                lambda packet: packet["entries"][0].__setitem__(
                    "recommended_descriptor_cost", 20
                ),
                "classification or source policy",
            ),
            (
                lambda packet: packet["method"].__setitem__("base_iterations", 1000),
                "method drifted",
            ),
            (
                lambda packet: packet["host"]["process_affinity"].__setitem__(
                    "cpus", [0, 1]
                ),
                "CPU 0",
            ),
            (
                lambda packet: packet["entries"][0]["cases"][0].__setitem__(
                    "outcome_etf_sha256", "d" * 64
                ),
                "OTP oracle",
            ),
            (
                lambda packet: packet["entries"][0]["cases"][0]["target"].__setitem__(
                    "relative_slope_spread", 0.021
                ),
                "instruction noise",
            ),
        ):
            current_census, sidecar, packet = evidence()
            mutate(packet)
            rehash(packet)
            with self.subTest(error=error):
                with self.assertRaisesRegex(CAMPAIGN.calibration.CalibrationError, error):
                    CAMPAIGN.verify_evidence(
                        current_census, sidecar, packet, oracle()
                    )

    def test_verifier_rejects_a_small_range_affine_failure(self) -> None:
        current_census, sidecar, packet = evidence()
        results = packet["entries"][0]["cases"]
        changed = results[2]
        changed["body_instructions_per_call"] = 10_000.0
        changed["target"]["instructions_per_call"] = 10_090.0
        for run in changed["raw_runs"]:
            if run["mode"] == "target":
                run["counters"]["instructions"] = (
                    1_000_000.0 + 10_090.0 * run["iterations"]
                )
        points = [
            (case["work_units"], case["body_instructions_per_call"])
            for case in results
        ]
        full = CAMPAIGN.calibration.linear_fit(points)
        stored = packet["entries"][0]["fit"]
        stored["fixed_body_instructions"] = full["intercept"]
        stored["instructions_per_work_unit"] = full["slope"]
        stored["r_squared"] = full["r_squared"]
        stored["residual_sum_squares"] = full["residual_sum_squares"]
        rehash(packet)

        self.assertTrue(math.isfinite(full["r_squared"]))
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "sensitivity fit"
        ):
            CAMPAIGN.verify_evidence(current_census, sidecar, packet, oracle())


if __name__ == "__main__":
    unittest.main()
