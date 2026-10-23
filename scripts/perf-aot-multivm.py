#!/usr/bin/env python3
"""Measure generated AOT ownership across several embedded DREAM VMs.

This is maintainer infrastructure. It replaces the main of an ejected
production build with a measurement-only embedded-VM probe, then compares its
linked AOT subject with an otherwise matched empty-catalog subject.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import importlib.util
import json
import os
import pathlib
import platform
import resource
import select
import signal
import shutil
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from typing import Any, Iterator, Mapping, NamedTuple, NoReturn, Sequence


ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT_PATH = pathlib.Path(__file__).resolve()
FIXTURE = ROOT / "crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam"
SUBJECT_MAIN = ROOT / "scripts/fixtures/aot-multivm-probe/main.rs"
BASELINE_TARGET = "x86_64-unknown-linux-gnu"
BUILD_PROFILE = "release"
REUSE_MANIFEST = "reuse-provenance.json"
CLI_BINDING_SUFFIX = ".perf-aot-multivm-provenance.json"
EMPTY_LINK_PLAN = "DREAM_AOT_LINK_PLAN_V1\n"
EMPTY_CATALOG_PREFIX = """// Generated measurement control: no retained static artifacts.
use dreamvm_native_code::StaticArtifactRegistration;

"""
EMPTY_CATALOG_SUFFIX = """#[inline(never)]
pub(crate) fn linked_artifacts() ->
    &'static [&'static StaticArtifactRegistration]
{
    &[]
}
"""
RUNTIME_IDENTITY_START = "#[allow(dead_code)]\npub(crate) fn runtime_identity()"
LINKED_ARTIFACTS_START = "#[inline(never)]\npub(crate) fn linked_artifacts()"
GENERATED_RUNTIME_ENV_VARS = (
    "DREAM_OTP_ROOT",
    "DREAM_EMBED_OTP_ROOT",
    "DREAM_EMBED_OTP_ARCHIVE",
    "DREAM_EMBED_OTP_BOOT_IMAGE",
    "DREAM_EMBED_OTP_ZIP_POLICY",
    "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",
)
EXECUTIONS = ("interpreter", "aot", "dynamic")
RUNTIMES = ("minimal", "otp")
BUNDLES = ("clone", "factory")
PROCESS_TOPOLOGIES = (
    "in-process",
    "separate-sequential",
    "separate-concurrent",
)
PHASES = ("ready", "first-call", "pre-jit", "jit-trigger", "warm-call")
READY_BOUNDARY_TARGET = "dreamvm_perf_aot_multivm::boundary"
READY_BOUNDARY_MESSAGE = "AOT multi-VM ready boundary"
COUNTER_FIELDS = (
    "static_attempts",
    "static_completions",
    "dynamic_completions",
    "cache_insertions",
)
READY_NATIVE_DEFINITION_ROLES = ("entry", "fused-call")
READY_NATIVE_DEFINITION_COUNTER_FIELDS = (
    "static_entry_attempts",
    "dynamic_entry_attempts",
    "native_completions",
    "native_deoptimizations",
    "native_resumes",
)
PROTOCOL_STEPS = (
    (1, "first_call", 2, True),
    (2, "pre_jit", 2, False),
    (3, "pre_jit", 2, False),
    (4, "pre_jit", 2, False),
    (5, "pre_jit", 2, False),
    (6, "pre_jit", 2, False),
    (7, "pre_jit", 2, True),
    (8, "jit_trigger", 2, True),
    (9, "warm_call", 20, True),
)
TERMINAL_SEQUENCE = {
    "ready": 0,
    "first-call": 1,
    "pre-jit": 7,
    "jit-trigger": 8,
    "warm-call": 9,
}


class Scenario(NamedTuple):
    execution: str
    runtime: str
    bundle: str
    vm_count: int
    topology: str = "in-process"

    @property
    def key(self) -> str:
        return (
            f"{self.topology}/{self.execution}/{self.runtime}/"
            f"{self.bundle}/vms-{self.vm_count}"
        )


class ReadyNativeDefinition(NamedTuple):
    raw_beam_sha256: str
    entry_label: int
    role: str

    def subject_arguments(self) -> list[str]:
        return [
            "--ready-native-raw-beam-sha256",
            self.raw_beam_sha256,
            "--ready-native-entry-label",
            str(self.entry_label),
            "--ready-native-role",
            self.role,
        ]

    @property
    def slug(self) -> str:
        return f"{self.raw_beam_sha256}-{self.entry_label}-{self.role}"


def fail(message: str) -> NoReturn:
    raise SystemExit(f"perf-aot-multivm: {message}")


def run(
    command: Sequence[os.PathLike[str] | str],
    *,
    cwd: pathlib.Path = ROOT,
    env: Mapping[str, str] | None = None,
    capture: bool = False,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [os.fspath(part) for part in command],
        cwd=cwd,
        env=env,
        check=True,
        text=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
    )


def command_output(command: Sequence[os.PathLike[str] | str]) -> str:
    return run(command, capture=True).stdout.strip()


def cargo_target_dir() -> pathlib.Path:
    metadata = json.loads(
        command_output(["cargo", "metadata", "--no-deps", "--format-version", "1"])
    )
    return pathlib.Path(metadata["target_directory"]).resolve()


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def summarize(samples: Sequence[float | int]) -> dict[str, Any]:
    if not samples:
        raise ValueError("cannot summarize an empty sample set")
    median = statistics.median(samples)
    return {
        "samples": list(samples),
        "median": median,
        "mad": statistics.median(abs(sample - median) for sample in samples),
        "minimum": min(samples),
        "maximum": max(samples),
    }


def positive_integer(value: str) -> int:
    parsed = int(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def csv_choices(value: str, allowed: Sequence[str]) -> tuple[str, ...]:
    values = tuple(dict.fromkeys(part.strip() for part in value.split(",") if part.strip()))
    if not values:
        raise argparse.ArgumentTypeError("must select at least one value")
    unknown = sorted(set(values).difference(allowed))
    if unknown:
        raise argparse.ArgumentTypeError(f"unknown choices: {', '.join(unknown)}")
    return values


def csv_positive_integers(value: str) -> tuple[int, ...]:
    try:
        values = tuple(dict.fromkeys(int(part.strip()) for part in value.split(",")))
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be comma-separated integers") from error
    if not values or any(number <= 0 for number in values):
        raise argparse.ArgumentTypeError("VM counts must be positive")
    return values


def ready_native_definition(value: str) -> ReadyNativeDefinition:
    parts = value.split(":")
    if len(parts) != 3:
        raise argparse.ArgumentTypeError(
            "must be RAW_BEAM_SHA256:ENTRY_LABEL:ROLE"
        )
    raw_beam_sha256, entry_label_text, role = parts
    if len(raw_beam_sha256) != 64:
        raise argparse.ArgumentTypeError("raw BEAM SHA-256 must contain 64 hex digits")
    try:
        bytes.fromhex(raw_beam_sha256)
    except ValueError as error:
        raise argparse.ArgumentTypeError(
            "raw BEAM SHA-256 must contain only hex digits"
        ) from error
    try:
        entry_label = int(entry_label_text, 10)
    except ValueError as error:
        raise argparse.ArgumentTypeError("entry label must be a decimal integer") from error
    if not 0 <= entry_label <= 0xFFFF_FFFF:
        raise argparse.ArgumentTypeError("entry label must fit u32")
    if role not in READY_NATIVE_DEFINITION_ROLES:
        raise argparse.ArgumentTypeError(
            f"unsupported native role {role!r}; expected one of "
            f"{', '.join(READY_NATIVE_DEFINITION_ROLES)}"
        )
    return ReadyNativeDefinition(raw_beam_sha256.lower(), entry_label, role)


def owned_work_root(candidate: pathlib.Path, target: pathlib.Path) -> pathlib.Path:
    ownership_root = (target.resolve() / "perf-aot-multivm").resolve()
    work_root = candidate.resolve()
    try:
        relative = work_root.relative_to(ownership_root)
    except ValueError as error:
        raise ValueError(
            f"--work-root must be below {ownership_root}, got {work_root}"
        ) from error
    if not relative.parts:
        raise ValueError(
            f"--work-root must be a child of {ownership_root}, not the root itself"
        )
    return work_root


def reset_owned_work_root(candidate: pathlib.Path, target: pathlib.Path) -> pathlib.Path:
    work_root = owned_work_root(candidate, target)
    if work_root.exists():
        shutil.rmtree(work_root)
    return work_root


def detached_runtime_env(
    source: Mapping[str, str] | None = None,
) -> dict[str, str]:
    env = dict(os.environ if source is None else source)
    for name in GENERATED_RUNTIME_ENV_VARS:
        env.pop(name, None)
    return env


def prepare_fixture(work_root: pathlib.Path) -> pathlib.Path:
    input_root = work_root / "input"
    ebin = input_root / "_build/prod/lib/aot_probe/ebin"
    ebin.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(FIXTURE, ebin / FIXTURE.name)
    (ebin / "aot_probe.app").write_text(
        '{application, aot_probe, [{vsn, "1.0.0"}, '
        "{modules, [rec_mutual]}, {applications, [kernel, stdlib]}]}.\n",
        encoding="ascii",
    )
    manifest = input_root / "dream.build.toml"
    manifest.write_text(
        '[runtime]\nprofile = "otp"\n\n'
        "[[applications]]\n"
        'name = "aot_probe"\n'
        'version = "1.0.0"\n'
        'path = "_build/prod/lib/aot_probe"\n',
        encoding="ascii",
    )
    return manifest


def timed_eject(
    dreamvm: pathlib.Path,
    manifest: pathlib.Path,
    eject: pathlib.Path,
    log_path: pathlib.Path,
) -> float:
    started = time.monotonic_ns()
    with log_path.open("wb") as log:
        completed = subprocess.run(
            [
                dreamvm,
                "build",
                "--manifest",
                manifest,
                "--eject",
                eject,
                "--output",
                eject.parent / "unused-generated-cli",
            ],
            cwd=manifest.parent,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    if completed.returncode != 0:
        fail(f"generated build exited {completed.returncode}; inspect {log_path}")
    return (time.monotonic_ns() - started) / 1_000_000


MEASUREMENT_DEPENDENCIES = """\
dreamvm-native = { path = ".dreamvm/source/dreamvm/crates/dreamvm-native" }
dreamvm-interp = { path = ".dreamvm/source/dreamvm/crates/dreamvm-interp", features = ["unsafe-jit"] }
dreamvm-jit-cranelift = { path = ".dreamvm/source/dreamvm/crates/dreamvm-jit-cranelift", features = ["unsafe-jit", "test-observability"] }
dreamvm-logging = { path = ".dreamvm/source/dreamvm/crates/dreamvm-logging" }
dreamvm-loader = { path = ".dreamvm/source/dreamvm/crates/dreamvm-loader" }
serde_json = "1"
tracing = "0.1"

