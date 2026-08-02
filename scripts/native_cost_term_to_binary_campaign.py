#!/usr/bin/env python3
"""Prepare and verify the erlang:term_to_binary/1 observation campaign.

This command does not measure work or recommend a reduction policy. It binds a
fixed proper-list sweep to one executable census, verifies its canonical OTP
oracle, and checks a completed advisory evidence packet.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import subprocess
import sys
from pathlib import Path
from typing import Any


SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import native_cost_calibration as calibration


ORACLE_PATH = SCRIPT_DIR / "fixtures" / "native-cost-term-to-binary-oracle.json"
ORACLE_BASIS = "dreamvm.native-costs.term-to-binary-oracle.v1"
OTP_RELEASE = "29.0.1"
CASE_CELLS = (0, 64, 256, 1024, 4000)
BASE_ITERATIONS = 10_000
ITERATION_COUNTS = (10_000, 20_000, 40_000)
ROUNDS = 5
NOISE_THRESHOLD = 0.02
AFFINE_MIN_R_SQUARED = 0.99
CONTROL_OUTCOME_ETF_SHA256 = hashlib.sha256(b"\x83\x6a").hexdigest()

EXPECTED_ENTRY = {
    "pole": "stateless",
    "module": "erlang",
    "function": "term_to_binary",
    "arity": 1,
    "native_impl": "dreamvm-bif-erlang",
    "origin": "dreamvm_bif_erlang::term_to_binary",
    "authoring_surface": "dream-bif",
    "declared_cost_kind": "literal",
    "declared_cost": "1",
    "cost_origin": "explicit",
    "evaluated_shape": "constant",
    "evaluated_constant": 1,
    "schedule": "normal",
    "charge_owner": "descriptor",
    "capability": None,
    "disposition": "source-explicit-authoritative",
}


def sha256(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def list_payload(cells: int) -> bytes:
    """Return canonical ETF for lists:duplicate(cells, 256), without version."""

    if cells < 0:
        raise ValueError("proper-list cell count cannot be negative")
    if cells == 0:
        return b"\x6a"
    return (
        b"\x6c"
        + cells.to_bytes(4, "big")
        + b"\x62\x00\x00\x01\x00" * cells
        + b"\x6a"
    )


def args_etf(cells: int) -> bytes:
    """Encode one proper argument list containing the reviewed list term."""

    return b"\x83\x6c\x00\x00\x00\x01" + list_payload(cells) + b"\x6a"


def raw_result(cells: int) -> bytes:
    """Return the exact binary produced by term_to_binary(Term)."""

    return b"\x83" + list_payload(cells)


def outcome_etf(cells: int) -> bytes:
    """Encode the binary result as the subject report hashes it."""

    result = raw_result(cells)
    return b"\x83\x6d" + len(result).to_bytes(4, "big") + result


def expected_oracle_case(cells: int) -> dict[str, Any]:
    return {
        "id": f"list-{cells}-cells",
        "work_units": cells,
        "args_etf_sha256": sha256(args_etf(cells)),
        "raw_result_size_bytes": len(raw_result(cells)),
        "raw_result_sha256": sha256(raw_result(cells)),
        "outcome_etf_sha256": sha256(outcome_etf(cells)),
    }


def load_json(path: Path) -> dict[str, Any]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise calibration.CalibrationError(f"cannot read {path}: {error}") from error
    if not isinstance(value, dict):
        raise calibration.CalibrationError(f"{path} must contain one JSON object")
    return value


def load_oracle(path: Path) -> dict[str, Any]:
    oracle = load_json(path)
    expected_header = {
        "schema_version": 1,
        "basis": ORACLE_BASIS,
    }
    if any(oracle.get(field) != value for field, value in expected_header.items()):
        raise calibration.CalibrationError("term-to-binary oracle schema or basis drifted")
    otp = oracle.get("otp")
    if not isinstance(otp, dict) or otp.get("release") != OTP_RELEASE:
        raise calibration.CalibrationError(
            f"term-to-binary oracle must be pinned to OTP {OTP_RELEASE}"
        )
    subject = oracle.get("subject")
    expected_subject = {
        "module": "erlang",
        "function": "term_to_binary",
        "arity": 1,
        "term_erlang": "lists:duplicate(N, 256)",
        "work_axis": {"name": "proper-list cells", "unit": "cell"},
    }
    if subject != expected_subject:
        raise calibration.CalibrationError("term-to-binary oracle subject drifted")
    cases = oracle.get("cases")
    expected_cases = [expected_oracle_case(cells) for cells in CASE_CELLS]
    if cases != expected_cases:
        raise calibration.CalibrationError(
            "term-to-binary oracle does not match the canonical reviewed cases"
        )
    return oracle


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
            "erlang:term_to_binary/1 stateless entry"
        )
    entry = matches[0]
    if not calibration.is_observable_entry(entry):
        raise calibration.CalibrationError(
            "erlang:term_to_binary/1 is not eligible for advisory observation"
        )
    for field in ("identity", "fingerprint_sha256"):
        value = entry.get(field)
        if not isinstance(value, str) or not value:
            raise calibration.CalibrationError(
                f"erlang:term_to_binary/1 census row omitted {field}"
            )
    return entry


def build_sidecar(census: dict[str, Any], oracle: dict[str, Any]) -> dict[str, Any]:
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
                "id": case["id"],
                "identity": entry["identity"],
                "fingerprint_sha256": entry["fingerprint_sha256"],
                "execution_contract": calibration.EXECUTION_CONTRACT,
                "axis": {"name": "proper-list cells", "unit": "cell"},
                "work_units": case["work_units"],
                "args_etf_hex": args_etf(case["work_units"]).hex(),
            }
            for case in oracle["cases"]
        ],
    }
    calibration.validate_census_and_sidecar(census, sidecar)
    return sidecar


def _require_sha256(value: Any, label: str) -> str:
    if not isinstance(value, str) or len(value) != 64 or any(
        character not in "0123456789abcdef" for character in value
    ):
        raise calibration.CalibrationError(f"{label} must be lowercase SHA-256")
    return value


def _verify_fit_noise(case_id: str, mode: str, fit: dict[str, Any]) -> None:
    spreads = fit.get("relative_spread_by_iterations")
    if not isinstance(spreads, dict) or set(spreads) != {
        str(value) for value in ITERATION_COUNTS
    }:
        raise calibration.CalibrationError(
            f"{case_id} {mode} fit has the wrong iteration levels"
        )
    values = [fit.get("relative_slope_spread"), *spreads.values()]
    if any(
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or value < 0
        or value > NOISE_THRESHOLD
        for value in values
    ):
        raise calibration.CalibrationError(
            f"{case_id} {mode} instruction noise exceeds {NOISE_THRESHOLD:.2%}"
        )


def _verify_raw_runs(
    case_id: str, result: dict[str, Any], expected_outcome: str
) -> dict[str, dict[str, Any]]:
    raw_runs = result.get("raw_runs")
    if not isinstance(raw_runs, list) or len(raw_runs) != 2 * ROUNDS * len(
        ITERATION_COUNTS
    ):
        raise calibration.CalibrationError(f"{case_id} has an incomplete raw run set")
    expected_keys = {
        (round_index, iterations, mode)
        for round_index in range(ROUNDS)
        for iterations in ITERATION_COUNTS
        for mode in ("target", "control")
    }
    actual_keys = {
        (run.get("round"), run.get("iterations"), run.get("mode"))
        for run in raw_runs
        if isinstance(run, dict)
    }
    if actual_keys != expected_keys:
        raise calibration.CalibrationError(f"{case_id} raw run matrix drifted")
    samples: dict[str, dict[int, list[dict[str, float]]]] = {
        mode: {iterations: [] for iterations in ITERATION_COUNTS}
        for mode in ("target", "control")
    }
    for run in raw_runs:
        mode = run["mode"]
        outcome = expected_outcome if mode == "target" else CONTROL_OUTCOME_ETF_SHA256
        if run.get("outcome_etf_sha256") != outcome:
            raise calibration.CalibrationError(f"{case_id} {mode} outcome changed")
        counters = run.get("counters")
        if not isinstance(counters, dict) or set(counters) != {
            "instructions",
            "cycles",
            "task-clock",
        }:
            raise calibration.CalibrationError(f"{case_id} counters are incomplete")
        if any(
            isinstance(value, bool)
            or not isinstance(value, (int, float))
            or not math.isfinite(value)
            or value <= 0
            for value in counters.values()
        ):
            raise calibration.CalibrationError(f"{case_id} counters must be positive")
        samples[mode][run["iterations"]].append(counters)
    return {
        mode: calibration.counter_slope(samples[mode], NOISE_THRESHOLD)
        for mode in ("target", "control")
    }


def _verify_stored_counter_fit(
    case_id: str,
    mode: str,
    stored: dict[str, Any],
    recomputed: dict[str, Any],
) -> None:
    for field in (
        "instructions_per_call",
        "fixed_instructions",
        "r_squared",
        "residual_sum_squares",
        "relative_slope_spread",
    ):
        value = stored.get(field)
        if (
            isinstance(value, bool)
            or not isinstance(value, (int, float))
            or not math.isclose(
                value, recomputed[field], rel_tol=1e-12, abs_tol=1e-9
            )
        ):
            raise calibration.CalibrationError(
                f"{case_id} {mode} stored instruction fit drifted"
            )
    stored_spreads = stored.get("relative_spread_by_iterations")
    recomputed_spreads = recomputed["relative_spread_by_iterations"]
    if not isinstance(stored_spreads, dict) or any(
        key not in stored_spreads
        or isinstance(stored_spreads[key], bool)
        or not isinstance(stored_spreads[key], (int, float))
        or not math.isclose(
            stored_spreads[key], value, rel_tol=1e-12, abs_tol=1e-9
        )
        for key, value in recomputed_spreads.items()
    ):
        raise calibration.CalibrationError(
            f"{case_id} {mode} stored instruction spread drifted"
        )


def verify_evidence(
    census: dict[str, Any],
    sidecar: dict[str, Any],
    evidence: dict[str, Any],
    oracle: dict[str, Any],
) -> dict[str, Any]:
    checked = calibration.validate_census_and_sidecar(census, sidecar)
    entry = select_entry(census)
    expected_ids = [case["id"] for case in oracle["cases"]]
    if [case["id"] for case in checked] != expected_ids:
        raise calibration.CalibrationError("sidecar cases do not match the pinned oracle")

    evidence_hash = _require_sha256(evidence.get("evidence_sha256"), "evidence digest")
    unhashed = dict(evidence)
    unhashed.pop("evidence_sha256", None)
    if calibration.sha256_json(unhashed) != evidence_hash:
        raise calibration.CalibrationError("evidence digest does not match its packet")
    if evidence.get("schema_version") != calibration.SCHEMA_VERSION:
        raise calibration.CalibrationError("evidence schema version drifted")
    if evidence.get("evidence_basis") != calibration.EVIDENCE_BASIS:
        raise calibration.CalibrationError("evidence basis drifted")
    if evidence.get("sidecar_sha256") != calibration.sha256_json(sidecar):
        raise calibration.CalibrationError("evidence does not bind the checked sidecar")

    census_evidence = evidence.get("census")
    if not isinstance(census_evidence, dict) or any(
        census_evidence.get(field) != census.get(field)
        for field in (
            "schema_version",
            "semantic_hash_basis",
            "semantic_inventory_sha256",
        )
    ):
        raise calibration.CalibrationError("evidence does not bind the checked census")
    subject = evidence.get("subject")
    executable = census.get("executable")
    if not isinstance(subject, dict) or not isinstance(executable, dict):
        raise calibration.CalibrationError("evidence has no executable binding")
    if (
        subject.get("executable_sha256") != executable.get("sha256")
        or subject.get("executable_size_bytes") != executable.get("size_bytes")
        or subject.get("verified_before_measurement") is not True
        or subject.get("verified_after_measurement") is not True
    ):
        raise calibration.CalibrationError("evidence executable binding drifted")

    expected_method = {
        "base_iterations": BASE_ITERATIONS,
        "iteration_multipliers": [1, 2, 4],
        "rounds": ROUNDS,
        "warmup_iterations": 64,
        "instruction_noise_threshold": NOISE_THRESHOLD,
        "primary_event": "instructions:u",
        "diagnostic_events": ["cycles:u", "task-clock:u"],
        "interleaved": True,
        "minimum_running_percent": 99.0,
    }
    method = evidence.get("method")
    if not isinstance(method, dict) or any(
        method.get(field) != value for field, value in expected_method.items()
    ):
        raise calibration.CalibrationError("evidence method drifted from the campaign")
    host = evidence.get("host")
    if not isinstance(host, dict):
        raise calibration.CalibrationError("evidence has no host provenance")
    affinity = host.get("process_affinity")
    if not isinstance(affinity, dict) or affinity.get("available") is not True:
        raise calibration.CalibrationError("evidence has no process-affinity provenance")
    if affinity.get("cpus") != [0] or affinity.get("display") != "0":
        raise calibration.CalibrationError("campaign evidence must be pinned to CPU 0")

    entries = evidence.get("entries")
    if not isinstance(entries, list) or len(entries) != 1:
        raise calibration.CalibrationError("evidence must contain exactly one entry")
    observed = entries[0]
    expected_entry_fields = {
        "identity": entry["identity"],
        "fingerprint_sha256": entry["fingerprint_sha256"],
        "policy_disposition": "source-explicit-authoritative",
        "observation_disposition": "advisory-physical-work-only",
        "execution_contract": calibration.EXECUTION_CONTRACT,
        "axis": {"name": "proper-list cells", "unit": "cell"},
        "classification": "growing",
        "recommendation_status": "no-policy-recommendation",
        "recommended_descriptor_cost": None,
    }
    if any(observed.get(field) != value for field, value in expected_entry_fields.items()):
        raise calibration.CalibrationError(
            "evidence changed the observation classification or source policy"
        )

    results = observed.get("cases")
    if (
        not isinstance(results, list)
        or not all(isinstance(case, dict) for case in results)
        or [case.get("id") for case in results] != expected_ids
    ):
        raise calibration.CalibrationError("evidence cases do not match the pinned oracle")
    oracle_by_id = {case["id"]: case for case in oracle["cases"]}
    sidecar_by_id = {case["id"]: case for case in sidecar["cases"]}
    points = []
    for result in results:
        case_id = result["id"]
        oracle_case = oracle_by_id[case_id]
        sidecar_case = sidecar_by_id[case_id]
        if result.get("work_units") != oracle_case["work_units"]:
            raise calibration.CalibrationError(f"{case_id} work units drifted")
        if result.get("args_etf_sha256") != sha256(
            bytes.fromhex(sidecar_case["args_etf_hex"])
        ):
            raise calibration.CalibrationError(f"{case_id} arguments drifted")
        if result.get("outcome_etf_sha256") != oracle_case["outcome_etf_sha256"]:
            raise calibration.CalibrationError(f"{case_id} disagrees with the OTP oracle")
        target = result.get("target")
        control = result.get("control")
        if not isinstance(target, dict) or not isinstance(control, dict):
            raise calibration.CalibrationError(f"{case_id} has no target/control fit")
        _verify_fit_noise(case_id, "target", target)
        _verify_fit_noise(case_id, "control", control)
        target_slope = target.get("instructions_per_call")
        control_slope = control.get("instructions_per_call")
        if any(
            isinstance(value, bool)
            or not isinstance(value, (int, float))
            or not math.isfinite(value)
            for value in (target_slope, control_slope)
        ):
            raise calibration.CalibrationError(f"{case_id} has an invalid call slope")
        body = result.get("body_instructions_per_call")
        if (
            isinstance(body, bool)
            or not isinstance(body, (int, float))
            or not math.isfinite(body)
            or body < 0
        ):
            raise calibration.CalibrationError(f"{case_id} has invalid body work")
        if not math.isclose(
            body,
            target_slope - control_slope,
            rel_tol=1e-12,
            abs_tol=1e-9,
        ):
            raise calibration.CalibrationError(f"{case_id} body subtraction drifted")
        recomputed = _verify_raw_runs(
            case_id, result, oracle_case["outcome_etf_sha256"]
        )
        _verify_stored_counter_fit(case_id, "target", target, recomputed["target"])
        _verify_stored_counter_fit(case_id, "control", control, recomputed["control"])
        points.append((oracle_case["work_units"], float(body)))

    full_fit = calibration.linear_fit(points)
    sensitivity_fit = calibration.linear_fit(points[:-1])
    stored_fit = observed.get("fit")
    if not isinstance(stored_fit, dict):
        raise calibration.CalibrationError("evidence has no growing fit")
    for stored, actual, label in (
        (stored_fit.get("fixed_body_instructions"), full_fit["intercept"], "intercept"),
        (stored_fit.get("instructions_per_work_unit"), full_fit["slope"], "slope"),
        (stored_fit.get("r_squared"), full_fit["r_squared"], "R squared"),
        (
            stored_fit.get("residual_sum_squares"),
            full_fit["residual_sum_squares"],
            "residual sum",
        ),
    ):
        if (
            isinstance(stored, bool)
            or not isinstance(stored, (int, float))
            or not math.isclose(stored, actual, rel_tol=1e-12, abs_tol=1e-9)
        ):
            raise calibration.CalibrationError(f"stored affine {label} drifted")
    if full_fit["slope"] <= 0 or full_fit["r_squared"] < AFFINE_MIN_R_SQUARED:
        raise calibration.CalibrationError("full-range affine fit missed the campaign gate")
    if (
        sensitivity_fit["slope"] <= 0
        or sensitivity_fit["r_squared"] < AFFINE_MIN_R_SQUARED
    ):
        raise calibration.CalibrationError(
            "0-to-1024-cell affine sensitivity fit missed the campaign gate"
        )

    return {
        "schema_version": 1,
        "basis": "dreamvm.native-costs.term-to-binary-verification.v1",
        "status": "accepted-observational",
        "evidence_sha256": evidence_hash,
        "oracle_sha256": calibration.sha256_json(oracle),
        "full_fit": full_fit,
        "sensitivity_fit": sensitivity_fit,
        "policy_disposition": "source-explicit-authoritative",
        "observation_disposition": "advisory-physical-work-only",
        "recommendation_status": "no-policy-recommendation",
        "recommended_descriptor_cost": None,
    }


def parse_otp_output(output: str, oracle: dict[str, Any]) -> dict[str, Any]:
    lines = [line.strip().split("\t") for line in output.splitlines() if line.strip()]
    if not lines or lines[0] != ["otp_version", OTP_RELEASE]:
        raise calibration.CalibrationError(
            f"oracle verification requires OTP {OTP_RELEASE}"
        )
    actual: dict[int, tuple[str, str]] = {}
    for fields in lines[1:]:
        if len(fields) != 4 or fields[0] != "case":
            raise calibration.CalibrationError("OTP oracle output is malformed")
        try:
            cells = int(fields[1])
        except ValueError as error:
            raise calibration.CalibrationError("OTP oracle emitted invalid work units") from error
        if cells in actual:
            raise calibration.CalibrationError("OTP oracle emitted a duplicate case")
        actual[cells] = (fields[2].lower(), fields[3].lower())
    expected = {
        case["work_units"]: (
            case["raw_result_sha256"],
            case["outcome_etf_sha256"],
        )
        for case in oracle["cases"]
    }
    if actual != expected:
        if set(actual) != set(expected):
            raise calibration.CalibrationError(
                "pinned oracle case levels disagree with OTP output"
            )
        cells = next(cells for cells in CASE_CELLS if actual[cells] != expected[cells])
        raise calibration.CalibrationError(
            f"pinned oracle disagrees with OTP output at {cells} cells: "
            f"expected {expected[cells]}, received {actual[cells]}"
        )
    return {
        "schema_version": 1,
        "basis": "dreamvm.native-costs.term-to-binary-otp-verification.v1",
        "status": "oracle-matches",
        "otp_release": OTP_RELEASE,
        "oracle_sha256": calibration.sha256_json(oracle),
        "case_count": len(actual),
    }


def verify_otp_oracle(oracle: dict[str, Any], erl: str) -> dict[str, Any]:
    levels = ",".join(str(cells) for cells in CASE_CELLS)
    expression = """
