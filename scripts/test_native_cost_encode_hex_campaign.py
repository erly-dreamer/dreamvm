#!/usr/bin/env python3
"""Canned tests for the binary:encode_hex/1 campaign preparer."""

from __future__ import annotations

import copy
import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("native_cost_encode_hex_campaign.py")
SPEC = importlib.util.spec_from_file_location("native_cost_encode_hex_campaign", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
CAMPAIGN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAMPAIGN)


INVENTORY = "a" * 64
FINGERPRINT = "b" * 64
IDENTITY = (
    '["stateless","binary","encode_hex",1,"dreamvm-bif-erlang",'
    '"dreamvm_bif_erlang::binary_mod"]'
)


def census() -> dict:
    return {
        "schema_version": 1,
        "semantic_inventory_sha256": INVENTORY,
        "entries": [
            {
                **CAMPAIGN.EXPECTED_ENTRY,
                "identity": IDENTITY,
                "fingerprint_sha256": FINGERPRINT,
            }
        ],
    }


class EncodeHexCampaignTest(unittest.TestCase):
    def test_builds_the_exact_reviewed_size_sweep(self) -> None:
        sidecar = CAMPAIGN.build_sidecar(census())

        self.assertEqual(sidecar["semantic_inventory_sha256"], INVENTORY)
        self.assertEqual(
            [case["work_units"] for case in sidecar["cases"]],
            list(CAMPAIGN.CASE_SIZES),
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
            {("input bytes", "byte")},
        )

    def test_etf_is_one_proper_list_containing_the_exact_binary(self) -> None:
        for size in CAMPAIGN.CASE_SIZES:
            with self.subTest(size=size):
                encoded = CAMPAIGN.args_etf(size)
                self.assertEqual(encoded[:7], b"\x83\x6c\x00\x00\x00\x01\x6d")
                self.assertEqual(int.from_bytes(encoded[7:11], "big"), size)
                self.assertEqual(encoded[11:-1], CAMPAIGN.binary_payload(size))
                self.assertEqual(encoded[-1:], b"\x6a")

    def test_selection_fails_closed_on_policy_or_identity_drift(self) -> None:
        for field, value in (
            ("arity", 2),
            ("cost_origin", "default"),
            ("disposition", "eligible-default-advisory"),
            ("schedule", "dirty-cpu"),
            ("charge_owner", "body"),
        ):
            changed = census()
            changed["entries"][0][field] = value
            with self.subTest(field=field):
                with self.assertRaisesRegex(
                    CAMPAIGN.calibration.CalibrationError, "exactly one"
                ):
                    CAMPAIGN.build_sidecar(changed)

        duplicate = census()
        duplicate["entries"].append(copy.deepcopy(duplicate["entries"][0]))
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "exactly one"
        ):
            CAMPAIGN.build_sidecar(duplicate)

    def test_rejects_missing_inventory_and_fingerprint(self) -> None:
        missing_inventory = census()
        missing_inventory["semantic_inventory_sha256"] = None
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "inventory fingerprint"
        ):
            CAMPAIGN.build_sidecar(missing_inventory)

        missing_fingerprint = census()
        missing_fingerprint["entries"][0]["fingerprint_sha256"] = ""
        with self.assertRaisesRegex(
            CAMPAIGN.calibration.CalibrationError, "omitted fingerprint"
        ):
            CAMPAIGN.build_sidecar(missing_fingerprint)


if __name__ == "__main__":
    unittest.main()
