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
import select
import shutil
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from typing import Any, Iterator, Mapping, NamedTuple, NoReturn, Sequence


ROOT = pathlib.Path(__file__).resolve().parent.parent
FIXTURE = ROOT / "crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam"
SUBJECT_MAIN = ROOT / "scripts/fixtures/aot-multivm-probe/main.rs"
BASELINE_TARGET = "x86_64-unknown-linux-gnu"
BUILD_PROFILE = "release"
REUSE_MANIFEST = "reuse-provenance.json"
CLI_BINDING_SUFFIX = ".perf-aot-multivm-provenance.json"
EMPTY_LINK_PLAN = "DREAM_AOT_LINK_PLAN_V1\n"
EMPTY_CATALOG = """// Generated measurement control: no retained static artifacts.
use dreamvm_native_code::StaticArtifactRegistration;

pub(crate) fn linked_artifacts() ->
    &'static [&'static StaticArtifactRegistration]
{
    &[]
}
"""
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
PHASES = ("ready", "first-call", "pre-jit", "jit-trigger", "warm-call")
COUNTER_FIELDS = (
    "static_attempts",
    "static_completions",
    "dynamic_completions",
    "cache_insertions",
)


class Scenario(NamedTuple):
    execution: str
    runtime: str
    bundle: str
    vm_count: int

    @property
    def key(self) -> str:
        return f"{self.execution}/{self.runtime}/{self.bundle}/vms-{self.vm_count}"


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
serde_json = "1"

"""


def install_measurement_subject(eject: pathlib.Path) -> None:
    cargo = eject / "Cargo.toml"
    text = cargo.read_text(encoding="utf-8")
    marker = "[profile.release]\n"
    if marker not in text:
        raise ValueError(f"{cargo} has no release profile marker")
    if "dreamvm-jit-cranelift =" in text:
        raise ValueError(f"{cargo} already has measurement dependencies")
    cargo.write_text(
        text.replace(marker, MEASUREMENT_DEPENDENCIES + marker, 1),
        encoding="utf-8",
    )
    shutil.copyfile(SUBJECT_MAIN, eject / "src/main.rs")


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
    link_plan.write_text(EMPTY_LINK_PLAN, encoding="ascii")
    catalog.write_text(EMPTY_CATALOG, encoding="ascii")
    try:
        yield
    finally:
        link_plan.write_bytes(original_plan)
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
) -> list[str]:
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
    return command


def validate_subject_payload(payload: Any, scenario: Scenario, through: str) -> dict[str, Any]:
    if not isinstance(payload, dict) or payload.get("schema_version") != 1:
        raise ValueError("subject must emit schema version 1")
    expected = {
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": scenario.bundle,
        "vm_count": scenario.vm_count,
        "through": through.replace("-", "_"),
    }
    for field, value in expected.items():
        if payload.get(field) != value:
            raise ValueError(f"subject {field} mismatch: {payload.get(field)!r} != {value!r}")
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
    return payload


def decode_subject_line(line: str, scenario: Scenario, through: str) -> dict[str, Any]:
    try:
        payload = json.loads(line)
    except json.JSONDecodeError as error:
        raise ValueError(f"subject emitted malformed JSON: {error}") from error
    return validate_subject_payload(payload, scenario, through)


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
) -> dict[str, Any]:
    command = subject_command(executables, scenario, through, hold=hold)
    subject_env = dict(env)
    if log_path is not None:
        log_path.unlink(missing_ok=True)
        subject_env.update(
            {
                "DREAM_LOG": "dreamvm_code_server::load=trace",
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
            "subject": decode_subject_line(lines[0], scenario, through),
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
        payload = decode_subject_line(line, scenario, through)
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
        for bundle in rotated(bundles, offset):
            for vm_count in rotated(vm_counts, offset):
                modes = rotated(executions, offset)
                ordered.extend(
                    Scenario(mode, runtime, bundle, vm_count) for mode in modes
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
    completed = subprocess.run(
        [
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
        ],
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
    return parser.parse_args(argv)


def main(argv: Sequence[str] = sys.argv[1:]) -> int:
    args = arguments(argv)
    if sys.platform != "linux":
        fail("the generated multi-VM lane currently requires Linux")
    required = ["cargo", "git", "mise"]
    if not args.skip_perf:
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
    report_path = (args.report or default_root / "report.json").resolve()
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
    wall_runs = []
    sequence = 0
    for repetition in range(1, args.wall_repetitions + 1):
        for scenario in scenario_order(
            args.execution_modes,
            args.runtime_profiles,
            args.bundle_strategies,
            args.vm_counts,
            repetition,
        ):
            sequence += 1
            print(f"perf-aot-multivm: wall {scenario.key}", file=sys.stderr)
            try:
                measured = run_subject(
                    executables,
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
            ):
                slug = scenario.key.replace("/", "-")
                log_path = diagnostic_root / f"r{repetition}-{slug}.jsonl"
                print(
                    f"perf-aot-multivm: resources r{repetition} {scenario.key}",
                    file=sys.stderr,
                )
                try:
                    measured = run_subject(
                        executables,
                        scenario,
                        "warm-call",
                        args.timeout,
                        generated_env,
                        hold=True,
                        log_path=log_path,
                    )
                    diagnostics = (
                        load_cold_start_report_module().parse_boot_diagnostics(
                            log_path.read_text(encoding="utf-8")
                        )
                    )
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
                    }
                )
                loader_runs.append(
                    {
                        "scenario": scenario.key,
                        "match_key": match_key,
                        "execution": scenario.execution,
                        "repetition": repetition,
                        "log_path": os.fspath(log_path),
                        "log_sha256": sha256_file(log_path),
                        "diagnostics": diagnostics,
                    }
                )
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
        ):
            for phase in args.perf_phases:
                slug = f"{scenario.key.replace('/', '-')}-{phase}.csv"
                print(f"perf-aot-multivm: perf {scenario.key}/{phase}", file=sys.stderr)
                try:
                    measured = perf_subject(
                        subject_command(executables, scenario, phase),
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
        "schema_version": 1,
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
            "vm_counts": list(args.vm_counts),
            "wall_repetitions": args.wall_repetitions,
            "resource_repetitions": (
                0 if args.skip_resources else args.resource_repetitions
            ),
            "perf_repetitions": 0 if args.skip_perf else args.perf_repetitions,
            "perf_phases": [] if args.skip_perf else list(args.perf_phases),
            "terminal_wall_phase": "warm-call",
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
