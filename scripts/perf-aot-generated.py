#!/usr/bin/env python3
"""Measure the private generated-executable AOT boundary.

This is maintainer infrastructure, not a supported AOT user workflow. It
assembles one real application through ``dreamvm build --eject``, verifies
retained and typed-bytecode workloads against pinned OTP, and records build,
artifact, startup, resource, and instruction evidence as JSON.
"""

from __future__ import annotations

import argparse
import contextlib
import csv
import hashlib
import json
import os
import pathlib
import platform
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import time
from typing import Any, Iterator, Mapping, NamedTuple, NoReturn, Sequence


ROOT = pathlib.Path(__file__).resolve().parent.parent
FIXTURE_ROOT = ROOT / "crates/dreamvm-test-fixtures/fixtures"
PERF_EVENT = "instructions:u"
BASELINE_TARGET = "x86_64-unknown-linux-gnu"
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


class Workload(NamedTuple):
    name: str
    fixture_name: str
    mfa: str
    arguments: tuple[str, ...]
    boot_arguments: tuple[str, ...]
    expected_answer: str
    boot_answer: str
    execution: str
    classification_evidence: str

    @property
    def fixture(self) -> pathlib.Path:
        return FIXTURE_ROOT / f"{self.fixture_name}.beam"

    @property
    def module(self) -> str:
        return self.mfa.split(":", 1)[0]

    @property
    def function(self) -> str:
        return self.mfa.split(":", 1)[1].split("/", 1)[0]

    def otp_call(self, arguments: Sequence[str]) -> str:
        return f"{self.module}:{self.function}({', '.join(arguments)})"


WORKLOADS = (
    Workload(
        name="retained-mutual-recursion",
        fixture_name="rec_mutual",
        mfa="rec_mutual:mf/1",
        arguments=("40",),
        boot_arguments=("0",),
        expected_answer="102334155",
        boot_answer="0",
        execution="retained-static",
        classification_evidence=(
            "generated static-catalog certification observes retained native "
            "attempts and completions across scheduler slots"
        ),
    ),
    Workload(
        name="typed-fallback-float-loop",
        fixture_name="float_arith",
        mfa="float_arith:fadd_repeat/1",
        arguments=("5000000",),
        boot_arguments=("0",),
        expected_answer="true",
        boot_answer="true",
        execution="typed-bytecode-fallback",
        classification_evidence=(
            "generated static-catalog certification records the entry as "
            "rejected and observes no static native attempt or completion; "
            "float-register instructions are outside dynamic native admission"
        ),
    ),
    Workload(
        name="retained-binary-parse",
        fixture_name="subsys_binparse",
        mfa="subsys_binparse:run/2",
        arguments=("1048576", "200"),
        boot_arguments=("0", "0"),
        expected_answer="{1048576,33816576,4096,4097,1044480}",
        boot_answer="{0,0,0,0,0}",
        execution="retained-static",
        classification_evidence=(
            "generated static-catalog certification observes native bit-match "
            "completion, exact reductions, rollback, and typed fallback"
        ),
    ),
)


def fail(message: str) -> NoReturn:
    raise SystemExit(f"perf-aot-generated: {message}")