Release = erlang:system_info(otp_release),
Root = code:root_dir(),
{ok, VersionBytes} = file:read_file(filename:join([Root, "releases", Release, "OTP_VERSION"])),
Version = string:trim(binary_to_list(VersionBytes)),
io:format("otp_version\\t~s~n", [Version]),
lists:foreach(fun(N) ->
    Result = term_to_binary(lists:duplicate(N, 256)),
    Outcome = term_to_binary(Result),
    ResultHash = binary:encode_hex(crypto:hash(sha256, Result)),
    OutcomeHash = binary:encode_hex(crypto:hash(sha256, Outcome)),
    io:format("case\\t~B\\t~ts\\t~ts~n", [N, ResultHash, OutcomeHash])
end, [%s]),
halt(0).
""" % levels
    try:
        completed = subprocess.run(
            [erl, "-noshell", "-eval", expression],
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise calibration.CalibrationError(f"cannot run pinned OTP oracle: {error}") from error
    if completed.returncode != 0:
        diagnostic = completed.stderr.strip() or completed.stdout.strip()
        raise calibration.CalibrationError(f"pinned OTP oracle failed: {diagnostic}")
    return parse_otp_output(completed.stdout, oracle)


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    prepare = commands.add_parser("prepare", help="build the checked sidecar")
    prepare.add_argument("--census", required=True, type=Path)
    prepare.add_argument("--oracle", type=Path, default=ORACLE_PATH)

    verify = commands.add_parser("verify", help="verify a completed evidence packet")
    verify.add_argument("--census", required=True, type=Path)
    verify.add_argument("--sidecar", required=True, type=Path)
    verify.add_argument("--evidence", required=True, type=Path)
    verify.add_argument("--oracle", type=Path, default=ORACLE_PATH)

    otp = commands.add_parser("verify-otp", help="verify the oracle against pinned OTP")
    otp.add_argument("--oracle", type=Path, default=ORACLE_PATH)
    otp.add_argument("--erl", default="erl")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        oracle = load_oracle(args.oracle)
        if args.command == "prepare":
            result = build_sidecar(load_json(args.census), oracle)
        elif args.command == "verify":
            result = verify_evidence(
                load_json(args.census),
                load_json(args.sidecar),
                load_json(args.evidence),
                oracle,
            )
        else:
            result = verify_otp_oracle(oracle, args.erl)
        print(calibration.canonical_json(result))
        return 0
    except calibration.CalibrationError as error:
        print(f"{Path(__file__).name}: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
