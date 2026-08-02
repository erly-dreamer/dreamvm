#!/usr/bin/env python3
"""Prepare the checked sidecar for binary:encode_hex/1 observations.

This command does not measure work or recommend a reduction policy. It binds a
fixed, reviewed byte-size sweep to one executable census for the advisory
native-cost collector.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any


SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import native_cost_calibration as calibration


CASE_SIZES = (0, 64, 1024, 16384)
EXPECTED_ENTRY = {
    "pole": "stateless",
    "module": "binary",
    "function": "encode_hex",
    "arity": 1,
    "native_impl": "dreamvm-bif-erlang",
    "origin": "dreamvm_bif_erlang::binary_mod",
    "authoring_surface": "dream-bif",
    "cost_origin": "explicit",
    "evaluated_shape": "constant",
    "evaluated_constant": 1,
    "schedule": "normal",
    "charge_owner": "descriptor",
    "capability": None,
    "disposition": "source-explicit-authoritative",
}


def binary_payload(size: int) -> bytes:
    """Return deterministic nonzero bytes for one reviewed input size."""

    if size < 0:
        raise ValueError("binary size cannot be negative")
    return bytes((0xA5 + 17 * index) & 0xFF for index in range(size))


def args_etf(size: int) -> bytes:
    """Encode one proper argument list containing one canonical binary."""

    payload = binary_payload(size)
    return (
        b"\x83\x6c\x00\x00\x00\x01\x6d"
        + len(payload).to_bytes(4, "big")
        + payload
        + b"\x6a"
    )


def select_entry(census: dict[str, Any]) -> dict[str, Any]:
    entries = census.get("entries")
    if census.get("schema_version") != 1 or not isinstance(entries, list):
        raise calibration.CalibrationError(
            "native-cost census must use schema version 1"
        )
    matches = [
        entry
        for entry in entries
        if isinstance(entry, dict)
        and all(entry.get(field) == value for field, value in EXPECTED_ENTRY.items())
    ]
    if len(matches) != 1:
        raise calibration.CalibrationError(
            "census must contain exactly one authoritative "
            "binary:encode_hex/1 stateless entry"
        )
    entry = matches[0]
    if not calibration.is_observable_entry(entry):
        raise calibration.CalibrationError(
            "binary:encode_hex/1 is not eligible for advisory observation"
        )
    for field in ("identity", "fingerprint_sha256"):
        value = entry.get(field)
        if not isinstance(value, str) or not value:
            raise calibration.CalibrationError(
                f"binary:encode_hex/1 census row omitted {field}"
            )
    return entry


def build_sidecar(census: dict[str, Any]) -> dict[str, Any]:
    inventory = census.get("semantic_inventory_sha256")
    if not isinstance(inventory, str) or len(inventory) != 64:
        raise calibration.CalibrationError(
            "native-cost census has no semantic inventory fingerprint"
        )
    entry = select_entry(census)
    sidecar = {
        "schema_version": calibration.SIDECAR_SCHEMA_VERSION,
        "semantic_inventory_sha256": inventory,
        "cases": [
            {
                "id": f"binary-{size}-bytes",
                "identity": entry["identity"],
                "fingerprint_sha256": entry["fingerprint_sha256"],
                "execution_contract": calibration.EXECUTION_CONTRACT,
                "axis": {"name": "input bytes", "unit": "byte"},
                "work_units": size,
                "args_etf_hex": args_etf(size).hex(),
            }
            for size in CASE_SIZES
        ],
    }
    calibration.validate_census_and_sidecar(census, sidecar)
    return sidecar


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--census", required=True, type=Path)
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        census = json.loads(args.census.read_text(encoding="utf-8"))
        print(calibration.canonical_json(build_sidecar(census)))
        return 0
    except (OSError, json.JSONDecodeError, calibration.CalibrationError) as error:
        print(f"{Path(__file__).name}: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