"""


def install_measurement_subject(eject: pathlib.Path) -> None:
    cargo = eject / "Cargo.toml"
    text = cargo.read_text(encoding="utf-8")
    marker = "[profile.release]\n"
    if marker not in text:
        raise ValueError(f"{cargo} has no release profile marker")
    if "dreamvm-jit-cranelift =" in text:
        raise ValueError(f"{cargo} already has measurement dependencies")
    native_code_lines = [
        line for line in text.splitlines() if line.startswith("dreamvm-native-code = ")
    ]
    if len(native_code_lines) != 1:
        raise ValueError(
            f"{cargo} must contain exactly one generated dreamvm-native-code dependency"
        )
    native_code = native_code_lines[0]
    if not native_code.endswith(" }") or "features =" in native_code:
        raise ValueError(f"{cargo} has an unexpected dreamvm-native-code dependency")
    observed_native_code = (
        native_code[:-2] + ', features = ["test-observability"] }'
    )
    text = text.replace(native_code, observed_native_code, 1)
    cargo.write_text(
        text.replace(marker, MEASUREMENT_DEPENDENCIES + marker, 1),
        encoding="utf-8",
    )
    shutil.copyfile(SUBJECT_MAIN, eject / "src/main.rs")


def empty_catalog_source(generated: bytes) -> str:
    try:
        source = generated.decode("ascii")
    except UnicodeDecodeError as error:
        raise ValueError("generated AOT catalog is not ASCII") from error
    if source.count(RUNTIME_IDENTITY_START) != 1:
        raise ValueError("generated AOT catalog has no unique runtime identity")
    if source.count(LINKED_ARTIFACTS_START) != 1:
        raise ValueError("generated AOT catalog has no unique artifact accessor")
    identity_start = source.index(RUNTIME_IDENTITY_START)
    identity_end = source.index(LINKED_ARTIFACTS_START, identity_start)
    runtime_identity = source[identity_start:identity_end].rstrip()
    return f"{EMPTY_CATALOG_PREFIX}{runtime_identity}\n\n{EMPTY_CATALOG_SUFFIX}"


@contextlib.contextmanager
def empty_static_artifact_inputs(eject: pathlib.Path) -> Iterator[None]:
    artifact_root = eject / ".dreamvm/aot"
    link_plan = artifact_root / "link-plan.txt"
    catalog = artifact_root / "catalog.rs"
    original_plan = link_plan.read_bytes()
    original_catalog = catalog.read_bytes()
    if not original_plan.startswith(EMPTY_LINK_PLAN.encode("ascii")):
        raise ValueError(f"{link_plan} has an unexpected header")
    if b"\nobject\t" not in original_plan:
        raise ValueError(f"{link_plan} has no retained object")
    if b"DREAM_AOT_LINKED_ARTIFACTS" not in original_catalog:
        raise ValueError(f"{catalog} has no retained catalog")
    empty_catalog = empty_catalog_source(original_catalog)
    try:
        link_plan.write_text(EMPTY_LINK_PLAN, encoding="ascii")
        catalog.write_text(empty_catalog, encoding="ascii")
        yield
    finally:
        try:
            link_plan.write_bytes(original_plan)
        finally:
            catalog.write_bytes(original_catalog)


def cargo_build_subject(
    eject: pathlib.Path,
    executable: pathlib.Path,
    log_path: pathlib.Path,
    *,
    locked: bool,
) -> float:
    command = ["cargo", "build", "--release", "--target", BASELINE_TARGET]
    if locked:
        command.append("--locked")
    started = time.monotonic_ns()
    with log_path.open("wb") as log:
        completed = subprocess.run(
            command,
            cwd=eject,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    if completed.returncode != 0:
        fail(f"subject build exited {completed.returncode}; inspect {log_path}")
    built = eject / f"target/{BASELINE_TARGET}/release/dreamvm"
    if not os.access(built, os.X_OK):
        fail(f"subject executable is missing: {built}")
    shutil.copy2(built, executable)
    return (time.monotonic_ns() - started) / 1_000_000


def build_subjects(
    dreamvm: pathlib.Path,
    manifest: pathlib.Path,
    eject: pathlib.Path,
    work_root: pathlib.Path,
) -> tuple[dict[str, pathlib.Path], dict[str, Any]]:
    eject_ms = timed_eject(dreamvm, manifest, eject, work_root / "eject.log")
    try:
        install_measurement_subject(eject)
    except ValueError as error:
        fail(str(error))
    aot = work_root / "aot-multivm-subject"
    fallback = work_root / "fallback-multivm-subject"
    aot_ms = cargo_build_subject(
        eject, aot, work_root / "aot-subject-build.log", locked=False
    )
    try:
        with empty_static_artifact_inputs(eject):
            fallback_ms = cargo_build_subject(
                eject,
                fallback,
                work_root / "fallback-subject-build.log",
                locked=True,
            )
    except ValueError as error:
        fail(str(error))
    return (
        {"aot": aot, "dynamic": fallback, "interpreter": fallback},
        {
            "target_triple": BASELINE_TARGET,
            "profile": BUILD_PROFILE,
            "generated_eject_ms": eject_ms,
            "aot_subject_clean_release_build_ms": aot_ms,
            "fallback_subject_incremental_release_build_ms": fallback_ms,
        },
    )


def subject_command(
    executables: Mapping[str, pathlib.Path],
    scenario: Scenario,
    through: str,
    *,
    hold: bool = False,
    ready_native_definition: ReadyNativeDefinition | None = None,
) -> list[str]:
    if scenario.topology != "in-process":
        raise ValueError("subject_command only accepts in-process scenarios")
    command = [
        os.fspath(executables[scenario.execution]),
        "--execution",
        scenario.execution,
        "--runtime",
        scenario.runtime,
        "--bundle",
        scenario.bundle,
        "--vms",
        str(scenario.vm_count),
        "--through",
        through,
    ]
    if hold:
        command.append("--hold")
    if ready_native_definition is not None:
        if through != "ready":
            raise ValueError("native-definition observation requires --through ready")
        command.extend(ready_native_definition.subject_arguments())
    return command


def coordinated_subject_command(
    executable: pathlib.Path,
    scenario: Scenario,
    through: str,
    child_index: int,
) -> list[str]:
    if scenario.topology not in PROCESS_TOPOLOGIES[1:]:
        raise ValueError("coordinated children require a separate-process topology")
    if scenario.bundle != "factory":
        raise ValueError("separate-process children require factory bundles")
    return [
        os.fspath(executable),
        "--execution",
        scenario.execution,
        "--runtime",
        scenario.runtime,
        "--bundle",
        "factory",
        "--vms",
        "1",
        "--through",
        through,
        "--coordinated",
        "--child-index",
        str(child_index),
    ]


def coordinator_command(
    executable: pathlib.Path,
    scenario: Scenario,
    through: str,
    timeout: float,
    *,
    sample_resources: bool = False,
) -> list[str]:
    command = [
        sys.executable,
        os.fspath(SCRIPT_PATH),
        "__coordinate",
        "--executable",
        os.fspath(executable),
        "--execution",
        scenario.execution,
        "--runtime",
        scenario.runtime,
        "--topology",
        scenario.topology,
        "--process-count",
        str(scenario.vm_count),
        "--through",
        through,
        "--timeout",
        str(timeout),
    ]
    if sample_resources:
        command.append("--sample-resources")
    return command


def validate_ready_native_definition_payload(
    payload: Any,
    expected: ReadyNativeDefinition,
) -> dict[str, Any]:
    if not isinstance(payload, dict) or set(payload) != {
        "selector",
        "snapshot",
        "site_counts_zero",
    }:
        raise ValueError("ready native-definition observation is malformed")
    selector = payload.get("selector")
    expected_selector = {
        "raw_beam_sha256": expected.raw_beam_sha256,
        "entry_label": expected.entry_label,
        "role": expected.role,
    }
    if selector != expected_selector:
        raise ValueError(
            "ready native-definition selector mismatch: "
            f"{selector!r} != {expected_selector!r}"
        )
    snapshot = payload.get("snapshot")
    if not isinstance(snapshot, dict) or set(snapshot) != set(
        READY_NATIVE_DEFINITION_COUNTER_FIELDS
    ):
        raise ValueError("ready native-definition snapshot is malformed")
    if any(type(value) is not int or value < 0 for value in snapshot.values()):
        raise ValueError("ready native-definition snapshot contains invalid counts")
    if payload.get("site_counts_zero") is not True:
        raise ValueError("ready native-definition site counts are not zero")
    return payload


def validate_subject_payload(
    payload: Any,
    scenario: Scenario,
    through: str,
    ready_native_definition: ReadyNativeDefinition | None = None,
) -> dict[str, Any]:
    if not isinstance(payload, dict) or payload.get("schema_version") != 1:
        raise ValueError("subject must emit schema version 1")
    expected = {
        "topology": "in-process",
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": scenario.bundle,
        "vm_count": scenario.vm_count,
        "through": through.replace("-", "_"),
    }
    for field, value in expected.items():
        if payload.get(field) != value:
            raise ValueError(f"subject {field} mismatch: {payload.get(field)!r} != {value!r}")
    if not isinstance(payload.get("pid"), int) or payload["pid"] <= 0:
        raise ValueError("subject reported an invalid pid")
    linked = payload.get("artifacts", {}).get("linked_count")
    if scenario.execution == "aot" and (not isinstance(linked, int) or linked <= 0):
        raise ValueError("AOT subject reported an empty linked catalog")
    if scenario.execution != "aot" and linked != 0:
        raise ValueError("fallback subject reported retained artifacts")
    expected_classification = (
        "exact isolated tier assertion"
        if scenario.runtime == "minimal"
        else "observational; OTP boot and background work may contribute"
    )
    if payload.get("counter_classification") != expected_classification:
        raise ValueError("subject counter classification is not honest")
    boundaries = payload.get("timings_us", {}).get("boundaries")
    counters = payload.get("counters")
    if not isinstance(boundaries, dict) or not isinstance(counters, dict):
        raise ValueError("subject omitted boundaries or counters")
    terminal = PHASES.index(through)
    expected_boundaries = [phase.replace("-", "_") for phase in PHASES[: terminal + 1]]
    if set(boundaries) != set(expected_boundaries) or set(counters) != set(
        expected_boundaries
    ):
        raise ValueError("subject boundary population is wrong")
    ordered_timings = [boundaries[name] for name in expected_boundaries]
    if ordered_timings != sorted(ordered_timings):
        raise ValueError("subject cumulative timings are not monotonic")
    for name, snapshot in counters.items():
        if not isinstance(snapshot, dict) or set(snapshot) != set(COUNTER_FIELDS):
            raise ValueError(f"subject counter snapshot {name!r} is malformed")
        if any(not isinstance(value, int) or value < 0 for value in snapshot.values()):
            raise ValueError(f"subject counter snapshot {name!r} is negative")
    observed_ready_definition = payload.get("ready_native_definition")
    if ready_native_definition is None:
        if observed_ready_definition is not None:
            raise ValueError("subject reported an unrequested native-definition observation")
    else:
        validate_ready_native_definition_payload(
            observed_ready_definition, ready_native_definition
        )
    return payload


def decode_subject_line(
    line: str,
    scenario: Scenario,
    through: str,
    ready_native_definition: ReadyNativeDefinition | None = None,
) -> dict[str, Any]:
    try:
        payload = json.loads(line)
    except json.JSONDecodeError as error:
        raise ValueError(f"subject emitted malformed JSON: {error}") from error
    return validate_subject_payload(
        payload, scenario, through, ready_native_definition
    )


def parse_proc_resources(
    stat_text: str, status_text: str, smaps_text: str
) -> dict[str, int]:
    closing_parenthesis = stat_text.rfind(")")
    if closing_parenthesis < 0:
        raise ValueError("process stat has no command terminator")
    fields = stat_text[closing_parenthesis + 2 :].split()
    if len(fields) <= 9:
        raise ValueError("process stat is missing fault fields")
    wanted_status = {"VmRSS", "VmHWM"}
    wanted_smaps = {
        "Rss",
        "Pss",
        "Shared_Clean",
        "Shared_Dirty",
        "Private_Clean",
        "Private_Dirty",
    }

    def values(text: str, wanted: set[str]) -> dict[str, int]:
        parsed: dict[str, int] = {}
        for line in text.splitlines():
            name, separator, value = line.partition(":")
            if separator and name in wanted:
                parts = value.split()
                if len(parts) != 2 or parts[1] != "kB":
                    raise ValueError(f"process resource has invalid {name}")
                parsed[name] = int(parts[0])
        if set(parsed) != wanted:
            raise ValueError(f"process resource is missing {sorted(wanted - set(parsed))}")
        return parsed

    status = values(status_text, wanted_status)
    smaps = values(smaps_text, wanted_smaps)
    return {
        "minor_faults": int(fields[7]),
        "major_faults": int(fields[9]),
        "vm_rss_kb": status["VmRSS"],
        "vm_hwm_kb": status["VmHWM"],
        "rss_kb": smaps["Rss"],
        "pss_kb": smaps["Pss"],
        "shared_clean_kb": smaps["Shared_Clean"],
        "shared_dirty_kb": smaps["Shared_Dirty"],
        "private_clean_kb": smaps["Private_Clean"],
        "private_dirty_kb": smaps["Private_Dirty"],
    }


def proc_resources(pid: int) -> dict[str, int]:
    proc = pathlib.Path("/proc") / str(pid)
    return parse_proc_resources(
        (proc / "stat").read_text(encoding="ascii"),
        (proc / "status").read_text(encoding="ascii"),
        (proc / "smaps_rollup").read_text(encoding="ascii"),
    )


class CoordinatedChild(NamedTuple):
    index: int
    process: subprocess.Popen[str]


def validate_child_message(
    payload: Any,
    scenario: Scenario,
    child_index: int,
    sequence: int,
    phase: str,
    boundary: bool,
) -> dict[str, Any]:
    if not isinstance(payload, dict) or payload.get("schema_version") != 1:
        raise ValueError("coordinated child must emit schema version 1")
    expected = {
        "kind": "boundary" if boundary else "step",
        "child_index": child_index,
        "sequence": sequence,
        "phase": phase,
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": "factory",
        "vm_count": 1,
    }
    for field, value in expected.items():
        if payload.get(field) != value:
            raise ValueError(
                f"child {child_index} {field} mismatch: "
                f"{payload.get(field)!r} != {value!r}"
            )
    if not isinstance(payload.get("pid"), int) or payload["pid"] <= 0:
        raise ValueError(f"child {child_index} reported an invalid pid")
    if not isinstance(payload.get("elapsed_us"), int) or payload["elapsed_us"] < 0:
        raise ValueError(f"child {child_index} reported an invalid elapsed time")
    linked = payload.get("artifacts", {}).get("linked_count")
    if scenario.execution == "aot" and (not isinstance(linked, int) or linked <= 0):
        raise ValueError(f"AOT child {child_index} reported an empty linked catalog")
    if scenario.execution != "aot" and linked != 0:
        raise ValueError(f"fallback child {child_index} reported retained artifacts")
    classification = (
        "exact isolated tier assertion"
        if scenario.runtime == "minimal"
        else "observational; OTP boot and background work may contribute"
    )
    if payload.get("counter_classification") != classification:
        raise ValueError(f"child {child_index} counter classification is not honest")
    snapshot = payload.get("counters")
    if not isinstance(snapshot, dict) or set(snapshot) != set(COUNTER_FIELDS):
        raise ValueError(f"child {child_index} counter snapshot is malformed")
    if any(not isinstance(value, int) or value < 0 for value in snapshot.values()):
        raise ValueError(f"child {child_index} counter snapshot is negative")
    if sequence > 0:
        expected_answer = 6_765 if sequence == 9 else 1
        if payload.get("answer") != expected_answer:
            raise ValueError(
                f"child {child_index} sequence {sequence} returned the wrong answer"
            )
    elif payload.get("answer") is not None:
        raise ValueError(f"child {child_index} ready message has an answer")
    return payload


def decode_child_line(
    line: str,
    scenario: Scenario,
    child_index: int,
    sequence: int,
    phase: str,
    boundary: bool,
) -> dict[str, Any]:
    try:
        payload = json.loads(line)
    except json.JSONDecodeError as error:
        raise ValueError(
            f"child {child_index} emitted malformed JSON: {error}"
        ) from error
    return validate_child_message(
        payload, scenario, child_index, sequence, phase, boundary
    )


def child_stderr(child: CoordinatedChild) -> str:
    stream = child.process.stderr
    if stream is None:
        return ""
    with contextlib.suppress(OSError, ValueError):
        return stream.read().strip()
    return ""


def read_child_message(
    child: CoordinatedChild,
    scenario: Scenario,
    sequence: int,
    phase: str,
    boundary: bool,
    deadline: float,
) -> dict[str, Any]:
    stream = child.process.stdout
    if stream is None:
        raise ValueError(f"child {child.index} has no protocol stream")
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise ValueError(f"child barrier timed out at sequence {sequence}")
    ready, _, _ = select.select([stream], [], [], remaining)
    if not ready:
        raise ValueError(f"child barrier timed out at sequence {sequence}")
    line = stream.readline()
    if not line:
        code = child.process.poll()
        detail = child_stderr(child) if code is not None else ""
        raise ValueError(
            f"child {child.index} closed its protocol stream at sequence "
            f"{sequence} with status {code}: {detail}"
        )
    return decode_child_line(
        line, scenario, child.index, sequence, phase, boundary
    )


def collect_child_messages(
    children: Sequence[CoordinatedChild],
    scenario: Scenario,
    sequence: int,
    phase: str,
    boundary: bool,
    deadline: float,
) -> list[dict[str, Any]]:
    pending = {child.process.stdout: child for child in children}
    messages = []
    while pending:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise ValueError(f"child barrier timed out at sequence {sequence}")
        readable, _, _ = select.select(list(pending), [], [], remaining)
        if not readable:
            raise ValueError(f"child barrier timed out at sequence {sequence}")
        for stream in readable:
            child = pending.pop(stream)
            line = stream.readline()
            if not line:
                code = child.process.poll()
                detail = child_stderr(child) if code is not None else ""
                raise ValueError(
                    f"child {child.index} closed its protocol stream at sequence "
                    f"{sequence} with status {code}: {detail}"
                )
            messages.append(
                decode_child_line(
                    line, scenario, child.index, sequence, phase, boundary
                )
            )
    return sorted(messages, key=lambda message: message["child_index"])


def send_child_command(child: CoordinatedChild, payload: Mapping[str, Any]) -> None:
    stream = child.process.stdin
    if stream is None:
        raise ValueError(f"child {child.index} has no command stream")
    stream.write(json.dumps(payload, sort_keys=True) + "\n")
    stream.flush()


def close_child_streams(child: CoordinatedChild) -> None:
    for stream in (child.process.stdin, child.process.stdout, child.process.stderr):
        if stream is not None:
            with contextlib.suppress(OSError, ValueError):
                stream.close()


def terminate_process_group(
    children: Sequence[CoordinatedChild], process_group: int | None
) -> None:
    alive = [child for child in children if child.process.poll() is None]
    if alive and process_group is not None:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process_group, signal.SIGTERM)
    deadline = time.monotonic() + 2.0
    for child in children:
        remaining = max(0.0, deadline - time.monotonic())
        with contextlib.suppress(subprocess.TimeoutExpired):
            child.process.wait(timeout=remaining)
    alive = [child for child in children if child.process.poll() is None]
    if alive and process_group is not None:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process_group, signal.SIGKILL)
    for child in children:
        if child.process.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                child.process.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            child.process.wait(timeout=2.0)
        close_child_streams(child)


def counter_delta(snapshot: Mapping[str, int], ready: Mapping[str, int]) -> dict[str, int]:
    delta = {field: snapshot[field] - ready[field] for field in COUNTER_FIELDS}
    if any(value < 0 for value in delta.values()):
        raise ValueError("child counter decreased after ready")
    return delta


def validate_minimal_child_tiers(
    scenario: Scenario, boundaries: Mapping[str, Sequence[Mapping[str, Any]]]
) -> None:
    if scenario.runtime != "minimal":
        return
    by_phase = {
        phase: {row["child_index"]: row["counters"] for row in rows}
        for phase, rows in boundaries.items()
    }
    for child_index, ready in by_phase["ready"].items():
        observed = {
            phase: snapshots[child_index]
            for phase, snapshots in by_phase.items()
            if phase != "ready"
        }
        if scenario.execution == "interpreter":
            if any(snapshot != ready for snapshot in observed.values()):
                raise ValueError(f"interpreter child {child_index} left its tier")
        elif scenario.execution == "aot":
            calls = {"first_call": 1, "pre_jit": 7, "jit_trigger": 8, "warm_call": 9}
            for phase, snapshot in observed.items():
                if snapshot["static_attempts"] < ready["static_attempts"] + calls[phase]:
                    raise ValueError(f"AOT child {child_index} missed a retained attempt")
                if snapshot["static_completions"] < ready["static_completions"] + calls[phase]:
                    raise ValueError(f"AOT child {child_index} missed a retained completion")
                if snapshot["cache_insertions"] != ready["cache_insertions"]:
                    raise ValueError(f"AOT child {child_index} populated the dynamic cache")
                if snapshot["dynamic_completions"] != ready["dynamic_completions"]:
                    raise ValueError(f"AOT child {child_index} completed dynamically")
        else:
            for phase in ("first_call", "pre_jit"):
                if phase in observed and observed[phase] != ready:
                    raise ValueError(
                        f"dynamic child {child_index} compiled before the eighth call"
                    )
            trigger = observed.get("jit_trigger")
            if trigger is not None:
                if trigger["static_attempts"] != ready["static_attempts"]:
                    raise ValueError(f"dynamic child {child_index} attempted retained text")
                if trigger["static_completions"] != ready["static_completions"]:
                    raise ValueError(f"dynamic child {child_index} completed retained text")
                if trigger["cache_insertions"] <= ready["cache_insertions"]:
                    raise ValueError(f"dynamic child {child_index} missed JIT insertion")
                if trigger["dynamic_completions"] < ready["dynamic_completions"] + 1:
                    raise ValueError(f"dynamic child {child_index} missed native completion")
            warm = observed.get("warm_call")
            if warm is not None and trigger is not None:
                if warm["dynamic_completions"] < trigger["dynamic_completions"] + 1:
                    raise ValueError(f"dynamic child {child_index} missed warm reuse")


def aggregate_child_counters(
    boundaries: Mapping[str, Sequence[Mapping[str, Any]]]
) -> dict[str, Any]:
    ready = {
        row["child_index"]: row["counters"] for row in boundaries["ready"]
    }
    phases = {}
    for phase, rows in boundaries.items():
        per_child = [
            {
                "child_index": row["child_index"],
                "delta_from_ready": counter_delta(
                    row["counters"], ready[row["child_index"]]
                ),
            }
            for row in rows
        ]
        phases[phase] = {
            "per_child": per_child,
            "population_delta_from_ready": {
                field: sum(row["delta_from_ready"][field] for row in per_child)
                for field in COUNTER_FIELDS
            },
        }
    return phases


def aggregate_population_resources(samples: Sequence[Mapping[str, int]]) -> dict[str, int]:
    if not samples:
        raise ValueError("cannot aggregate an empty process population")
    return {
        "total_minor_faults": sum(row["minor_faults"] for row in samples),
        "total_major_faults": sum(row["major_faults"] for row in samples),
        "summed_vm_rss_kb": sum(row["vm_rss_kb"] for row in samples),
        "summed_vm_hwm_kb": sum(row["vm_hwm_kb"] for row in samples),
        "summed_rss_kb": sum(row["rss_kb"] for row in samples),
        "sum_pss_kb": sum(row["pss_kb"] for row in samples),
        "summed_shared_clean_kb_diagnostic": sum(
            row["shared_clean_kb"] for row in samples
        ),
        "summed_shared_dirty_kb_diagnostic": sum(
            row["shared_dirty_kb"] for row in samples
        ),
        "summed_private_clean_kb": sum(row["private_clean_kb"] for row in samples),
        "summed_private_dirty_kb": sum(row["private_dirty_kb"] for row in samples),
    }


def rusage_delta(start: resource.struct_rusage, end: resource.struct_rusage) -> dict[str, Any]:
    return {
        "user_cpu_ms": (end.ru_utime - start.ru_utime) * 1_000,
        "system_cpu_ms": (end.ru_stime - start.ru_stime) * 1_000,
        "minor_faults": end.ru_minflt - start.ru_minflt,
        "major_faults": end.ru_majflt - start.ru_majflt,
    }


def run_process_population(
    executable: pathlib.Path,
    scenario: Scenario,
    through: str,
    timeout: float,
    env: Mapping[str, str],
    *,
    sample_resources: bool = False,
) -> dict[str, Any]:
    if scenario.topology not in PROCESS_TOPOLOGIES[1:]:
        raise ValueError("process coordinator requires a separate-process topology")
    if scenario.bundle != "factory":
        raise ValueError("there is no cross-process clone bundle case")
    terminal_sequence = TERMINAL_SEQUENCE[through]
    started = time.monotonic_ns()
    usage_started = resource.getrusage(resource.RUSAGE_SELF)
    children: list[CoordinatedChild] = []
    process_group = None
    boundaries: dict[str, list[dict[str, Any]]] = {}
    steps: list[dict[str, Any]] = []
    timings = {}
    child_resources = []
    coordinator_resources = None
    try:
        ready_deadline = time.monotonic() + timeout
        for child_index in range(scenario.vm_count):
            child_env = dict(env)
            command = coordinated_subject_command(
                executable, scenario, through, child_index
            )
            process = subprocess.Popen(
                command,
                cwd=ROOT,
                env=child_env,
                text=True,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                process_group=0 if process_group is None else process_group,
            )
            child = CoordinatedChild(child_index, process)
            children.append(child)
            if process_group is None:
                process_group = process.pid
            if scenario.topology == "separate-sequential":
                message = read_child_message(
                    child, scenario, 0, "ready", True, ready_deadline
                )
                boundaries.setdefault("ready", []).append(message)
        if scenario.topology == "separate-concurrent":
            boundaries["ready"] = collect_child_messages(
                children, scenario, 0, "ready", True, ready_deadline
            )
        else:
            boundaries["ready"].sort(key=lambda row: row["child_index"])
        timings["ready"] = (time.monotonic_ns() - started) // 1_000

        for sequence, phase, argument, boundary in PROTOCOL_STEPS:
            if sequence > terminal_sequence:
                break
            command = {
                "schema_version": 1,
                "op": "call",
                "sequence": sequence,
                "phase": phase,
                "argument": argument,
            }
            deadline = time.monotonic() + timeout
            if scenario.topology == "separate-sequential":
                messages = []
                for child in children:
                    send_child_command(child, command)
                    messages.append(
                        read_child_message(
                            child, scenario, sequence, phase, boundary, deadline
                        )
                    )
            else:
                for child in children:
                    send_child_command(child, command)
                messages = collect_child_messages(
                    children, scenario, sequence, phase, boundary, deadline
                )
            if boundary:
                boundaries[phase] = messages
                timings[phase] = (time.monotonic_ns() - started) // 1_000
            else:
                steps.extend(messages)

        validate_minimal_child_tiers(scenario, boundaries)
        terminal_wall_ms = (time.monotonic_ns() - started) / 1_000_000
        sampled_started = time.monotonic_ns()
        if sample_resources:
            child_resources = [
                {"child_index": child.index, **proc_resources(child.process.pid)}
                for child in children
            ]
            coordinator_resources = proc_resources(os.getpid())
        sampled_us = (time.monotonic_ns() - sampled_started) // 1_000
        usage_terminal = resource.getrusage(resource.RUSAGE_SELF)

        release = {"schema_version": 1, "op": "release", "sequence": 10}
        for child in children:
            send_child_command(child, release)
        exit_deadline = time.monotonic() + timeout
        for child in children:
            remaining = max(0.0, exit_deadline - time.monotonic())
            try:
                code = child.process.wait(timeout=remaining)
            except subprocess.TimeoutExpired as error:
                raise ValueError(f"child {child.index} timed out during release") from error
            if code != 0:
                raise ValueError(
                    f"child {child.index} exited {code}: {child_stderr(child)}"
                )
            close_child_streams(child)

        population = {
            "schema_version": 1,
            "topology": scenario.topology,
            "execution": scenario.execution,
            "runtime": scenario.runtime,
            "bundle": "factory",
            "bundle_scope": "factory-per-process",
            "vm_count": scenario.vm_count,
            "process_count": scenario.vm_count,
            "through": through.replace("-", "_"),
            "scheduler": {
                "per_vm_total": 1,
                "per_vm_online": 1,
                "start_order": (
                    "sequential-ready-barrier"
                    if scenario.topology == "separate-sequential"
                    else "concurrent-ready-barrier"
                ),
                "call_order": (
                    "sequential-round-robin"
                    if scenario.topology == "separate-sequential"
                    else "concurrent-broadcast"
                ),
            },
            "timings_us": {
                "boundaries": timings,
                "per_child_boundaries": {
                    phase: {
                        str(row["child_index"]): row["elapsed_us"] for row in rows
                    }
                    for phase, rows in boundaries.items()
                },
            },
            "counter_classification": (
                "exact per-child isolated tier assertion"
                if scenario.runtime == "minimal"
                else "observational per child; OTP boot and background work may contribute"
            ),
            "counters": aggregate_child_counters(boundaries),
            "child_boundaries": boundaries,
            "internal_steps": steps,
        }
        measured = {"wall_ms": terminal_wall_ms, "subject": population}
        if sample_resources:
            measured["resources"] = aggregate_population_resources(child_resources)
            measured["child_resources"] = child_resources
            measured["coordinator"] = {
                "resources": coordinator_resources,
                "work": rusage_delta(usage_started, usage_terminal),
                "resource_sample_span_us": sampled_us,
                "included_in_population": False,
            }
        return measured
    finally:
        terminate_process_group(children, process_group)


def run_coordinator_subject(
    executable: pathlib.Path,
    scenario: Scenario,
    through: str,
    timeout: float,
    env: Mapping[str, str],
    *,
    sample_resources: bool = False,
) -> dict[str, Any]:
    command = coordinator_command(
        executable,
        scenario,
        through,
        timeout,
        sample_resources=sample_resources,
    )
    phase_count = TERMINAL_SEQUENCE[through] + 3
    completed = subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout * phase_count,
    )
    if completed.returncode != 0:
        raise ValueError(
            f"coordinator exited {completed.returncode}: {completed.stderr.strip()}"
        )
    lines = [line for line in completed.stdout.splitlines() if line.strip()]
    if len(lines) != 1:
        raise ValueError(f"coordinator emitted {len(lines)} nonempty stdout lines")
    try:
        measured = json.loads(lines[0])
    except json.JSONDecodeError as error:
        raise ValueError(f"coordinator emitted malformed JSON: {error}") from error
    subject = measured.get("subject", {})
    expected = {
        "topology": scenario.topology,
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": "factory",
        "vm_count": scenario.vm_count,
        "through": through.replace("-", "_"),
    }
    for field, value in expected.items():
        if subject.get(field) != value:
            raise ValueError(f"coordinator subject {field} mismatch")
    if sample_resources and (
        "resources" not in measured or "coordinator" not in measured
    ):
        raise ValueError("coordinator omitted requested resource evidence")
    return measured


def coordinator_arguments(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="internal multi-process coordinator")
    parser.add_argument("--executable", required=True, type=pathlib.Path)
    parser.add_argument("--execution", required=True, choices=EXECUTIONS)
    parser.add_argument("--runtime", required=True, choices=RUNTIMES)
    parser.add_argument(
        "--topology", required=True, choices=PROCESS_TOPOLOGIES[1:]
    )
    parser.add_argument("--process-count", required=True, type=positive_integer)
    parser.add_argument("--through", required=True, choices=PHASES)
    parser.add_argument("--timeout", required=True, type=float)
    parser.add_argument("--sample-resources", action="store_true")
    return parser.parse_args(argv)


def coordinator_main(argv: Sequence[str]) -> int:
    args = coordinator_arguments(argv)
    scenario = Scenario(
        args.execution,
        args.runtime,
        "factory",
        args.process_count,
        args.topology,
    )
    try:
        measured = run_process_population(
            args.executable,
            scenario,
            args.through,
            args.timeout,
            detached_runtime_env(),
            sample_resources=args.sample_resources,
        )
    except (OSError, subprocess.TimeoutExpired, ValueError) as error:
        print(f"perf-aot-multivm coordinator: {error}", file=sys.stderr)
        return 2
    print(json.dumps(measured, sort_keys=True))
    return 0


def load_cold_start_report_module() -> Any:
    path = ROOT / "scripts/perf_cold_start_report.py"
    spec = importlib.util.spec_from_file_location("perf_cold_start_report", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def kill_and_reap(process: subprocess.Popen[str]) -> None:
    try:
        process.kill()
    except ProcessLookupError:
        pass
    finally:
        for stream in (process.stdin, process.stdout, process.stderr):
            if stream is not None:
                with contextlib.suppress(OSError, ValueError):
                    stream.close()
        process.wait()


def run_subject(
    executables: Mapping[str, pathlib.Path],
    scenario: Scenario,
    through: str,
    timeout: float,
    env: Mapping[str, str],
    *,
    hold: bool = False,
    log_path: pathlib.Path | None = None,
    ready_native_definition: ReadyNativeDefinition | None = None,
) -> dict[str, Any]:
    command = subject_command(
        executables,
        scenario,
        through,
        hold=hold,
        ready_native_definition=ready_native_definition,
    )
    subject_env = dict(env)
    if log_path is not None:
        log_path.unlink(missing_ok=True)
        subject_env.update(
            {
                "DREAM_LOG": (
                    "dreamvm_code_server::load=trace,"
                    f"{READY_BOUNDARY_TARGET}=trace"
                ),
                "DREAM_LOG_FORMAT": "json",
                "DREAM_LOG_FILE": os.fspath(log_path),
            }
        )
    started = time.monotonic_ns()
    if not hold:
        completed = subprocess.run(
            command,
            cwd=ROOT,
            env=subject_env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
        elapsed_ms = (time.monotonic_ns() - started) / 1_000_000
        if completed.returncode != 0:
            raise ValueError(
                f"subject exited {completed.returncode}: {completed.stderr.strip()}"
            )
        lines = [line for line in completed.stdout.splitlines() if line.strip()]
        if len(lines) != 1:
            raise ValueError(f"subject emitted {len(lines)} nonempty stdout lines")
        return {
            "wall_ms": elapsed_ms,
            "subject": decode_subject_line(
                lines[0], scenario, through, ready_native_definition
            ),
        }

    process = subprocess.Popen(
        command,
        cwd=ROOT,
        env=subject_env,
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert process.stdin is not None and process.stdout is not None
    try:
        ready, _, _ = select.select([process.stdout], [], [], timeout)
        if not ready:
            raise ValueError("held subject timed out before its boundary")
        line = process.stdout.readline()
        elapsed_ms = (time.monotonic_ns() - started) / 1_000_000
        payload = decode_subject_line(
            line, scenario, through, ready_native_definition
        )
        resources = proc_resources(process.pid)
        process.stdin.write("\n")
        process.stdin.flush()
        _, stderr = process.communicate(timeout=timeout)
        if process.returncode != 0:
            raise ValueError(
                f"held subject exited {process.returncode}: {stderr.strip()}"
            )
        return {"wall_ms": elapsed_ms, "subject": payload, "resources": resources}
    except BaseException:
        kill_and_reap(process)
        raise


def scenario_order(
    executions: Sequence[str],
    runtimes: Sequence[str],
    bundles: Sequence[str],
    vm_counts: Sequence[int],
    repetition: int,
    topologies: Sequence[str] = ("in-process",),
) -> list[Scenario]:
    def rotated(values: Sequence[Any], offset: int) -> list[Any]:
        ordered_values = list(values)
        if not ordered_values:
            return []
        position = offset % len(ordered_values)
        return ordered_values[position:] + ordered_values[:position]

    ordered: list[Scenario] = []
    offset = repetition - 1
    for runtime in rotated(runtimes, offset):
        for topology in rotated(topologies, offset):
            topology_bundles = bundles if topology == "in-process" else ("factory",)
            for bundle in rotated(topology_bundles, offset):
                for vm_count in rotated(vm_counts, offset):
                    modes = rotated(executions, offset)
                    ordered.extend(
                        Scenario(mode, runtime, bundle, vm_count, topology)
                        for mode in modes
                    )
    return ordered


LOADER_MATCH_FIELDS = (
    "_module_populations",
    "_record_populations",
    "module_population_sha256",
    "record_population_sha256",
    "resolved_modules",
    "prepared_modules",
    "published_generations",
    "unique_modules",
    "unique_resolved_modules",
    "unique_published_modules",
)


def loader_signature(diagnostics: Mapping[str, Any]) -> dict[str, Any]:
    missing = [field for field in LOADER_MATCH_FIELDS if field not in diagnostics]
    if missing:
        raise ValueError(f"loader diagnostics omitted matched fields: {missing}")
    return {field: diagnostics[field] for field in LOADER_MATCH_FIELDS}


def validate_matched_loader_runs(
    rows: Sequence[Mapping[str, Any]], executions: Sequence[str]
) -> dict[str, Any]:
    grouped: dict[str, list[Mapping[str, Any]]] = defaultdict(list)
    for row in rows:
        grouped[str(row["match_key"])].append(row)
    for key, matched in grouped.items():
        observed = {str(row["execution"]) for row in matched}
        if observed != set(executions):
            raise ValueError(
                f"loader matched scenario {key} has executions {sorted(observed)}, "
                f"expected {sorted(executions)}"
            )
        signatures = [loader_signature(row["diagnostics"]) for row in matched]
        if any(signature != signatures[0] for signature in signatures[1:]):
            raise ValueError(f"loader population or digest mismatch for {key}")
    return {
        "classification": "hard matched-scenario gate",
        "matched_groups": len(grouped),
        "fields": list(LOADER_MATCH_FIELDS),
    }


def validate_ready_loader_capture(
    text: str, scenario: Scenario, subject: Mapping[str, Any]
) -> dict[str, Any]:
    if subject.get("through") != "ready":
        raise ValueError("loader capture subject did not stop at ready")
    events: list[tuple[int, dict[str, Any]]] = []
    for line_number, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError as error:
            raise ValueError(
                f"loader capture line {line_number} is malformed JSON: {error}"
            ) from error
        if not isinstance(event, dict):
            raise ValueError(f"loader capture line {line_number} is not an object")
        events.append((line_number, event))
    markers = [
        (index, line_number, event)
        for index, (line_number, event) in enumerate(events)
        if event.get("target") == READY_BOUNDARY_TARGET
    ]
    if len(markers) != 1:
        raise ValueError(
            f"loader capture has {len(markers)} ready boundary markers, expected one"
        )
    marker_index, line_number, marker = markers[0]
    if marker_index != len(events) - 1:
        raise ValueError(
            f"loader capture has records after the ready boundary marker on line {line_number}"
        )
    fields = marker.get("fields")
    if not isinstance(fields, dict):
        raise ValueError("ready boundary marker has no fields object")
    expected = {
        "message": READY_BOUNDARY_MESSAGE,
        "schema_version": 1,
        "phase": "ready",
        "pid": subject.get("pid"),
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": scenario.bundle,
        "vm_count": scenario.vm_count,
        "elapsed_us": subject.get("timings_us", {})
        .get("boundaries", {})
        .get("ready"),
    }
    ready_counters = subject.get("counters", {}).get("ready")
    if not isinstance(ready_counters, dict):
        raise ValueError("loader capture subject omitted its ready counter snapshot")
    expected.update(ready_counters)
    ready_native_definition = subject.get("ready_native_definition")
    if ready_native_definition is not None:
        selector = ready_native_definition["selector"]
        snapshot = ready_native_definition["snapshot"]
        expected.update(
            {
                "ready_native_raw_beam_sha256": selector["raw_beam_sha256"],
                "ready_native_entry_label": selector["entry_label"],
                "ready_native_role": selector["role"],
                "ready_native_site_counts_zero": True,
                **{
                    f"ready_native_{field}": snapshot[field]
                    for field in READY_NATIVE_DEFINITION_COUNTER_FIELDS
                },
            }
        )
    for field, value in expected.items():
        if fields.get(field) != value:
            raise ValueError(
                f"ready boundary marker {field} mismatch: "
                f"{fields.get(field)!r} != {value!r}"
            )
    boundary = {
        "target": READY_BOUNDARY_TARGET,
        "message": READY_BOUNDARY_MESSAGE,
        "line": line_number,
        "pid": fields["pid"],
        "elapsed_us": fields["elapsed_us"],
        "counters": {field: fields[field] for field in COUNTER_FIELDS},
    }
    if ready_native_definition is not None:
        boundary["ready_native_definition"] = ready_native_definition
    return boundary


def parse_ready_loader_diagnostics(text: str) -> dict[str, Any]:
    has_loader_records = any(
        isinstance(event, dict)
        and event.get("target") == "dreamvm_code_server::load"
        for event in (json.loads(line) for line in text.splitlines() if line.strip())
    )
    if has_loader_records:
        return load_cold_start_report_module().parse_boot_diagnostics(text)
    empty_population = sha256_bytes(b"[]")
    return {
        "prepared_modules": 0,
        "unique_modules": 0,
        "resolved_modules": 0,
        "unique_resolved_modules": 0,
        "published_generations": 0,
        "unique_published_modules": 0,
        "module_population_sha256": {
            "resolved": empty_population,
            "prepared": empty_population,
            "published": empty_population,
        },
        "record_population_sha256": {
            "resolved": empty_population,
            "embedded_reads": empty_population,
        },
        "resolved_sources": {},
        "compression_counts": {},
        "bytes": {
            "resolved": 0,
            "archive_compressed": 0,
            "archive_uncompressed": 0,
        },
        "admission_counts": {
            "accepted": 0,
            "raw_fallback": 0,
            "not_considered": 0,
        },
        "fallback_reasons": {},
        "timings_us": {
            "resolve": 0.0,
            "archive_read": 0.0,
            "parse": 0.0,
            "lower": 0.0,
            "prepare": 0.0,
            "publish": 0.0,
        },
        "_module_populations": {"resolved": [], "prepared": [], "published": []},
        "_record_populations": {"resolved": [], "embedded_reads": []},
    }


def capture_ready_loader_resource(
    executables: Mapping[str, pathlib.Path],
    scenario: Scenario,
    timeout: float,
    env: Mapping[str, str],
    log_path: pathlib.Path,
    ready_native_definition: ReadyNativeDefinition | None = None,
) -> dict[str, Any]:
    measured = run_subject(
        executables,
        scenario,
        "ready",
        timeout,
        env,
        hold=True,
        log_path=log_path,
        ready_native_definition=ready_native_definition,
    )
    text = log_path.read_text(encoding="utf-8")
    boundary = validate_ready_loader_capture(text, scenario, measured["subject"])
    diagnostics = parse_ready_loader_diagnostics(text)
    return {**measured, "boundary": boundary, "diagnostics": diagnostics}


def parse_perf_stat(path: pathlib.Path) -> dict[str, Any]:
    return load_cold_start_report_module().parse_perf_stat(
        path.read_text(encoding="utf-8")
    )


def perf_subject(
    command: Sequence[str],
    repetitions: int,
    output: pathlib.Path,
    env: Mapping[str, str],
) -> dict[str, Any]:
    perf = perf_stat_command(command, repetitions, output)
    completed = subprocess.run(
        perf,
        cwd=ROOT,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if completed.returncode != 0:
        raise ValueError(f"perf stat exited {completed.returncode}")
    parsed = parse_perf_stat(output)
    parsed["raw_path"] = os.fspath(output)
    parsed["raw_sha256"] = sha256_file(output)
    return parsed


def perf_stat_command(
    command: Sequence[str], repetitions: int, output: pathlib.Path
) -> list[str]:
    return [
        "perf",
        "stat",
        "-x,",
        "-r",
        str(repetitions),
        "-e",
        "instructions:u,cycles:u,task-clock:u",
        "-o",
        os.fspath(output),
        "--",
        *command,
    ]


def artifact_inventory(path: pathlib.Path) -> dict[str, Any]:
    return {
        "path": os.fspath(path),
        "bytes": path.stat().st_size,
        "sha256": sha256_file(path),
    }


def generated_archive_provenance(eject: pathlib.Path) -> dict[str, Any]:
    application = eject / ".dreamvm/applications/aot_probe-1.0.0.zip"
    runtime = eject / ".dreamvm/runtime/otp.zip"
    for label, path in (("application", application), ("OTP runtime", runtime)):
        if not path.is_file():
            raise ValueError(f"generated {label} archive is missing: {path}")
    return {
        "fixture": artifact_inventory(FIXTURE),
        "application": {
            "identity": {"name": "aot_probe", "version": "1.0.0"},
            "archive": artifact_inventory(application),
        },
        "runtime_by_profile": {
            "minimal": {
                "identity": "minimal",
                "archive": None,
                "absence": "the minimal runtime does not load a runtime archive",
            },
            "otp": {
                "identity": "otp",
                "archive": artifact_inventory(runtime),
            },
        },
    }


def git_source_state() -> dict[str, Any]:
    diff = subprocess.run(
        ["git", "diff", "--binary", "HEAD"],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
    ).stdout
    untracked_output = subprocess.run(
        ["git", "ls-files", "--others", "--exclude-standard", "-z"],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
    ).stdout
    untracked = []
    for encoded in (value for value in untracked_output.split(b"\0") if value):
        relative = pathlib.Path(os.fsdecode(encoded))
        inventory = artifact_inventory(ROOT / relative)
        inventory["path"] = relative.as_posix()
        untracked.append(inventory)
    return {
        "revision": command_output(["git", "rev-parse", "HEAD"]),
        "dirty": bool(command_output(["git", "status", "--porcelain"])),
        "tracked_diff": {"bytes": len(diff), "sha256": sha256_bytes(diff)},
        "untracked": untracked,
    }


def cli_binding(dreamvm: pathlib.Path) -> dict[str, Any]:
    return {
        "schema_version": 1,
        "source": git_source_state(),
        "inputs": {
            "fixture": artifact_inventory(FIXTURE),
            "subject_main": artifact_inventory(SUBJECT_MAIN),
        },
        "toolchain": {
            "rustc_verbose": command_output(["rustc", "-vV"]),
            "cargo": command_output(["cargo", "--version"]),
        },
        "build": {"target_triple": BASELINE_TARGET, "profile": BUILD_PROFILE},
        "cli": artifact_inventory(dreamvm),
    }


def cli_binding_path(dreamvm: pathlib.Path) -> pathlib.Path:
    return dreamvm.with_name(dreamvm.name + CLI_BINDING_SUFFIX)


def write_json(path: pathlib.Path, payload: Mapping[str, Any]) -> None:
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path: pathlib.Path, label: str) -> dict[str, Any]:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"{label} is unavailable or malformed: {path}: {error}") from error
    if not isinstance(payload, dict):
        raise ValueError(f"{label} must contain a JSON object: {path}")
    return payload


def require_exact_binding(
    retained: Mapping[str, Any], current: Mapping[str, Any], label: str
) -> None:
    if retained != current:
        raise ValueError(
            f"{label} does not match the current source, toolchain, or artifacts; "
            "rebuild without --reuse-generated or --skip-cli-build"
        )


def generated_input_inventory(eject: pathlib.Path) -> dict[str, Any]:
    artifact_root = eject / ".dreamvm/aot"
    return {
        "archives": generated_archive_provenance(eject),
        "cargo_lock": artifact_inventory(eject / "Cargo.lock"),
        "cargo_manifest": artifact_inventory(eject / "Cargo.toml"),
        "build_script": artifact_inventory(eject / "build.rs"),
        "subject_main": artifact_inventory(eject / "src/main.rs"),
        "source_bundle_identity": artifact_inventory(
            eject / ".dreamvm/source/.bundle-sha256"
        ),
        "aot_catalog": artifact_inventory(artifact_root / "catalog.rs"),
        "aot_link_plan": artifact_inventory(artifact_root / "link-plan.txt"),
        "aot_provenance": artifact_inventory(artifact_root / "provenance.bin"),
        "aot_manifests": [
            artifact_inventory(path)
            for path in sorted((artifact_root / "manifests").glob("*.manifest"))
        ],
        "aot_objects": [
            artifact_inventory(path)
            for path in sorted((artifact_root / "objects").glob("*.o"))
        ],
    }


def subject_binding(
    cli: Mapping[str, Any],
    eject: pathlib.Path,
    executables: Mapping[str, pathlib.Path],
) -> dict[str, Any]:
    return {
        "schema_version": 1,
        "cli_binding": dict(cli),
        "generated_inputs": generated_input_inventory(eject),
        "subjects": {
            "aot": artifact_inventory(executables["aot"]),
            "fallback": artifact_inventory(executables["dynamic"]),
        },
    }


def ready_native_definition_scenario(args: argparse.Namespace) -> Scenario:
    dimensions = {
        "execution mode": args.execution_modes,
        "runtime profile": args.runtime_profiles,
        "bundle strategy": args.bundle_strategies,
        "VM count": args.vm_counts,
        "process topology": args.process_topologies,
    }
    multiple = [name for name, values in dimensions.items() if len(values) != 1]
    if multiple:
        raise ValueError(
            "ready native-definition observation requires exactly one "
            + ", ".join(multiple)
        )
    if args.process_topologies != ("in-process",):
        raise ValueError("ready native-definition observation is in-process only")
    return Scenario(
        args.execution_modes[0],
        args.runtime_profiles[0],
        args.bundle_strategies[0],
        args.vm_counts[0],
    )


def arguments(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=pathlib.Path)
    parser.add_argument("--work-root", type=pathlib.Path)
    parser.add_argument("--vm-counts", type=csv_positive_integers, default=(1,))
    parser.add_argument(
        "--execution-modes",
        type=lambda value: csv_choices(value, EXECUTIONS),
        default=EXECUTIONS,
    )
    parser.add_argument(
        "--runtime-profiles",
        type=lambda value: csv_choices(value, RUNTIMES),
        default=RUNTIMES,
    )
    parser.add_argument(
        "--bundle-strategies",
        type=lambda value: csv_choices(value, BUNDLES),
        default=("clone",),
    )
    parser.add_argument(
        "--process-topologies",
        type=lambda value: csv_choices(value, PROCESS_TOPOLOGIES),
        default=("in-process",),
    )
    parser.add_argument(
        "--perf-phases",
        type=lambda value: csv_choices(value, PHASES),
        default=("ready", "jit-trigger", "warm-call"),
    )
    parser.add_argument("--wall-repetitions", type=positive_integer, default=1)
    parser.add_argument("--resource-repetitions", type=positive_integer, default=1)
    parser.add_argument("--perf-repetitions", type=positive_integer, default=1)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--skip-perf", action="store_true")
    parser.add_argument("--skip-resources", action="store_true")
    parser.add_argument("--reuse-generated", action="store_true")
    parser.add_argument("--skip-cli-build", action="store_true")
    parser.add_argument(
        "--ready-native-definition",
        type=ready_native_definition,
        metavar="RAW_BEAM_SHA256:ENTRY_LABEL:ROLE",
        help=(
            "run one exact-definition Ready diagnostic instead of the performance "
            "matrix; requires one selected in-process scenario"
        ),
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] = sys.argv[1:]) -> int:
    if argv and argv[0] == "__coordinate":
        return coordinator_main(argv[1:])
    args = arguments(argv)
    if sys.platform != "linux":
        fail("the generated multi-VM lane currently requires Linux")
    required = ["cargo", "git", "mise"]
    if not args.skip_perf and args.ready_native_definition is None:
        required.append("perf")
    for command in required:
        if shutil.which(command) is None:
            fail(f"required command not found: {command}")
    if not FIXTURE.is_file() or not SUBJECT_MAIN.is_file():
        fail("committed rec_mutual fixture or subject template is missing")

    target = cargo_target_dir()
    default_root = target / "perf-aot-multivm"
    try:
        work_root = owned_work_root(args.work_root or default_root / "work", target)
    except ValueError as error:
        fail(str(error))
    default_report = (
        default_root / "ready-native-definition-report.json"
        if args.ready_native_definition is not None
        else default_root / "report.json"
    )
    report_path = (args.report or default_report).resolve()
    for output_path in (work_root, report_path):
        if any(
            (parent / ".git").exists()
            and ((parent / "crates/dreamvm").is_dir()
                 or (parent / "crates/erly-symbols").is_dir())
            for parent in output_path.resolve().parents
        ):
            fail(
                "performance work and reports must be outside DREAM and erly "
                "checkouts; set an external CARGO_TARGET_DIR and --report"
            )
    if not args.reuse_generated:
        work_root = reset_owned_work_root(work_root, target)
    work_root.mkdir(parents=True, exist_ok=True)
    manifest = prepare_fixture(work_root)
    dreamvm = target / "release/dreamvm"
    if not args.skip_cli_build:
        print("perf-aot-multivm: building release dreamvm-cli", file=sys.stderr)
        run(["cargo", "build", "--release", "-p", "dreamvm-cli"])
    if not os.access(dreamvm, os.X_OK):
        fail(f"release CLI not found or not executable: {dreamvm}")
    current_cli_binding = cli_binding(dreamvm)
    cli_manifest = cli_binding_path(dreamvm)
    if args.skip_cli_build:
        try:
            require_exact_binding(
                read_json(cli_manifest, "release CLI provenance"),
                current_cli_binding,
                "release CLI provenance",
            )
        except ValueError as error:
            fail(str(error))
    else:
        write_json(cli_manifest, current_cli_binding)

    eject = work_root / "generated"
    aot = work_root / "aot-multivm-subject"
    fallback = work_root / "fallback-multivm-subject"
    if args.reuse_generated:
        if not os.access(aot, os.X_OK) or not os.access(fallback, os.X_OK):
            fail("--reuse-generated requires both retained subject executables")
        executables = {"aot": aot, "dynamic": fallback, "interpreter": fallback}
        build = {
            "target_triple": BASELINE_TARGET,
            "profile": BUILD_PROFILE,
            "generated_eject_ms": None,
            "aot_subject_clean_release_build_ms": None,
            "fallback_subject_incremental_release_build_ms": None,
        }
    else:
        print("perf-aot-multivm: assembling measurement subjects", file=sys.stderr)
        executables, build = build_subjects(dreamvm, manifest, eject, work_root)
    reuse_manifest = work_root / REUSE_MANIFEST
    current_subject_binding = subject_binding(current_cli_binding, eject, executables)
    if args.reuse_generated:
        try:
            retained_subject_binding = read_json(
                reuse_manifest, "generated-subject provenance"
            )
            require_exact_binding(
                retained_subject_binding,
                current_subject_binding,
                "generated-subject provenance",
            )
        except ValueError as error:
            fail(str(error))
        bound_subject_binding = retained_subject_binding
    else:
        write_json(reuse_manifest, current_subject_binding)
        bound_subject_binding = current_subject_binding

    generated_env = detached_runtime_env()
    if args.ready_native_definition is not None:
        try:
            scenario = ready_native_definition_scenario(args)
        except ValueError as error:
            fail(str(error))
        diagnostic_root = work_root / "diagnostics"
        diagnostic_root.mkdir(exist_ok=True)
        log_path = (
            diagnostic_root
            / f"ready-native-{args.ready_native_definition.slug}.jsonl"
        )
        print(
            f"perf-aot-multivm: ready native definition {scenario.key}",
            file=sys.stderr,
        )
        try:
            capture = capture_ready_loader_resource(
                executables,
                scenario,
                args.timeout,
                generated_env,
                log_path,
                args.ready_native_definition,
            )
        except (OSError, subprocess.TimeoutExpired, ValueError) as error:
            fail(f"{scenario.key}: {error}")
        report = {
            "schema_version": 1,
            "subject": "generated-aot-multivm-ready-native-definition",
            "generated_at_utc": time.strftime(
                "%Y-%m-%dT%H:%M:%SZ", time.gmtime()
            ),
            "source": bound_subject_binding["cli_binding"]["source"],
            "configuration": {
                "scenario": scenario.key,
                "through": "ready",
                "selector": args.ready_native_definition._asdict(),
                "scheduler_topology_per_vm": {"total": 1, "online": 1},
            },
            "build": build,
            "bound_provenance": {
                "manifest": artifact_inventory(reuse_manifest),
                "binding": bound_subject_binding,
            },
            "artifacts": {
                "aot": artifact_inventory(executables["aot"]),
                "fallback": artifact_inventory(executables["dynamic"]),
                "generated_archives": generated_archive_provenance(eject),
            },
            "run": {
                "log_path": os.fspath(log_path),
                "log_sha256": sha256_file(log_path),
                **capture,
            },
            "limitations": [
                "This is definition-attribution evidence, not performance evidence.",
                "The impossible source-site selector must keep every callsite and body counter at zero.",
                "OTP Ready work can execute one selected definition many times; the snapshot is cumulative through the terminal marker.",
            ],
        }
        write_json(report_path, report)
        print(f"perf-aot-multivm: wrote {report_path}", file=sys.stderr)
        print(
            json.dumps(
                {
                    "report": os.fspath(report_path),
                    "scenario": scenario.key,
                    "selector": args.ready_native_definition._asdict(),
                },
                sort_keys=True,
            )
        )
        return 0

    wall_runs = []
    sequence = 0
    for repetition in range(1, args.wall_repetitions + 1):
        for scenario in scenario_order(
            args.execution_modes,
            args.runtime_profiles,
            args.bundle_strategies,
            args.vm_counts,
            repetition,
            args.process_topologies,
        ):
            sequence += 1
            print(f"perf-aot-multivm: wall {scenario.key}", file=sys.stderr)
            try:
                if scenario.topology == "in-process":
                    measured = run_subject(
                        executables,
                        scenario,
                        "warm-call",
                        args.timeout,
                        generated_env,
                    )
                else:
                    measured = run_coordinator_subject(
                        executables[scenario.execution],
                        scenario,
                        "warm-call",
                        args.timeout,
                        generated_env,
                    )
            except (OSError, subprocess.TimeoutExpired, ValueError) as error:
                fail(f"{scenario.key}: {error}")
            wall_runs.append(
                {"sequence": sequence, "repetition": repetition, **measured}
            )

    resource_runs = []
    loader_runs = []
    loader_gate = None
    if not args.skip_resources:
        diagnostic_root = work_root / "diagnostics"
        diagnostic_root.mkdir(exist_ok=True)
        for repetition in range(1, args.resource_repetitions + 1):
            for scenario in scenario_order(
                args.execution_modes,
                args.runtime_profiles,
                args.bundle_strategies,
                args.vm_counts,
                repetition,
                args.process_topologies,
            ):
                slug = scenario.key.replace("/", "-")
                log_path = diagnostic_root / f"r{repetition}-{slug}.jsonl"
                print(
                    f"perf-aot-multivm: resources r{repetition} {scenario.key}",
                    file=sys.stderr,
                )
                try:
                    if scenario.topology == "in-process":
                        measured = run_subject(
                            executables,
                            scenario,
                            "warm-call",
                            args.timeout,
                            generated_env,
                            hold=True,
                        )
                        loader_capture = capture_ready_loader_resource(
                            executables,
                            scenario,
                            args.timeout,
                            generated_env,
                            log_path,
                        )
                    else:
                        measured = run_coordinator_subject(
                            executables[scenario.execution],
                            scenario,
                            "warm-call",
                            args.timeout,
                            generated_env,
                            sample_resources=True,
                        )
                        loader_capture = None
                except (OSError, subprocess.TimeoutExpired, ValueError) as error:
                    fail(f"{scenario.key}: {error}")
                match_key = (
                    f"{scenario.runtime}/{scenario.bundle}/vms-{scenario.vm_count}"
                )
                resource_runs.append(
                    {
                        "scenario": scenario.key,
                        "repetition": repetition,
                        "wall_ms": measured["wall_ms"],
                        "resources": measured["resources"],
                        "child_resources": measured.get("child_resources"),
                        "coordinator": measured.get("coordinator"),
                    }
                )
                if loader_capture is not None:
                    loader_runs.append(
                        {
                            "scenario": scenario.key,
                            "match_key": match_key,
                            "execution": scenario.execution,
                            "repetition": repetition,
                            "log_path": os.fspath(log_path),
                            "log_sha256": sha256_file(log_path),
                            "wall_ms": loader_capture["wall_ms"],
                            "resources": loader_capture["resources"],
                            "subject": loader_capture["subject"],
                            "boundary": loader_capture["boundary"],
                            "diagnostics": loader_capture["diagnostics"],
                        }
                    )
        if loader_runs:
            try:
                loader_gate = validate_matched_loader_runs(
                    loader_runs, args.execution_modes
                )
            except ValueError as error:
                fail(str(error))

    perf_runs = []
    if not args.skip_perf:
        perf_root = work_root / "perf"
        perf_root.mkdir(exist_ok=True)
        for scenario in scenario_order(
            args.execution_modes,
            args.runtime_profiles,
            args.bundle_strategies,
            args.vm_counts,
            1,
            args.process_topologies,
        ):
            for phase in args.perf_phases:
                slug = f"{scenario.key.replace('/', '-')}-{phase}.csv"
                print(f"perf-aot-multivm: perf {scenario.key}/{phase}", file=sys.stderr)
                try:
                    measured_command = (
                        subject_command(executables, scenario, phase)
                        if scenario.topology == "in-process"
                        else coordinator_command(
                            executables[scenario.execution],
                            scenario,
                            phase,
                            args.timeout,
                        )
                    )
                    measured = perf_subject(
                        measured_command,
                        args.perf_repetitions,
                        perf_root / slug,
                        generated_env,
                    )
                except (OSError, ValueError) as error:
                    fail(f"{scenario.key}/{phase}: {error}")
                perf_runs.append(
                    {
                        "scenario": scenario.key,
                        "through": phase,
                        "repetitions": args.perf_repetitions,
                        "events": measured,
                    }
                )

    grouped: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in wall_runs:
        subject = row["subject"]
        key = (
            f"{subject.get('topology', 'in-process')}/"
            f"{subject['execution']}/{subject['runtime']}/"
            f"{subject['bundle']}/vms-{subject['vm_count']}"
        )
        grouped[key].append(row)
    wall_summaries = {}
    for key, rows in grouped.items():
        boundaries = {}
        for phase in (name.replace("-", "_") for name in PHASES):
            boundaries[phase] = summarize(
                [row["subject"]["timings_us"]["boundaries"][phase] for row in rows]
            )
        wall_summaries[key] = {
            "process_ms": summarize([row["wall_ms"] for row in rows]),
            "subject_cumulative_us": boundaries,
        }

    grouped_resources: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in resource_runs:
        grouped_resources[row["scenario"]].append(row)
    resource_summaries = {}
    for key, rows in grouped_resources.items():
        fields = rows[0]["resources"]
        resource_summaries[key] = {
            "wall_ms": summarize([row["wall_ms"] for row in rows]),
            "resources": {
                field: summarize([row["resources"][field] for row in rows])
                for field in fields
            },
        }

    report = {
        "schema_version": 3,
        "subject": "generated-aot-multivm-threshold-ladder",
        "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "source": bound_subject_binding["cli_binding"]["source"],
        "toolchain": {
            "rustc": command_output(["rustc", "--version"]),
            "cargo": command_output(["cargo", "--version"]),
            "perf": None if args.skip_perf else command_output(["perf", "version"]),
        },
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "load_average_before_report": list(os.getloadavg()),
        },
        "configuration": {
            "execution_modes": list(args.execution_modes),
            "runtime_profiles": list(args.runtime_profiles),
            "bundle_strategies": list(args.bundle_strategies),
            "process_topologies": list(args.process_topologies),
            "vm_counts": list(args.vm_counts),
            "wall_repetitions": args.wall_repetitions,
            "resource_repetitions": (
                0 if args.skip_resources else args.resource_repetitions
            ),
            "perf_repetitions": 0 if args.skip_perf else args.perf_repetitions,
            "perf_phases": [] if args.skip_perf else list(args.perf_phases),
            "terminal_wall_phase": "warm-call",
            "terminal_resource_phase": "warm-call",
            "loader_capture_phase": "ready",
            "threshold_argument": 2,
            "threshold_answer": 1,
            "warm_argument": 20,
            "warm_answer": 6765,
            "scheduler_topology_per_vm": {"total": 1, "online": 1},
        },
        "build": build,
        "bound_provenance": {
            "manifest": artifact_inventory(reuse_manifest),
            "binding": bound_subject_binding,
        },
        "artifacts": {
            "aot": artifact_inventory(executables["aot"]),
            "fallback": artifact_inventory(executables["dynamic"]),
            "generated_archives": generated_archive_provenance(eject),
        },
        "wall_runs": wall_runs,
        "wall_summaries": wall_summaries,
        "resource_runs": resource_runs,
        "resource_summaries": resource_summaries,
        "loader_runs": loader_runs,
        "loader_match_gate": loader_gate,
        "perf_runs": perf_runs,
        "limitations": [
            "AOT remains an internal generated-build implementation detail.",
            "Minimal-runtime counters are exact tier assertions; OTP counters are observational because boot and background work may contribute.",
            "Wall time requires a quiet host; physical counters require at least 99 percent event runtime.",
            "The first executable lane defaults to an N=1 smoke matrix; pass explicit VM counts and repetitions for retained evidence.",
            "The process exits without VM teardown after each measured terminal boundary.",
            "Loader diagnostics and their paired subject report stop at the explicit ready boundary; warm-call resource rows are separate executions.",
            "Separate-process rows always construct one factory bundle per process; there is no cross-process clone case.",
            "Summed PSS is the separate-process population memory authority; summed RSS double-counts shared mappings.",
            "Perf launches the coordinator in command mode so counters inherit into every child and scheduler thread; coordinator work remains included and is reported separately for resource rows.",
        ],
    }
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"perf-aot-multivm: wrote {report_path}", file=sys.stderr)
    print(
        json.dumps(
            {
                "report": os.fspath(report_path),
                "aot_bytes": report["artifacts"]["aot"]["bytes"],
                "fallback_bytes": report["artifacts"]["fallback"]["bytes"],
                "wall_scenarios": len(wall_summaries),
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