def run(
    command: Sequence[os.PathLike[str] | str],
    *,
    cwd: pathlib.Path = ROOT,
    env: dict[str, str] | None = None,
    capture: bool = False,
) -> subprocess.CompletedProcess[str]:
    rendered = [os.fspath(part) for part in command]
    return subprocess.run(
        rendered,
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


def summarize(samples: Sequence[float | int]) -> dict[str, float | int]:
    if not samples:
        raise ValueError("cannot summarize an empty sample set")
    median = statistics.median(samples)
    deviations = [abs(sample - median) for sample in samples]
    return {
        "samples": list(samples),
        "median": median,
        "mad": statistics.median(deviations),
        "minimum": min(samples),
        "maximum": max(samples),
    }


def prepare_fixture(
    work_root: pathlib.Path,
) -> tuple[pathlib.Path, dict[str, pathlib.Path]]:
    input_root = work_root / "input"
    app_root = input_root / "_build/prod/lib/aot_probe"
    ebin = app_root / "ebin"
    ebin.mkdir(parents=True, exist_ok=True)
    fixtures = {}
    for workload in WORKLOADS:
        destination = ebin / workload.fixture.name
        shutil.copyfile(workload.fixture, destination)
        fixtures[workload.fixture_name] = destination
    modules = ", ".join(sorted(fixtures))
    (ebin / "aot_probe.app").write_text(
        f'{{application, aot_probe, [{{vsn, "1.0.0"}}, {{modules, [{modules}]}}]}}.\n',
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
    return manifest, fixtures


def timed_build(
    dreamvm: pathlib.Path,
    manifest: pathlib.Path,
    eject: pathlib.Path,
    executable: pathlib.Path,
    log_path: pathlib.Path,
    *,
    locked: bool,
) -> float:
    command = [
        dreamvm,
        "build",
        "--manifest",
        manifest,
        "--eject",
        eject,
        "--output",
        executable,
    ]
    if locked:
        command.append("--locked")
    started = time.monotonic_ns()
    with log_path.open("wb") as log:
        completed = subprocess.run(
            [os.fspath(part) for part in command],
            cwd=manifest.parent,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    elapsed_ms = (time.monotonic_ns() - started) / 1_000_000
    if completed.returncode != 0:
        fail(f"generated build exited {completed.returncode}; inspect {log_path}")
    return elapsed_ms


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


def build_fallback_control(
    eject: pathlib.Path, executable: pathlib.Path, log_path: pathlib.Path
) -> float:
    started = time.monotonic_ns()
    try:
        with empty_static_artifact_inputs(eject), log_path.open("wb") as log:
            completed = subprocess.run(
                [
                    "cargo",
                    "build",
                    "--release",
                    "--locked",
                    "--target",
                    BASELINE_TARGET,
                ],
                cwd=eject,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            if completed.returncode != 0:
                fail(
                    "generated fallback control build exited "
                    f"{completed.returncode}; inspect {log_path}"
                )
            built = eject / f"target/{BASELINE_TARGET}/release/dreamvm"
            if not os.access(built, os.X_OK):
                fail(f"generated fallback executable is missing: {built}")
            shutil.copy2(built, executable)
    except ValueError as error:
        fail(str(error))
    return (time.monotonic_ns() - started) / 1_000_000


def checked_answer(
    command: Sequence[os.PathLike[str] | str],
    *,
    env: dict[str, str] | None = None,
) -> str:
    completed = run(command, env=env, capture=True)
    lines = [line.strip() for line in completed.stdout.splitlines() if line.strip()]
    if not lines:
        fail(f"command produced no answer: {' '.join(map(os.fspath, command))}")
    return lines[-1]


def generated_run_command(
    executable: pathlib.Path,
    fixture: pathlib.Path,
    workload: Workload,
    arguments: Sequence[str],
) -> list[str]:
    return [
        os.fspath(executable),
        "run",
        os.fspath(fixture),
        workload.mfa,
        *arguments,
    ]


def otp_run_command(
    erl: pathlib.Path,
    fixture_dir: pathlib.Path,
    workload: Workload,
    arguments: Sequence[str],
) -> list[str]:
    expression = f'io:format("~p~n", [{workload.otp_call(arguments)}]), erlang:halt(0).'
    return [
        os.fspath(erl),
        "+S",
        "1:1",
        "+sbwt",
        "none",
        "-noshell",
        "-pa",
        os.fspath(fixture_dir),
        "-eval",
        expression,
    ]


def detached_runtime_env(
    source: Mapping[str, str] | None = None,
) -> dict[str, str]:
    env = dict(os.environ if source is None else source)
    for name in GENERATED_RUNTIME_ENV_VARS:
        env.pop(name, None)
    return env


def parse_proc_startup_resources(stat_text: str, status_text: str) -> dict[str, int]:
    closing_parenthesis = stat_text.rfind(")")
    if closing_parenthesis < 0:
        raise ValueError("process stat has no command terminator")
    fields = stat_text[closing_parenthesis + 2 :].split()
    if len(fields) <= 9:
        raise ValueError("process stat is missing fault fields")
    status = {}
    for line in status_text.splitlines():
        name, separator, value = line.partition(":")
        if separator and name in {"VmRSS", "VmHWM"}:
            parts = value.split()
            if len(parts) != 2 or parts[1] != "kB":
                raise ValueError(f"process status has invalid {name}")
            status[name] = int(parts[0])
    if status.keys() != {"VmRSS", "VmHWM"}:
        raise ValueError("process status is missing VmRSS or VmHWM")
    return {
        "minor_faults": int(fields[7]),
        "major_faults": int(fields[9]),
        "rss_at_ready_kb": status["VmRSS"],
        "max_rss_at_ready_kb": status["VmHWM"],
    }


def proc_startup_resources(pid: int) -> dict[str, int]:
    proc = pathlib.Path("/proc") / str(pid)
    return parse_proc_startup_resources(
        (proc / "stat").read_text(encoding="ascii"),
        (proc / "status").read_text(encoding="ascii"),
    )


def boot_to_ready(
    executable: pathlib.Path,
    socket_dir: pathlib.Path,
    sample: str,
    timeout: float,
    generated_env: Mapping[str, str],
) -> dict[str, float | int]:
    notify_path = socket_dir / f"notify-{sample}.sock"
    receiver = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    receiver.bind(os.fspath(notify_path))
    receiver.settimeout(timeout)
    env = dict(generated_env)
    env["NOTIFY_SOCKET"] = os.fspath(notify_path)
    command = [os.fspath(executable), "erl", "-noshell"]
    with open(os.devnull, "rb") as stdin, open(os.devnull, "wb") as output:
        started = time.monotonic_ns()
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            env=env,
            stdin=stdin,
            stdout=output,
            stderr=output,
        )
        try:
            while True:
                payload = receiver.recv(4096)
                if b"READY=1" in payload:
                    ready_ns = time.monotonic_ns()
                    startup_resources = proc_startup_resources(process.pid)
                    break
        except BaseException:
            process.kill()
            _, status, _ = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
            raise
        finally:
            receiver.close()
            notify_path.unlink(missing_ok=True)
        process.send_signal(signal.SIGTERM)
        _, status, _ = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
    if process.returncode != 0:
        fail(f"boot-to-ready subject exited {process.returncode}")
    return {
        "ready_ms": (ready_ns - started) / 1_000_000,
        **startup_resources,
    }


def parse_perf_stat(path: pathlib.Path) -> dict[str, float | int]:
    values: list[float] = []
    relative_stddev: list[float] = []
    event_runtime: list[float] = []
    with path.open(newline="", encoding="utf-8") as source:
        for row in csv.reader(source):
            if len(row) < 3 or "instructions" not in row[2]:
                continue
            try:
                values.append(float(row[0]))
            except ValueError:
                continue
            if len(row) > 3 and row[3].endswith("%"):
                relative_stddev.append(float(row[3].removesuffix("%")))
            if len(row) > 5:
                try:
                    event_runtime.append(float(row[5]))
                except ValueError:
                    pass
    if not values:
        raise ValueError(f"{path} contains no counted instructions event")
    return {
        "count": round(sum(values)),
        "relative_stddev_percent": max(relative_stddev, default=0.0),
        "event_runtime_percent": min(event_runtime, default=100.0),
    }


def perf_instructions(
    command: Sequence[os.PathLike[str] | str],
    repetitions: int,
    output: pathlib.Path,
    *,
    env: dict[str, str] | None = None,
) -> dict[str, float | int]:
    completed = subprocess.run(
        [
            "perf",
            "stat",
            "-x,",
            "-r",
            str(repetitions),
            "-e",
            PERF_EVENT,
            "-o",
            os.fspath(output),
            "--",
            *[os.fspath(part) for part in command],
        ],
        cwd=ROOT,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if completed.returncode != 0:
        fail(f"perf stat exited {completed.returncode} for {command[0]}")
    try:
        return parse_perf_stat(output)
    except ValueError as error:
        fail(str(error))


def git_metadata() -> dict[str, Any]:
    status = command_output(["git", "status", "--porcelain"])
    return {
        "revision": command_output(["git", "rev-parse", "HEAD"]),
        "dirty": bool(status),
    }


def governor_values() -> list[str]:
    values = set()
    for path in pathlib.Path("/sys/devices/system/cpu").glob(
        "cpu[0-9]*/cpufreq/scaling_governor"
    ):
        try:
            values.add(path.read_text(encoding="ascii").strip())
        except OSError:
            pass
    return sorted(values)


def cpu_model() -> str:
    try:
        for line in pathlib.Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor()


def artifact_inventory(eject: pathlib.Path, executable: pathlib.Path) -> dict[str, Any]:
    objects = sorted((eject / ".dreamvm/aot/objects").rglob("*.o"))
    manifests = sorted((eject / ".dreamvm/aot/manifests").glob("*"))
    application_archives = sorted((eject / ".dreamvm/applications").glob("*.zip"))
    if not objects:
        fail(f"generated build emitted no AOT objects under {eject}")
    if not executable.is_file():
        fail(f"generated executable is missing: {executable}")
    return {
        "object_count": len(objects),
        "object_bytes": sum(path.stat().st_size for path in objects),
        "objects": [
            {
                "name": path.name,
                "bytes": path.stat().st_size,
                "sha256": sha256_file(path),
            }
            for path in objects
        ],
        "manifest_count": len(manifests),
        "manifest_bytes": sum(
            path.stat().st_size for path in manifests if path.is_file()
        ),
        "application_archive_bytes": sum(
            path.stat().st_size for path in application_archives
        ),
        "executable_bytes": executable.stat().st_size,
        "executable_sha256": sha256_file(executable),
    }


def executable_inventory(executable: pathlib.Path) -> dict[str, Any]:
    if not executable.is_file():
        fail(f"generated executable is missing: {executable}")
    return {
        "bytes": executable.stat().st_size,
        "sha256": sha256_file(executable),
    }


def resource_summary(rows: Sequence[dict[str, float | int]]) -> dict[str, Any]:
    return {
        "ready_ms": summarize([row["ready_ms"] for row in rows]),
        "minor_faults": summarize([row["minor_faults"] for row in rows]),
        "major_faults": summarize([row["major_faults"] for row in rows]),
        "rss_at_ready_kb": summarize([row["rss_at_ready_kb"] for row in rows]),
        "max_rss_at_ready_kb": summarize([row["max_rss_at_ready_kb"] for row in rows]),
    }


def positive_integer(value: str) -> int:
    parsed = int(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def owned_work_root(candidate: pathlib.Path, target: pathlib.Path) -> pathlib.Path:
    target = target.resolve()
    ownership_root = (target / "perf-aot-generated").resolve()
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


def reset_owned_work_root(
    candidate: pathlib.Path, target: pathlib.Path
) -> pathlib.Path:
    work_root = owned_work_root(candidate, target)
    if work_root.exists():
        shutil.rmtree(work_root)
    return work_root


def arguments(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--report",
        type=pathlib.Path,
        help="JSON destination (default: <Cargo target>/perf-aot-generated/report.json)",
    )
    parser.add_argument(
        "--work-root",
        type=pathlib.Path,
        help=(
            "persistent work root below <Cargo target>/perf-aot-generated/ "
            "(default: .../work)"
        ),
    )
    parser.add_argument("--repetitions", type=positive_integer, default=7)
    parser.add_argument("--perf-repetitions", type=positive_integer, default=5)
    parser.add_argument("--ready-timeout", type=float, default=30.0)
    parser.add_argument(
        "--reuse-generated",
        action="store_true",
        help="reuse an existing generated executable and omit build-time rows",
    )
    parser.add_argument(
        "--skip-cli-build",
        action="store_true",
        help="require an existing release dreamvm CLI instead of building it",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] = sys.argv[1:]) -> int:
    args = arguments(argv)
    if sys.platform != "linux":
        fail("the readiness, rusage, and perf lanes currently require Linux")
    load_before = os.getloadavg()
    for command in ("cargo", "git", "mise", "perf"):
        if shutil.which(command) is None:
            fail(f"required command not found: {command}")
    for workload in WORKLOADS:
        if not workload.fixture.is_file():
            fail(f"fixture not found: {workload.fixture}")

    target = cargo_target_dir()
    default_root = target / "perf-aot-generated"
    work_root_candidate = args.work_root or default_root / "work"
    try:
        work_root = owned_work_root(work_root_candidate, target)
    except ValueError as error:
        fail(str(error))
    report_path = (args.report or default_root / "report.json").resolve()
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
    dreamvm = target / "release/dreamvm"
    if not args.skip_cli_build:
        print("perf-aot-generated: building release dreamvm-cli", file=sys.stderr)
        run(["cargo", "build", "--release", "-p", "dreamvm-cli"])
    if not os.access(dreamvm, os.X_OK):
        fail(f"release CLI not found or not executable: {dreamvm}")

    if not args.reuse_generated:
        work_root = reset_owned_work_root(work_root, target)
    work_root.mkdir(parents=True, exist_ok=True)
    manifest, fixtures = prepare_fixture(work_root)
    eject = work_root / "generated"
    executable = work_root / "generated-dreamvm"
    fallback_executable = work_root / "generated-fallback-dreamvm"
    build_evidence: dict[str, Any] = {
        "cold_build_ms": None,
        "warm_build_ms": None,
        "fallback_control_build_ms": None,
        "timing_samples": 0,
    }
    if not args.reuse_generated:
        print("perf-aot-generated: assembling generated release", file=sys.stderr)
        build_evidence = {
            "cold_build_ms": timed_build(
                dreamvm,
                manifest,
                eject,
                executable,
                work_root / "cold-build.log",
                locked=False,
            ),
            "warm_build_ms": timed_build(
                dreamvm,
                manifest,
                eject,
                executable,
                work_root / "warm-build.log",
                locked=True,
            ),
            "fallback_control_build_ms": build_fallback_control(
                eject,
                fallback_executable,
                work_root / "fallback-control-build.log",
            ),
            "timing_samples": 1,
        }
    elif not os.access(executable, os.X_OK) or not os.access(
        fallback_executable, os.X_OK
    ):
        fail(f"--reuse-generated requires both {executable} and {fallback_executable}")

    generated_env = detached_runtime_env()
    otp_root = pathlib.Path(command_output(["mise", "where", "erlang"]))
    erl = otp_root / "bin/erl"
    if not os.access(erl, os.X_OK):
        fail(f"pinned OTP erl not found: {erl}")
    answers: dict[str, dict[str, str]] = {}
    for workload in WORKLOADS:
        fixture = fixtures[workload.fixture_name]
        workload_answers = {
            "generated_aot": checked_answer(
                generated_run_command(
                    executable, fixture, workload, workload.arguments
                ),
                env=generated_env,
            ),
            "generated_fallback": checked_answer(
                generated_run_command(
                    fallback_executable,
                    fixture,
                    workload,
                    workload.arguments,
                ),
                env=generated_env,
            ),
            "otp": checked_answer(
                otp_run_command(erl, fixture.parent, workload, workload.arguments)
            ),
            "generated_aot_boot": checked_answer(
                generated_run_command(
                    executable, fixture, workload, workload.boot_arguments
                ),
                env=generated_env,
            ),
            "generated_fallback_boot": checked_answer(
                generated_run_command(
                    fallback_executable,
                    fixture,
                    workload,
                    workload.boot_arguments,
                ),
                env=generated_env,
            ),
            "otp_boot": checked_answer(
                otp_run_command(erl, fixture.parent, workload, workload.boot_arguments)
            ),
        }
        expected = {
            "generated_aot": workload.expected_answer,
            "generated_fallback": workload.expected_answer,
            "otp": workload.expected_answer,
            "generated_aot_boot": workload.boot_answer,
            "generated_fallback_boot": workload.boot_answer,
            "otp_boot": workload.boot_answer,
        }
        mismatches = {
            name: (workload_answers[name], answer)
            for name, answer in expected.items()
            if workload_answers[name] != answer
        }
        if mismatches:
            fail(f"{workload.name} correctness mismatch: {mismatches}")
        answers[workload.name] = workload_answers

    print(
        f"perf-aot-generated: measuring {args.repetitions} boot-to-ready starts",
        file=sys.stderr,
    )
    socket_dir = work_root / "notify"
    socket_dir.mkdir(exist_ok=True)
    ready_rows: dict[str, list[dict[str, float | int]]] = {
        "aot": [],
        "fallback": [],
    }
    ready_order = []
    subjects = {"aot": executable, "fallback": fallback_executable}
    for sample in range(args.repetitions):
        order = ("aot", "fallback") if sample % 2 == 0 else ("fallback", "aot")
        ready_order.append(list(order))
        for subject in order:
            ready_rows[subject].append(
                boot_to_ready(
                    subjects[subject],
                    socket_dir,
                    f"{sample}-{subject}",
                    args.ready_timeout,
                    generated_env,
                )
            )

    print(
        "perf-aot-generated: recording boot-subtracted instruction counts",
        file=sys.stderr,
    )
    instruction_workloads: dict[str, dict[str, Any]] = {}
    for workload in WORKLOADS:
        fixture = fixtures[workload.fixture_name]
        measured: dict[str, dict[str, Any]] = {}
        subjects = (
            ("generated_aot", executable, generated_env),
            ("generated_fallback", fallback_executable, generated_env),
        )
        for subject, subject_executable, subject_env in subjects:
            boot = perf_instructions(
                generated_run_command(
                    subject_executable,
                    fixture,
                    workload,
                    workload.boot_arguments,
                ),
                args.perf_repetitions,
                work_root / f"{workload.name}-{subject}-boot-perf.csv",
                env=subject_env,
            )
            complete = perf_instructions(
                generated_run_command(
                    subject_executable,
                    fixture,
                    workload,
                    workload.arguments,
                ),
                args.perf_repetitions,
                work_root / f"{workload.name}-{subject}-workload-perf.csv",
                env=subject_env,
            )
            measured[subject] = {
                "boot": boot,
                "workload": complete,
                "net": complete["count"] - boot["count"],
                "boot_share_percent": 100 * boot["count"] / complete["count"],
            }
        otp_boot = perf_instructions(
            otp_run_command(erl, fixture.parent, workload, workload.boot_arguments),
            args.perf_repetitions,
            work_root / f"{workload.name}-otp-boot-perf.csv",
        )
        otp_complete = perf_instructions(
            otp_run_command(erl, fixture.parent, workload, workload.arguments),
            args.perf_repetitions,
            work_root / f"{workload.name}-otp-workload-perf.csv",
        )
        measured["otp"] = {
            "scheduler_flags": "+S 1:1 +sbwt none",
            "boot": otp_boot,
            "workload": otp_complete,
            "net": otp_complete["count"] - otp_boot["count"],
            "boot_share_percent": 100 * otp_boot["count"] / otp_complete["count"],
        }
        if any(subject["net"] <= 0 for subject in measured.values()):
            fail(
                f"{workload.name} is too small for positive "
                "boot-subtracted instructions"
            )
        measured["aot_to_fallback_net_ratio"] = (
            measured["generated_aot"]["net"] / measured["generated_fallback"]["net"]
        )
        measured["generated_to_otp_net_ratio"] = (
            measured["generated_aot"]["net"] / measured["otp"]["net"]
        )
        instruction_workloads[workload.name] = measured

    load_after = os.getloadavg()
    artifacts = artifact_inventory(eject, executable)
    fallback_artifact = executable_inventory(fallback_executable)
    artifacts["fallback_executable"] = fallback_artifact
    artifacts["aot_executable_delta_bytes"] = (
        artifacts["executable_bytes"] - fallback_artifact["bytes"]
    )
    report: dict[str, Any] = {
        "schema_version": 3,
        "subject": "private-generated-executable-aot",
        "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "source": git_metadata(),
        "fallback_control": {
            "static_catalog": "empty",
            "static_link_plan": "empty",
            "runtime_policy": "ordinary generated runtime, including dynamic JIT",
            "matched_inputs": [
                "application archive",
                "runtime archives",
                "Cargo dependencies and features",
                "release profile",
                "generated main",
                "workload",
            ],
        },
        "toolchain": {
            "rustc": command_output(["rustc", "--version"]),
            "cargo": command_output(["cargo", "--version"]),
            "otp": command_output(
                [
                    erl,
                    "-noshell",
                    "-eval",
                    'io:format("~s", [erlang:system_info(system_version)]), '
                    "erlang:halt(0).",
                ]
            ),
            "perf": command_output(["perf", "version"]),
        },
        "host": {
            "hostname": platform.node(),
            "platform": platform.platform(),
            "cpu_model": cpu_model(),
            "logical_cpus": os.cpu_count(),
            "affinity_cpus": sorted(os.sched_getaffinity(0)),
            "governors": governor_values(),
            "load_average_before": list(load_before),
            "load_average_after": list(load_after),
        },
        "fixtures": [
            {
                "beam": str(workload.fixture.relative_to(ROOT)),
                "beam_sha256": sha256_file(workload.fixture),
            }
            for workload in WORKLOADS
        ],
        "application": {
            "name": "aot_probe-1.0.0",
        },
        "workloads": {
            workload.name: {
                "execution": workload.execution,
                "classification_evidence": workload.classification_evidence,
                "beam": str(workload.fixture.relative_to(ROOT)),
                "mfa": workload.mfa,
                "arguments": list(workload.arguments),
                "boot_arguments": list(workload.boot_arguments),
                "expected_answer": workload.expected_answer,
                "boot_answer": workload.boot_answer,
                "answers": answers[workload.name],
            }
            for workload in WORKLOADS
        },
        "build": build_evidence,
        "artifacts": artifacts,
        "boot_to_ready": {
            "boundary": "process spawn to READY=1, followed by immediate SIGTERM",
            "repetitions": args.repetitions,
            "paired_order": ready_order,
            "aot": resource_summary(ready_rows["aot"]),
            "fallback": resource_summary(ready_rows["fallback"]),
        },
        "instructions": {
            "event": PERF_EVENT,
            "repetitions": args.perf_repetitions,
            "workloads": instruction_workloads,
        },
        "limitations": [
            "AOT remains an internal generated-build implementation detail.",
            "Build and boot wall time require a quiet host for a performance claim.",
            "The build rows contain one cold and one warm sample by design.",
            "The fallback control build is a generated-project attribution step, not a product build-time row.",
            "RSS and faults are sampled from Linux procfs at READY=1.",
            "Instruction counts report physical work, not elapsed speed.",
            "Execution classification is pinned by generated static-catalog tests; the release CLI does not expose native counters.",
            "The generated workload uses the default DREAM scheduler policy; OTP is pinned to one scheduler.",
        ],
    }
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"perf-aot-generated: wrote {report_path}", file=sys.stderr)
    summary = {
        "report": os.fspath(report_path),
        "object_bytes": report["artifacts"]["object_bytes"],
        "executable_bytes": report["artifacts"]["executable_bytes"],
        "fallback_executable_bytes": fallback_artifact["bytes"],
        "aot_executable_delta_bytes": artifacts["aot_executable_delta_bytes"],
        "ready_ms_median": report["boot_to_ready"]["aot"]["ready_ms"]["median"],
        "workloads": {
            name: {
                "generated_net_instructions": measured["generated_aot"]["net"],
                "fallback_net_instructions": measured["generated_fallback"]["net"],
                "otp_net_instructions": measured["otp"]["net"],
                "aot_to_fallback_net_ratio": measured["aot_to_fallback_net_ratio"],
                "generated_to_otp_net_ratio": measured["generated_to_otp_net_ratio"],
            }
            for name, measured in instruction_workloads.items()
        },
    }
    print(json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
