#!/usr/bin/env python3
"""Measure BEAM process density, with optional retained payloads, in DREAM and OTP."""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import pathlib
import platform
import re
import resource
import select
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from collections import defaultdict
from typing import Any, Mapping, NoReturn, Sequence


ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = pathlib.Path(__file__).resolve()
FIXTURE = ROOT / "crates/dreamvm-test-support/fixtures/spawn_idle.beam"
MARKER = re.compile(
    rb"^\{dreamvm_process_density_ready,([0-9]+),([0-9]+),([0-9]+),"
    rb"([0-9]+),([0-9]+)\}$"
)
METRICS = ("pss_kib", "rss_kib", "private_kib", "anonymous_kib", "hwm_kib")
PAYLOAD_ENTRY_COUNTS = {"empty": 0, "floats": 256, "mixed": 64, "map_work": 0}
STATUS_REQUIRED_FIELDS = ("VmRSS", "VmHWM", "RssAnon")
STATUS_OPTIONAL_FIELDS = (
    "VmPeak",
    "VmSize",
    "RssFile",
    "RssShmem",
    "VmData",
    "VmStk",
    "VmExe",
    "VmLib",
    "VmPTE",
    "VmSwap",
    "Threads",
)
SMAPS_REQUIRED_FIELDS = ("Rss", "Pss", "Private_Clean", "Private_Dirty", "Anonymous")
SMAPS_OPTIONAL_FIELDS = (
    "Pss_Anon",
    "Pss_File",
    "Pss_Shmem",
    "Shared_Clean",
    "Shared_Dirty",
    "AnonHugePages",
    "Swap",
    "SwapPss",
)
KIB_PER_MIB = 1024
DEFAULT_ASSUMED_KIB_PER_PROCESS = 256
DEFAULT_MAX_PROCESSES = 1_000_000
DEFAULT_CHUNK_PROCESSES = 1_000
DEFAULT_MAX_INCREMENT_MIB = 64
DEFAULT_MIN_AVAILABLE_MIB = 512
DEFAULT_MAX_AVAILABLE_FRACTION = 0.25
DEFAULT_OBSERVED_SLOPE_MULTIPLIER = 2.0
DEFAULT_OBSERVED_SLOPE_FLOOR_KIB = 16
DEFAULT_GLOBAL_TIMEOUT_SECONDS = 7_200
DEFAULT_MAX_MEMORY_PSI_SOME_FRACTION = 0.25
DEFAULT_MAX_MEMORY_PSI_FULL_FRACTION = 0.01
DEFAULT_MAX_HOST_SWAP_DELTA_KIB = 1024
MAX_TRANSCRIPT_BYTES = 1024 * 1024
PINNED_OTP_PATTERN = re.compile(r'^erlang\s*=\s*"([^"]+)"', re.MULTILINE)
RUNTIME_FLAG_ENV_KEYS = (
    "DREAMVM_SCHEDULERS",
    "ERL_AFLAGS",
    "ERL_FLAGS",
    "ERL_ZFLAGS",
    "ERL_LIBS",
    "ERL_THREAD_POOL_SIZE",
    "ERL_FULLSWEEP_AFTER",
    "ERL_MAX_PORTS",
)
RUNTIME_ARTIFACT_ENV_KEYS = ("ERL_CRASH_DUMP",)
ALLOCATOR_ENV_KEYS = (
    "GLIBC_TUNABLES",
    "LD_PRELOAD",
    "MALLOC_ARENA_MAX",
    "MALLOC_CONF",
)

ACTIVE_CHILDREN: dict[int, subprocess.Popen[bytes]] = {}


class HarnessInterrupted(Exception):
    def __init__(self, signum: int) -> None:
        super().__init__(f"interrupted by {signal.Signals(signum).name}")
        self.signum = signum


class HarnessDeadlineExceeded(Exception):
    pass


def fail(message: str) -> NoReturn:
    raise SystemExit(f"perf-process-density: {message}")


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def parse_counts(value: str) -> tuple[int, ...]:
    try:
        counts = tuple(dict.fromkeys(int(part.strip()) for part in value.split(",")))
    except ValueError as error:
        raise argparse.ArgumentTypeError(
            "counts must be comma-separated integers"
        ) from error
    if not counts or any(count < 0 for count in counts):
        raise argparse.ArgumentTypeError("counts must be nonnegative")
    return counts


def positive_integer(value: str) -> int:
    parsed = int(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def nonnegative_integer(value: str) -> int:
    parsed = int(value)
    if parsed < 0:
        raise argparse.ArgumentTypeError("must be a nonnegative integer")
    return parsed


def safety_fraction(value: str) -> float:
    parsed = float(value)
    if not 0 < parsed <= 0.5:
        raise argparse.ArgumentTypeError("must be greater than zero and at most 0.5")
    return parsed


def nonnegative_fraction(value: str) -> float:
    parsed = float(value)
    if not 0 <= parsed <= 1:
        raise argparse.ArgumentTypeError("must be between zero and one")
    return parsed


def positive_float(value: str) -> float:
    parsed = float(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError("must be greater than zero")
    return parsed


def runtime_environment(
    source: Mapping[str, str] | None = None,
) -> tuple[dict[str, str], dict[str, Any]]:
    environment = dict(os.environ if source is None else source)
    scrubbed = sorted(
        key
        for key in RUNTIME_FLAG_ENV_KEYS + RUNTIME_ARTIFACT_ENV_KEYS
        if key in environment
    )
    for key in scrubbed:
        environment.pop(key)
    environment["ERL_CRASH_DUMP"] = os.devnull
    return environment, {
        "scrubbed_keys": scrubbed,
        "crash_dump_policy": "per-observation temporary directory",
        "allocator_inputs": {
            key: environment[key] for key in ALLOCATOR_ENV_KEYS if key in environment
        },
    }


def remaining_timeout(
    global_deadline: float | None,
    per_operation_seconds: float,
    context: str,
) -> float:
    if global_deadline is None:
        return per_operation_seconds
    remaining = global_deadline - time.monotonic()
    if remaining <= 0:
        raise HarnessDeadlineExceeded(f"global deadline expired during {context}")
    return min(per_operation_seconds, remaining)


def require_deadline(global_deadline: float | None, context: str) -> None:
    remaining_timeout(global_deadline, float("inf"), context)


def summarize(values: Sequence[float | int]) -> dict[str, Any]:
    if not values:
        raise ValueError("cannot summarize an empty sample set")
    median = statistics.median(values)
    quartiles = (
        statistics.quantiles(values, n=4, method="inclusive")
        if len(values) > 1
        else [median, median, median]
    )
    return {
        "samples": list(values),
        "median": median,
        "mad": statistics.median(abs(value - median) for value in values),
        "iqr": quartiles[2] - quartiles[0],
        "minimum": min(values),
        "maximum": max(values),
    }


def parse_kib_fields(text: str) -> dict[str, int]:
    fields: dict[str, int] = {}
    for line in text.splitlines():
        name, separator, raw = line.partition(":")
        if not separator:
            continue
        pieces = raw.split()
        if pieces and pieces[0].isdigit():
            fields[name] = int(pieces[0])
    return fields


def parse_stat(text: str, page_size: int) -> dict[str, int]:
    close = text.rfind(")")
    if close < 0:
        raise ValueError("/proc stat has no closing command delimiter")
    fields = text[close + 2 :].split()
    if len(fields) < 22:
        raise ValueError("/proc stat is shorter than Linux field 24")
    return {
        "minflt": int(fields[7]),
        "cminflt": int(fields[8]),
        "majflt": int(fields[9]),
        "cmajflt": int(fields[10]),
        "starttime_ticks": int(fields[19]),
        "rss_pages": int(fields[21]),
        "rss_kib": int(fields[21]) * page_size // 1024,
    }


def memory_snapshot(
    pid: int, *, proc_root: pathlib.Path = pathlib.Path("/proc")
) -> dict[str, Any]:
    process_root = proc_root / str(pid)
    page_size = os.sysconf("SC_PAGE_SIZE")
    stat = parse_stat((process_root / "stat").read_text(encoding="ascii"), page_size)
    status = parse_kib_fields((process_root / "status").read_text(encoding="ascii"))
    smaps = parse_kib_fields(
        (process_root / "smaps_rollup").read_text(encoding="ascii")
    )
    missing = [
        f"status:{name}" for name in STATUS_REQUIRED_FIELDS if name not in status
    ]
    missing.extend(
        f"smaps_rollup:{name}" for name in SMAPS_REQUIRED_FIELDS if name not in smaps
    )
    if missing:
        raise ValueError(f"missing /proc memory fields: {', '.join(missing)}")
    return {
        "metrics_kib": {
            "pss_kib": smaps["Pss"],
            "rss_kib": smaps["Rss"],
            "private_kib": smaps["Private_Clean"] + smaps["Private_Dirty"],
            "anonymous_kib": smaps["Anonymous"],
            "hwm_kib": status["VmHWM"],
        },
        "proc": {
            "stat": stat,
            "status": {
                name: status[name]
                for name in STATUS_REQUIRED_FIELDS + STATUS_OPTIONAL_FIELDS
                if name in status
            },
            "smaps_rollup": {
                name: smaps[name]
                for name in SMAPS_REQUIRED_FIELDS + SMAPS_OPTIONAL_FIELDS
                if name in smaps
            },
            "missing_optional_fields": {
                "status": [
                    name for name in STATUS_OPTIONAL_FIELDS if name not in status
                ],
                "smaps_rollup": [
                    name for name in SMAPS_OPTIONAL_FIELDS if name not in smaps
                ],
            },
        },
    }


def marker_from_line(line: bytes) -> tuple[int, int, int, int, int] | None:
    match = MARKER.fullmatch(line.strip())
    if match is None:
        return None
    return (
        int(match.group(1)),
        int(match.group(2)),
        int(match.group(3)),
        int(match.group(4)),
        int(match.group(5)),
    )


def process_group_exists(process_group: int) -> bool:
    try:
        os.killpg(process_group, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def wait_for_process_group_exit(
    process: subprocess.Popen[bytes], timeout_seconds: float
) -> bool:
    deadline = time.monotonic() + timeout_seconds
    while True:
        process.poll()
        if not process_group_exists(process.pid):
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.01)


def terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    # Reaping only the Popen leader is insufficient. A helper can inherit the
    # process group and survive after that leader exits.
    if process_group_exists(process.pid):
        os.killpg(process.pid, signal.SIGTERM)
    if not wait_for_process_group_exit(process, 1.0):
        os.killpg(process.pid, signal.SIGKILL)
        if not wait_for_process_group_exit(process, 2.0):
            raise RuntimeError(f"process group {process.pid} survived SIGKILL")
    try:
        process.wait(timeout=0.25)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(
            f"process-group leader {process.pid} was not reaped"
        ) from error


def cleanup_active_children() -> None:
    first_error: Exception | None = None
    for _attempt in range(2):
        for pid, process in list(ACTIVE_CHILDREN.items()):
            try:
                terminate_process_group(process)
            except Exception as error:  # One bad group must not leak another.
                if first_error is None:
                    first_error = error
            else:
                ACTIVE_CHILDREN.pop(pid, None)
        if not ACTIVE_CHILDREN:
            return
    assert first_error is not None
    raise RuntimeError(
        f"failed to prove cleanup of process groups {sorted(ACTIVE_CHILDREN)}"
    ) from first_error


def interruption_handler(signum: int, _frame: object) -> NoReturn:
    raise HarnessInterrupted(signum)


def deadline_handler(_signum: int, _frame: object) -> NoReturn:
    raise HarnessDeadlineExceeded("global deadline expired")


def install_signal_handlers() -> dict[int, Any]:
    previous: dict[int, Any] = {}
    for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        previous[signum] = signal.signal(signum, interruption_handler)
    previous[signal.SIGALRM] = signal.signal(signal.SIGALRM, deadline_handler)
    return previous


def restore_signal_handlers(previous: Mapping[int, Any]) -> None:
    for signum, handler in previous.items():
        signal.signal(signum, handler)


def apply_address_space_limit(pid: int, limit_kib: int) -> dict[str, int | None]:
    requested = limit_kib * 1024
    old_soft, old_hard = resource.prlimit(pid, resource.RLIMIT_AS)
    # The soft limit is the one the kernel enforces, so a stricter inherited
    # soft limit must survive; the hard limit bounds what may be set at all.
    effective = min(
        [requested]
        + [bound for bound in (old_soft, old_hard) if bound != resource.RLIM_INFINITY]
    )
    resource.prlimit(pid, resource.RLIMIT_AS, (effective, effective))
    return {
        "requested_kib": limit_kib,
        "effective_kib": effective // 1024,
        "inherited_soft_kib": (
            None if old_soft == resource.RLIM_INFINITY else old_soft // 1024
        ),
        "inherited_hard_kib": (
            None if old_hard == resource.RLIM_INFINITY else old_hard // 1024
        ),
    }


class ChildSession:
    def __init__(
        self,
        runtime: str,
        command: Sequence[str],
        target: int,
        *,
        environment: Mapping[str, str] | None = None,
        working_directory: pathlib.Path = ROOT,
    ) -> None:
        self.runtime = runtime
        self.command = list(command)
        self.working_directory = working_directory
        self.target = target
        self.started_ns = time.time_ns()
        self.buffered = bytearray()
        self.marker_count = 0
        self.initial_process_count: int | None = None
        self.topology: dict[str, int] | None = None
        self.process: subprocess.Popen[bytes] | None = None
        try:
            self.process = subprocess.Popen(
                self.command,
                cwd=working_directory,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                env=dict(environment)
                if environment is not None
                else runtime_environment()[0],
            )
            ACTIVE_CHILDREN[self.process.pid] = self.process
        except BaseException:
            if self.process is not None:
                terminate_process_group(self.process)
            raise

    def close(self) -> None:
        assert self.process is not None
        if self.process.pid in ACTIVE_CHILDREN:
            terminate_process_group(self.process)
            ACTIVE_CHILDREN.pop(self.process.pid, None)

    def wait_for_progress(
        self,
        expected_spawned: int,
        timeout_seconds: float,
        global_deadline: float | None = None,
    ) -> tuple[int, int]:
        assert self.process is not None
        assert self.process.stdout is not None
        deadline = time.monotonic() + remaining_timeout(
            global_deadline,
            timeout_seconds,
            f"{self.runtime} progress {expected_spawned}",
        )
        while time.monotonic() < deadline:
            markers = [
                marker
                for line in self.buffered.splitlines()
                if (marker := marker_from_line(line))
            ]
            if len(markers) > self.marker_count:
                marker = markers[self.marker_count]
                self.marker_count += 1
                target, spawned, process_count, schedulers, schedulers_online = marker
                if target != self.target:
                    raise ValueError(
                        f"readiness target {target} does not match {self.target}"
                    )
                if spawned != expected_spawned:
                    raise ValueError(
                        f"readiness progress {spawned} does not match {expected_spawned}"
                    )
                if process_count < spawned + 1:
                    raise ValueError(
                        f"readiness process count {process_count} is below workers plus "
                        f"coordinator ({spawned + 1})"
                    )
                topology = {
                    "schedulers": schedulers,
                    "schedulers_online": schedulers_online,
                }
                if topology != {"schedulers": 1, "schedulers_online": 1}:
                    raise ValueError(
                        f"{self.runtime} reported unsupported scheduler topology "
                        f"{schedulers}/{schedulers_online}, expected 1/1"
                    )
                if self.topology is None:
                    self.topology = topology
                elif topology != self.topology:
                    raise ValueError(
                        f"{self.runtime} scheduler topology changed from "
                        f"{self.topology} to {topology}"
                    )
                if self.initial_process_count is None:
                    if expected_spawned != 0:
                        raise ValueError(
                            "first progress marker must describe zero workers"
                        )
                    self.initial_process_count = process_count
                observed_delta = process_count - self.initial_process_count
                if observed_delta != expected_spawned:
                    raise ValueError(
                        f"{self.runtime} process-count delta {observed_delta} does not "
                        f"match spawned workers {expected_spawned}"
                    )
                return process_count, time.time_ns()

            remaining = max(0.0, deadline - time.monotonic())
            remaining = remaining_timeout(
                global_deadline,
                remaining,
                f"{self.runtime} progress {expected_spawned}",
            )
            readable, _, _ = select.select(
                [self.process.stdout], [], [], min(0.25, remaining)
            )
            if not readable:
                if self.process.poll() is not None:
                    break
                continue
            chunk = os.read(self.process.stdout.fileno(), 4096)
            if not chunk:
                break
            self.buffered.extend(chunk)
            if len(self.buffered) > MAX_TRANSCRIPT_BYTES:
                raise ValueError("child transcript exceeded 1 MiB before readiness")
        status = self.process.poll()
        raise ValueError(
            f"child did not emit progress {expected_spawned} (exit={status})"
        )

    def snapshot(self, process_count: int, ready_ns: int) -> dict[str, Any]:
        assert self.process is not None
        sampled_ns = time.time_ns()
        snapshot = memory_snapshot(self.process.pid)
        return {
            "runtime": self.runtime,
            "requested_workers": self.target,
            "reported_process_count": process_count,
            "initial_reported_process_count": self.initial_process_count,
            "topology": self.topology,
            "pid": self.process.pid,
            "started_unix_ns": self.started_ns,
            "progress_observed_unix_ns": ready_ns,
            "snapshot_started_unix_ns": sampled_ns,
            "snapshot_finished_unix_ns": time.time_ns(),
            "command": self.command,
            "working_directory": os.fspath(self.working_directory),
            "transcript": self.buffered.decode("utf-8", errors="replace"),
            **snapshot,
        }


def marginal_metrics(
    sample: Mapping[str, Any], baseline: Mapping[str, Any], count: int
) -> tuple[dict[str, int], dict[str, float | None]]:
    marginal = {
        metric: sample["metrics_kib"][metric] - baseline["metrics_kib"][metric]
        for metric in METRICS
    }
    per_process = {
        metric: (marginal[metric] / count if count else None) for metric in METRICS
    }
    return marginal, per_process


def read_text_if_present(path: pathlib.Path) -> str | None:
    try:
        return path.read_text(encoding="ascii").strip()
    except (FileNotFoundError, PermissionError):
        return None


def parse_scalar_limit(raw: str | None) -> int | None:
    if raw is None or raw == "max":
        return None
    value = int(raw)
    # Cgroup v1 represents unlimited memory with a page-aligned value near the
    # signed 64-bit maximum rather than the v2 `max` spelling.
    return None if value >= 1 << 60 else value


def parse_event_file(raw: str | None) -> dict[str, int] | None:
    if raw is None:
        return None
    events: dict[str, int] = {}
    for line in raw.splitlines():
        pieces = line.split()
        if len(pieces) == 2 and pieces[1].isdigit():
            events[pieces[0]] = int(pieces[1])
    return events


def parse_pressure_file(raw: str | None) -> dict[str, dict[str, float | int]] | None:
    if raw is None:
        return None
    pressure: dict[str, dict[str, float | int]] = {}
    for line in raw.splitlines():
        pieces = line.split()
        if not pieces:
            continue
        values: dict[str, float | int] = {}
        for piece in pieces[1:]:
            key, separator, value = piece.partition("=")
            if not separator:
                continue
            values[key] = int(value) if key == "total" else float(value)
        pressure[pieces[0]] = values
    return pressure


def parse_oom_control(raw: str | None) -> dict[str, int] | None:
    return parse_event_file(raw)


def unescape_mountinfo_field(value: str) -> str:
    return re.sub(
        r"\\([0-7]{3})",
        lambda match: chr(int(match.group(1), 8)),
        value,
    )


def parse_mountinfo(raw: str | None) -> list[dict[str, Any]]:
    if raw is None:
        return []
    mounts: list[dict[str, Any]] = []
    for line in raw.splitlines():
        left, separator, right = line.partition(" - ")
        if not separator:
            continue
        fields = left.split()
        trailing = right.split()
        if len(fields) < 6 or len(trailing) < 3:
            continue
        mounts.append(
            {
                "mount_id": int(fields[0]),
                "parent_id": int(fields[1]),
                "device": fields[2],
                "root": unescape_mountinfo_field(fields[3]),
                "mount_point": unescape_mountinfo_field(fields[4]),
                "mount_options": fields[5].split(","),
                "optional_fields": fields[6:],
                "filesystem": trailing[0],
                "source": trailing[1],
                "super_options": trailing[2].split(","),
            }
        )
    return mounts


def resolve_member_directory(
    membership_path: str,
    mount: Mapping[str, Any],
) -> tuple[pathlib.Path, pathlib.Path]:
    membership = pathlib.PurePosixPath(membership_path)
    mount_root = pathlib.PurePosixPath(str(mount["root"]))
    try:
        relative = membership.relative_to(mount_root)
    except ValueError as error:
        raise ValueError(
            f"cgroup membership {membership} is outside visible mount root {mount_root}"
        ) from error
    mount_point = pathlib.Path(str(mount["mount_point"]))
    return mount_point / os.fspath(relative), mount_point


def select_cgroup_mount(
    mounts: Sequence[Mapping[str, Any]],
    *,
    filesystem: str,
    membership_path: str,
    controller: str | None = None,
) -> Mapping[str, Any] | None:
    candidates: list[tuple[bool, int, Mapping[str, Any]]] = []
    membership = pathlib.PurePosixPath(membership_path)
    for mount in mounts:
        if mount["filesystem"] != filesystem:
            continue
        if controller is not None and controller not in mount["super_options"]:
            continue
        root = pathlib.PurePosixPath(str(mount["root"]))
        try:
            membership.relative_to(root)
        except ValueError:
            continue
        directory, _mount_point = resolve_member_directory(membership_path, mount)
        # Prefer a readable mapping, then the least restrictive visible root.
        # A bind mount rooted farther down the hierarchy hides authorities that
        # a broader visible mount can still inspect.
        candidates.append((directory.exists(), -len(root.parts), mount))
    if not candidates:
        return None
    return max(candidates, key=lambda candidate: candidate[:2])[2]


def ancestor_directories(
    leaf: pathlib.Path, mount_point: pathlib.Path
) -> list[pathlib.Path]:
    directories: list[pathlib.Path] = []
    current = leaf
    while True:
        directories.append(current)
        if current == mount_point:
            return directories
        if current.parent == current:
            raise ValueError(f"cgroup leaf {leaf} is outside mount {mount_point}")
        current = current.parent


def cgroup_level_v2(
    directory: pathlib.Path, mount_point: pathlib.Path
) -> dict[str, Any]:
    names = (
        "memory.max",
        "memory.current",
        "memory.high",
        "memory.swap.max",
        "memory.swap.current",
        "memory.events",
        "memory.events.local",
        "memory.swap.events",
        "memory.pressure",
    )
    raw = {name: read_text_if_present(directory / name) for name in names}
    current = int(raw["memory.current"]) if raw["memory.current"] else None
    limit = parse_scalar_limit(raw["memory.max"])
    high = parse_scalar_limit(raw["memory.high"])
    bounds = [bound for bound in (limit, high) if bound is not None]
    effective_limit = min(bounds) if bounds else None
    remaining = (
        max(0, effective_limit - current)
        if effective_limit is not None and current is not None
        else None
    )
    try:
        identity = directory.stat()
        device_inode: list[int] | None = [identity.st_dev, identity.st_ino]
    except (FileNotFoundError, PermissionError):
        device_inode = None
    relative = directory.relative_to(mount_point)
    display_path = "/" if os.fspath(relative) == "." else "/" + os.fspath(relative)
    return {
        "path": display_path,
        "directory": os.fspath(directory),
        "device_inode": device_inode,
        "limit_bytes": limit,
        "high_bytes": high,
        "current_bytes": current,
        "remaining_kib": remaining // 1024 if remaining is not None else None,
        "swap_limit_bytes": parse_scalar_limit(raw["memory.swap.max"]),
        "swap_current_bytes": (
            int(raw["memory.swap.current"]) if raw["memory.swap.current"] else None
        ),
        "events": parse_event_file(raw["memory.events"]),
        "events_local": parse_event_file(raw["memory.events.local"]),
        "swap_events": parse_event_file(raw["memory.swap.events"]),
        "pressure": parse_pressure_file(raw["memory.pressure"]),
        "raw": raw,
    }


def cgroup_level_v1(
    directory: pathlib.Path, mount_point: pathlib.Path
) -> dict[str, Any]:
    names = (
        "memory.limit_in_bytes",
        "memory.usage_in_bytes",
        "memory.soft_limit_in_bytes",
        "memory.memsw.limit_in_bytes",
        "memory.memsw.usage_in_bytes",
        "memory.max_usage_in_bytes",
        "memory.failcnt",
        "memory.memsw.failcnt",
        "memory.oom_control",
        "memory.use_hierarchy",
    )
    raw = {name: read_text_if_present(directory / name) for name in names}
    current = (
        int(raw["memory.usage_in_bytes"]) if raw["memory.usage_in_bytes"] else None
    )
    limit = parse_scalar_limit(raw["memory.limit_in_bytes"])
    remaining = (
        max(0, limit - current) if limit is not None and current is not None else None
    )
    memsw_current = (
        int(raw["memory.memsw.usage_in_bytes"])
        if raw["memory.memsw.usage_in_bytes"]
        else None
    )
    memsw_limit = parse_scalar_limit(raw["memory.memsw.limit_in_bytes"])
    memsw_remaining = (
        max(0, memsw_limit - memsw_current)
        if memsw_limit is not None and memsw_current is not None
        else None
    )
    try:
        identity = directory.stat()
        device_inode: list[int] | None = [identity.st_dev, identity.st_ino]
    except (FileNotFoundError, PermissionError):
        device_inode = None
    relative = directory.relative_to(mount_point)
    display_path = "/" if os.fspath(relative) == "." else "/" + os.fspath(relative)
    return {
        "path": display_path,
        "directory": os.fspath(directory),
        "device_inode": device_inode,
        "limit_bytes": limit,
        "current_bytes": current,
        "remaining_kib": remaining // 1024 if remaining is not None else None,
        "soft_limit_bytes": parse_scalar_limit(raw["memory.soft_limit_in_bytes"]),
        "memsw_limit_bytes": memsw_limit,
        "memsw_current_bytes": memsw_current,
        "memsw_remaining_kib": (
            memsw_remaining // 1024 if memsw_remaining is not None else None
        ),
        "failcnt": int(raw["memory.failcnt"]) if raw["memory.failcnt"] else None,
        "memsw_failcnt": (
            int(raw["memory.memsw.failcnt"]) if raw["memory.memsw.failcnt"] else None
        ),
        "oom_control": parse_oom_control(raw["memory.oom_control"]),
        "use_hierarchy": (
            int(raw["memory.use_hierarchy"]) if raw["memory.use_hierarchy"] else None
        ),
        "raw": raw,
    }


def cgroup_snapshot(
    *,
    pid: int | str = "self",
    proc_root: pathlib.Path = pathlib.Path("/proc"),
    cgroup_root: pathlib.Path = pathlib.Path("/sys/fs/cgroup"),
) -> dict[str, Any]:
    membership = read_text_if_present(proc_root / str(pid) / "cgroup")
    if membership is None:
        return {"version": None, "available": False, "reason": "cgroup unreadable"}

    unified_path: str | None = None
    memory_path: str | None = None
    for line in membership.splitlines():
        hierarchy, controllers, path = line.split(":", 2)
        if hierarchy == "0" and controllers == "":
            unified_path = path
        elif "memory" in controllers.split(","):
            memory_path = path

    mounts = parse_mountinfo(read_text_if_present(proc_root / "self/mountinfo"))
    version: int | None = None
    member_path: str | None = None
    mount: Mapping[str, Any] | None = None
    if unified_path is not None:
        version = 2
        member_path = unified_path
        mount = select_cgroup_mount(
            mounts,
            filesystem="cgroup2",
            membership_path=member_path,
        )
    elif memory_path is not None:
        version = 1
        member_path = memory_path
        mount = select_cgroup_mount(
            mounts,
            filesystem="cgroup",
            membership_path=member_path,
            controller="memory",
        )

    if version is None or member_path is None:
        return {"version": None, "available": False, "reason": "no memory controller"}

    if mounts and mount is None:
        return {
            "version": version,
            "available": False,
            "membership_path": member_path,
            "reason": (
                "no readable mountinfo mapping contains the namespace-relative "
                "membership; cgroup limits are not used"
            ),
        }

    if mount is not None:
        directory, mount_point = resolve_member_directory(member_path, mount)
        resolution = "mountinfo"
        mount_evidence = dict(mount)
    else:
        mount_point = cgroup_root / "memory" if version == 1 else cgroup_root
        if version == 1 and not mount_point.exists():
            mount_point = cgroup_root
        directory = mount_point / member_path.lstrip("/")
        resolution = "fallback-cgroup-root"
        mount_evidence = {
            "root": "/",
            "mount_point": os.fspath(mount_point),
            "filesystem": "cgroup2" if version == 2 else "cgroup",
        }

    if not directory.is_dir():
        return {
            "version": version,
            "available": False,
            "membership_path": member_path,
            "resolution": resolution,
            "mount": mount_evidence,
            "reason": "resolved cgroup membership directory is not readable",
        }

    level_reader = cgroup_level_v2 if version == 2 else cgroup_level_v1
    ancestors = [
        level_reader(ancestor, mount_point)
        for ancestor in ancestor_directories(directory, mount_point)
    ]
    remaining_values = [
        int(level["remaining_kib"])
        for level in ancestors
        if level["remaining_kib"] is not None
    ]
    if version == 1:
        remaining_values.extend(
            int(level["memsw_remaining_kib"])
            for level in ancestors
            if level["memsw_remaining_kib"] is not None
        )
    leaf = ancestors[0]
    return {
        "version": version,
        "available": True,
        "membership_path": member_path,
        "resolution": resolution,
        "mount": mount_evidence,
        "visible_ancestor_scope": "membership leaf through visible mount root",
        "namespace_limit": (
            "ancestors hidden above the visible cgroup mount cannot be inspected"
        ),
        "ancestors": ancestors,
        "remaining_kib": min(remaining_values) if remaining_values else None,
        # Leaf aliases retain the simple inspection surface from schema v2.
        "path": member_path,
        "directory": leaf["directory"],
        "device_inode": leaf["device_inode"],
        "events": leaf.get("events"),
        "events_local": leaf.get("events_local"),
        "raw": leaf["raw"],
    }


def host_memory_snapshot(
    *,
    subject_pid: int | str = "self",
    proc_root: pathlib.Path = pathlib.Path("/proc"),
    cgroup_root: pathlib.Path = pathlib.Path("/sys/fs/cgroup"),
) -> dict[str, Any]:
    meminfo = parse_kib_fields((proc_root / "meminfo").read_text(encoding="ascii"))
    if "MemAvailable" not in meminfo:
        raise ValueError("/proc/meminfo has no MemAvailable field")
    cgroup = cgroup_snapshot(
        pid=subject_pid, proc_root=proc_root, cgroup_root=cgroup_root
    )
    candidates = [meminfo["MemAvailable"]]
    if cgroup.get("remaining_kib") is not None:
        candidates.append(int(cgroup["remaining_kib"]))
    return {
        "observed_unix_ns": time.time_ns(),
        "observed_monotonic_ns": time.monotonic_ns(),
        "subject_pid": subject_pid,
        "meminfo_kib": {
            name: meminfo[name]
            for name in ("MemTotal", "MemFree", "MemAvailable", "SwapTotal", "SwapFree")
            if name in meminfo
        },
        "memory_pressure": parse_pressure_file(
            read_text_if_present(proc_root / "pressure/memory")
        ),
        "cgroup": cgroup,
        "effective_available_kib": min(candidates),
    }


def counter_deltas(
    before: Mapping[str, int] | None,
    after: Mapping[str, int] | None,
    *,
    source: str,
) -> tuple[dict[str, int] | None, list[str]]:
    if before is None and after is None:
        return None, []
    if before is None or after is None:
        return None, [f"{source}: counter source appeared or disappeared"]
    deltas: dict[str, int] = {}
    reasons: list[str] = []
    for key in sorted(before.keys() | after.keys()):
        if key not in before or key not in after:
            reasons.append(f"{source}: counter {key} appeared or disappeared")
            continue
        delta = after[key] - before[key]
        deltas[key] = delta
        if delta < 0:
            reasons.append(f"{source}: counter {key} moved backwards")
    return deltas, reasons


def pressure_window(
    before: Mapping[str, Mapping[str, float | int]] | None,
    after: Mapping[str, Mapping[str, float | int]] | None,
    elapsed_us: float,
    *,
    source: str,
    max_some_fraction: float,
    max_full_fraction: float,
) -> tuple[dict[str, Any] | None, list[str]]:
    if before is None and after is None:
        return None, []
    if before is None or after is None:
        return None, [f"{source}: pressure source appeared or disappeared"]
    result: dict[str, Any] = {}
    reasons: list[str] = []
    for kind, maximum in (("some", max_some_fraction), ("full", max_full_fraction)):
        before_total = before.get(kind, {}).get("total")
        after_total = after.get(kind, {}).get("total")
        if before_total is None and after_total is None:
            continue
        if before_total is None or after_total is None:
            reasons.append(f"{source}: pressure {kind} total appeared or disappeared")
            continue
        delta_us = int(after_total) - int(before_total)
        fraction = delta_us / elapsed_us if elapsed_us > 0 else float("inf")
        result[kind] = {
            "delta_total_us": delta_us,
            "elapsed_us": elapsed_us,
            "stall_fraction": fraction,
            "maximum_fraction": maximum,
        }
        if delta_us < 0:
            reasons.append(f"{source}: pressure {kind} total moved backwards")
        elif fraction > maximum:
            reasons.append(
                f"{source}: pressure {kind} fraction {fraction:.6f} exceeds {maximum:.6f}"
            )
    return result, reasons


def cgroup_identity(snapshot: Mapping[str, Any]) -> dict[str, Any]:
    return {
        "version": snapshot.get("version"),
        "available": snapshot.get("available"),
        "membership_path": snapshot.get("membership_path"),
        "mount": snapshot.get("mount"),
        "ancestors": [
            {"path": level.get("path"), "device_inode": level.get("device_inode")}
            for level in snapshot.get("ancestors", [])
        ],
    }


def memory_health_window(
    before: Mapping[str, Any],
    after: Mapping[str, Any],
    *,
    max_some_fraction: float,
    max_full_fraction: float,
    max_host_swap_delta_kib: int,
) -> dict[str, Any]:
    elapsed_us = (
        int(after["observed_monotonic_ns"]) - int(before["observed_monotonic_ns"])
    ) / 1000.0
    reasons: list[str] = []
    host_pressure, pressure_reasons = pressure_window(
        before.get("memory_pressure"),
        after.get("memory_pressure"),
        elapsed_us,
        source="host memory",
        max_some_fraction=max_some_fraction,
        max_full_fraction=max_full_fraction,
    )
    reasons.extend(pressure_reasons)

    before_swap = before.get("meminfo_kib", {}).get("SwapFree")
    after_swap = after.get("meminfo_kib", {}).get("SwapFree")
    host_swap_delta_kib: int | None = None
    if before_swap is not None and after_swap is not None:
        host_swap_delta_kib = int(before_swap) - int(after_swap)
        if host_swap_delta_kib > max_host_swap_delta_kib:
            reasons.append(
                f"host swap use increased by {host_swap_delta_kib} KiB, above "
                f"{max_host_swap_delta_kib} KiB"
            )

    before_cgroup = before["cgroup"]
    after_cgroup = after["cgroup"]
    before_identity = cgroup_identity(before_cgroup)
    after_identity = cgroup_identity(after_cgroup)
    if before_identity != after_identity:
        reasons.append("subject cgroup identity or visible ancestor chain changed")

    cgroup_levels: list[dict[str, Any]] = []
    before_levels = {
        str(level["path"]): level for level in before_cgroup.get("ancestors", [])
    }
    after_levels = {
        str(level["path"]): level for level in after_cgroup.get("ancestors", [])
    }
    for path in sorted(before_levels.keys() & after_levels.keys()):
        left = before_levels[path]
        right = after_levels[path]
        level_result: dict[str, Any] = {"path": path}
        if before_cgroup.get("version") == 2:
            for field in ("events", "events_local", "swap_events"):
                deltas, delta_reasons = counter_deltas(
                    left.get(field), right.get(field), source=f"cgroup {path} {field}"
                )
                level_result[f"{field}_delta"] = deltas
                reasons.extend(delta_reasons)
                if deltas:
                    for name, delta in deltas.items():
                        if delta > 0:
                            reasons.append(
                                f"cgroup {path} {field} counter {name} increased by {delta}"
                            )
            pressure, level_pressure_reasons = pressure_window(
                left.get("pressure"),
                right.get("pressure"),
                elapsed_us,
                source=f"cgroup {path} memory",
                max_some_fraction=max_some_fraction,
                max_full_fraction=max_full_fraction,
            )
            level_result["pressure"] = pressure
            reasons.extend(level_pressure_reasons)
            before_swap_current = left.get("swap_current_bytes")
            after_swap_current = right.get("swap_current_bytes")
            if before_swap_current is not None and after_swap_current is not None:
                swap_delta = int(after_swap_current) - int(before_swap_current)
                level_result["swap_current_delta_bytes"] = swap_delta
                if swap_delta > 0:
                    reasons.append(
                        f"cgroup {path} swap current increased by {swap_delta} bytes"
                    )
        elif before_cgroup.get("version") == 1:
            for field in ("failcnt", "memsw_failcnt"):
                left_value = left.get(field)
                right_value = right.get(field)
                if left_value is not None and right_value is not None:
                    delta = int(right_value) - int(left_value)
                    level_result[f"{field}_delta"] = delta
                    if delta < 0:
                        reasons.append(f"cgroup {path} {field} moved backwards")
                    elif delta > 0:
                        reasons.append(f"cgroup {path} {field} increased by {delta}")
            under_oom = (right.get("oom_control") or {}).get("under_oom")
            level_result["under_oom_after"] = under_oom
            if under_oom:
                reasons.append(f"cgroup {path} reported under_oom")
            before_memsw = left.get("memsw_current_bytes")
            before_memory = left.get("current_bytes")
            after_memsw = right.get("memsw_current_bytes")
            after_memory = right.get("current_bytes")
            if None not in (before_memsw, before_memory, after_memsw, after_memory):
                before_swap_bytes = int(before_memsw) - int(before_memory)
                after_swap_bytes = int(after_memsw) - int(after_memory)
                swap_delta = after_swap_bytes - before_swap_bytes
                level_result["derived_swap_delta_bytes"] = swap_delta
                if swap_delta > 0:
                    reasons.append(
                        f"cgroup {path} derived swap use increased by {swap_delta} bytes"
                    )
        cgroup_levels.append(level_result)

    return {
        "valid": not reasons,
        "reasons": reasons,
        "elapsed_us": elapsed_us,
        "host_pressure": host_pressure,
        "host_swap_used_delta_kib": host_swap_delta_kib,
        "cgroup_identity_before": before_identity,
        "cgroup_identity_after": after_identity,
        "cgroup_levels": cgroup_levels,
    }


def default_memory_cap_kib(available_kib: int, fraction: float) -> int:
    return min(8 * 1024 * 1024, int(available_kib * fraction))


def bounded_increment(
    remaining: int,
    configured_chunk: int,
    slope_kib: float,
    max_increment_kib: int,
) -> int:
    by_memory = max(1, int(max_increment_kib / max(slope_kib, 1.0)))
    return min(remaining, configured_chunk, by_memory)


def check_increment_admission(
    *,
    count: int,
    cap_kib: int,
    current_rss_kib: int,
    slope_kib: float,
    host: Mapping[str, Any],
    available_fraction: float,
    min_available_kib: int,
) -> dict[str, int | float]:
    increment_kib = int(count * slope_kib)
    projected_rss_kib = current_rss_kib + increment_kib
    effective_available_kib = int(host["effective_available_kib"])
    fraction_limit_kib = int(effective_available_kib * available_fraction)
    if projected_rss_kib > cap_kib:
        raise ValueError(
            f"bounded increment projects child RSS {projected_rss_kib / KIB_PER_MIB:.1f} "
            f"MiB above cap {cap_kib / KIB_PER_MIB:.1f} MiB"
        )
    if increment_kib > fraction_limit_kib:
        raise ValueError(
            f"bounded increment projects {increment_kib / KIB_PER_MIB:.1f} MiB, above "
            f"{available_fraction:.0%} of current host/cgroup headroom"
        )
    if effective_available_kib - increment_kib < min_available_kib:
        raise ValueError(
            "bounded increment would breach the declared post-sample availability floor"
        )
    return {
        "authorized_processes": count,
        "slope_kib_per_process": slope_kib,
        "projected_increment_kib": increment_kib,
        "projected_child_rss_kib": projected_rss_kib,
        "effective_available_kib": effective_available_kib,
        "fraction_limit_kib": fraction_limit_kib,
        "min_available_kib": min_available_kib,
    }


def check_post_snapshot(
    snapshot: Mapping[str, Any],
    host: Mapping[str, Any],
    *,
    cap_kib: int,
    min_available_kib: int,
) -> None:
    rss_kib = int(snapshot["metrics_kib"]["rss_kib"])
    if rss_kib > cap_kib:
        raise ValueError(
            f"child RSS {rss_kib / KIB_PER_MIB:.1f} MiB breached the declared cap"
        )
    available_kib = int(host["effective_available_kib"])
    if available_kib < min_available_kib:
        raise ValueError(
            f"post-sample host/cgroup headroom {available_kib / KIB_PER_MIB:.1f} MiB "
            f"breached floor {min_available_kib / KIB_PER_MIB:.1f} MiB"
        )


def runtime_order(repetition: int, count_index: int) -> tuple[str, str]:
    return ("dream", "otp") if (repetition + count_index) % 2 == 0 else ("otp", "dream")


def build_summaries(pairs: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    pair_ids: set[str] = set()
    observations: list[Mapping[str, Any]] = []
    for pair in pairs:
        pair_id = str(pair["pair_id"])
        if pair_id in pair_ids:
            raise ValueError(f"duplicate matched block {pair_id}")
        pair_ids.add(pair_id)
        repetition = int(pair["repetition"])
        count = int(pair["worker_count"])
        for runtime in ("dream", "otp"):
            if runtime not in pair:
                raise ValueError(
                    f"matched block {pair_id} has no {runtime} observation"
                )
            observation = pair[runtime]
            if observation["runtime"] != runtime:
                raise ValueError(
                    f"matched block {pair_id} labels {runtime} as "
                    f"{observation['runtime']}"
                )
            if int(observation["repetition"]) != repetition:
                raise ValueError(f"matched block {pair_id} has inconsistent repetition")
            if int(observation["worker_count"]) != count:
                raise ValueError(
                    f"matched block {pair_id} has inconsistent worker count"
                )
            observations.append(observation)

    groups: dict[tuple[str, int], list[Mapping[str, Any]]] = defaultdict(list)
    for observation in observations:
        groups[(str(observation["runtime"]), int(observation["worker_count"]))].append(
            observation
        )
    runtimes: dict[str, Any] = defaultdict(dict)
    for (runtime, count), rows in sorted(groups.items()):
        runtimes[runtime][str(count)] = {
            "sample_count": len(rows),
            "baseline_kib": {
                metric: summarize(
                    [row["baseline"]["metrics_kib"][metric] for row in rows]
                )
                for metric in METRICS
            },
            "total_kib": {
                metric: summarize(
                    [row["sample"]["metrics_kib"][metric] for row in rows]
                )
                for metric in METRICS
            },
            "marginal_kib": {
                metric: summarize([row["marginal_kib"][metric] for row in rows])
                for metric in METRICS
            },
            "marginal_per_process_kib": {
                metric: (
                    summarize([row["marginal_per_process_kib"][metric] for row in rows])
                    if count
                    else None
                )
                for metric in METRICS
            },
        }

    comparisons: dict[str, Any] = {}
    counts = sorted({int(pair["worker_count"]) for pair in pairs})
    for count in counts:
        if count == 0:
            continue
        count_pairs = [pair for pair in pairs if int(pair["worker_count"]) == count]
        ratios: dict[str, Any] = {}
        for metric in METRICS:
            ratio_values: list[float] = []
            excluded: list[dict[str, Any]] = []
            for pair in count_pairs:
                dream_value = pair["dream"]["marginal_per_process_kib"][metric]
                otp_value = pair["otp"]["marginal_per_process_kib"][metric]
                if dream_value is None or dream_value <= 0:
                    excluded.append(
                        {"pair_id": pair["pair_id"], "reason": "nonpositive_dream"}
                    )
                elif otp_value is None or otp_value <= 0:
                    excluded.append(
                        {"pair_id": pair["pair_id"], "reason": "nonpositive_otp"}
                    )
                else:
                    ratio_values.append(dream_value / otp_value)
            ratio_values = [value for value in ratio_values]
            ratios[metric] = {
                "summary": summarize(ratio_values) if ratio_values else None,
                "excluded_pairs": excluded,
                "interpretation": "descriptive only",
            }
        comparisons[str(count)] = {
            "matched_pair_ids": [pair["pair_id"] for pair in count_pairs],
            "dream_minus_otp_marginal_per_process_kib": {
                metric: summarize(
                    [
                        pair["dream"]["marginal_per_process_kib"][metric]
                        - pair["otp"]["marginal_per_process_kib"][metric]
                        for pair in count_pairs
                    ]
                )
                for metric in METRICS
            },
            "matched_dream_to_otp_ratio": ratios,
            "inference": {
                "eligible": False,
                "reason": (
                    "the foundation packet is descriptive; it does not declare a "
                    "relative margin or a fixed retained inference design"
                ),
            },
        }
    return {"runtimes": dict(runtimes), "comparisons": comparisons}


def command_output(
    command: Sequence[str],
    *,
    environment: Mapping[str, str],
    global_deadline: float | None,
    timeout_seconds: float = 300,
) -> str:
    return subprocess.run(
        list(command),
        cwd=ROOT,
        check=True,
        text=True,
        capture_output=True,
        env=dict(environment),
        timeout=remaining_timeout(
            global_deadline, timeout_seconds, f"command {' '.join(command[:2])}"
        ),
    ).stdout.strip()


def pinned_otp_version() -> str:
    text = (ROOT / "mise.toml").read_text(encoding="utf-8")
    match = PINNED_OTP_PATTERN.search(text)
    if match is None:
        raise ValueError("mise.toml has no pinned Erlang version")
    return match.group(1)


def otp_identity(
    erl: pathlib.Path,
    *,
    pinned: bool,
    environment: Mapping[str, str],
    global_deadline: float | None,
) -> dict[str, Any]:
    otp_release = command_output(
        [
            os.fspath(erl),
            "+S",
            "1:1",
            "-noshell",
            "-eval",
            'io:format("~s",[erlang:system_info(otp_release)]),halt().',
        ],
        environment=environment,
        global_deadline=global_deadline,
    )
    root = pathlib.Path(
        command_output(
            [
                os.fspath(erl),
                "+S",
                "1:1",
                "-noshell",
                "-eval",
                'io:format("~s",[code:root_dir()]),halt().',
            ],
            environment=environment,
            global_deadline=global_deadline,
        )
    ).resolve()
    version_file = root / "releases" / otp_release / "OTP_VERSION"
    full_version = (
        version_file.read_text(encoding="ascii").strip()
        if version_file.is_file()
        else otp_release
    )
    expected = pinned_otp_version()
    if pinned and full_version != expected:
        fail(f"mise OTP is {full_version}, expected pinned {expected}")
    emulator_candidates = [
        root / "bin/beam.smp",
        *sorted(root.glob("erts-*/bin/beam.smp")),
    ]
    emulator = next(
        (path.resolve() for path in emulator_candidates if path.is_file()), None
    )
    system_version = command_output(
        [
            os.fspath(erl),
            "+S",
            "1:1",
            "-noshell",
            "-eval",
            'io:format("~s",[erlang:system_info(system_version)]),halt().',
        ],
        environment=environment,
        global_deadline=global_deadline,
    )
    return {
        "pin_status": "mise-pinned" if pinned else "explicit-override-unpinned",
        "expected_version": expected,
        "full_version": full_version,
        "otp_release": otp_release,
        "system_version": system_version,
        "root": os.fspath(root),
        "erl_wrapper": os.fspath(erl),
        "erl_wrapper_sha256": sha256_file(erl),
        "emulator": os.fspath(emulator) if emulator else None,
        "emulator_sha256": sha256_file(emulator) if emulator else None,
    }


def resolve_tools(
    args: argparse.Namespace,
    *,
    environment: Mapping[str, str],
    global_deadline: float | None,
) -> tuple[pathlib.Path, pathlib.Path, dict[str, Any]]:
    override = args.erl is not None
    erl = (
        pathlib.Path(args.erl).resolve()
        if override
        else pathlib.Path(
            command_output(
                ["mise", "which", "-C", str(ROOT), "erl"],
                environment=environment,
                global_deadline=global_deadline,
            )
        ).resolve()
    )
    if not erl.is_file() or not os.access(erl, os.X_OK):
        fail(f"pinned erl is not executable: {erl}")
    otp = otp_identity(
        erl,
        pinned=not override,
        environment=environment,
        global_deadline=global_deadline,
    )

    if args.dream_bin:
        dream = pathlib.Path(args.dream_bin).resolve()
    else:
        target = pathlib.Path(
            json.loads(
                command_output(
                    ["cargo", "metadata", "--no-deps", "--format-version", "1"],
                    environment=environment,
                    global_deadline=global_deadline,
                )
            )["target_directory"]
        )
        dream = target / "release/dreamvm"
    if not dream.is_file() or not os.access(dream, os.X_OK):
        fail(
            f"DREAM executable is missing: {dream}; run "
            "`cargo build --release -p dreamvm-cli`"
        )
    return dream, erl, otp


def subject_commands(
    dream: pathlib.Path,
    erl: pathlib.Path,
    count: int,
    chunk_processes: int,
    control_path: pathlib.Path,
    hold_ms: int,
    payload_mode: str = "empty",
) -> dict[str, list[str]]:
    fixture_charlist = (
        "[" + ",".join(str(byte) for byte in os.fsencode(FIXTURE.with_suffix(""))) + "]"
    )
    control_charlist = (
        "[" + ",".join(str(byte) for byte in os.fsencode(control_path)) + "]"
    )
    payload_arguments = [] if payload_mode == "empty" else [payload_mode]
    payload_suffix = "" if payload_mode == "empty" else f",{payload_mode}"
    arity = 4 if payload_mode == "empty" else 5
    return {
        "dream": [
            os.fspath(dream),
            "run",
            os.fspath(FIXTURE),
            f"spawn_idle:run_chunked/{arity}",
            str(count),
            str(chunk_processes),
            control_charlist,
            str(hold_ms),
            *payload_arguments,
        ],
        "otp": [
            os.fspath(erl),
            "+S",
            "1:1",
            "+sbwt",
            "none",
            "-noshell",
            "-eval",
            f"{{module,spawn_idle}}=code:load_abs({fixture_charlist}),"
            f"spawn_idle:run_chunked({count},{chunk_processes},"
            f"{control_charlist},{hold_ms}{payload_suffix}),halt().",
        ],
    }


def open_control_writer(
    path: pathlib.Path,
    process: subprocess.Popen[bytes],
    timeout_seconds: float,
    global_deadline: float | None = None,
) -> int:
    deadline = time.monotonic() + remaining_timeout(
        global_deadline, timeout_seconds, "opening control FIFO"
    )
    while time.monotonic() < deadline:
        try:
            return os.open(path, os.O_WRONLY | os.O_NONBLOCK)
        except OSError as error:
            if error.errno != errno.ENXIO:
                raise
            if process.poll() is not None:
                raise ValueError(
                    f"child exited before opening control FIFO (exit={process.returncode})"
                ) from error
            require_deadline(global_deadline, "opening control FIFO")
            time.sleep(0.01)
    raise ValueError("child did not open the control FIFO before timeout")


def authorize_chunk(
    writer: int, count: int, global_deadline: float | None = None
) -> None:
    require_deadline(global_deadline, f"authorizing process chunk {count}")
    encoded = f"{count:012d}".encode("ascii")
    if len(encoded) != 12:
        raise ValueError(f"authorization count {count} exceeds fixed-width protocol")
    written = 0
    while written < len(encoded):
        written += os.write(writer, encoded[written:])


def measure_population(
    runtime: str,
    command: Sequence[str],
    target: int,
    timeout_seconds: float,
    control_path: pathlib.Path,
    *,
    cap_kib: int,
    min_available_kib: int,
    available_fraction: float,
    configured_chunk: int,
    max_increment_kib: int,
    initial_slope_kib: float,
    observed_slope_multiplier: float,
    observed_slope_floor_kib: float,
    environment: Mapping[str, str],
    global_deadline: float | None,
    max_memory_psi_some_fraction: float,
    max_memory_psi_full_fraction: float,
    max_host_swap_delta_kib: int,
    failure_evidence: dict[str, Any] | None = None,
) -> dict[str, Any]:
    host_before_child = host_memory_snapshot()
    child_environment = dict(environment)
    child_environment["ERL_CRASH_DUMP"] = os.fspath(
        control_path.parent / f"{runtime}-erl_crash.dump"
    )
    if runtime == "dream":
        child_environment["DREAMVM_SCHEDULERS"] = "1"
    session = ChildSession(
        runtime,
        command,
        target,
        environment=child_environment,
        working_directory=control_path.parent,
    )
    writer: int | None = None
    progress: list[dict[str, Any]] = []

    def retain_rejected_window(
        scope: str,
        process_count: int,
        spawned_workers: int,
        snapshot: Mapping[str, Any],
        before: Mapping[str, Any],
        after: Mapping[str, Any],
        health: Mapping[str, Any],
    ) -> None:
        if failure_evidence is not None:
            failure_evidence["rejected_memory_window"] = {
                "scope": scope,
                "observed_process_count": process_count,
                "spawned_worker_count": spawned_workers,
                "snapshot": snapshot,
                "host_before": before,
                "host_after": after,
                "health_window": health,
                "control_progress": list(progress),
            }

    try:
        assert session.process is not None
        session.wait_for_progress(0, timeout_seconds, global_deadline)
        writer = open_control_writer(
            control_path, session.process, timeout_seconds, global_deadline
        )
        initial_count, initial_ready_ns = session.wait_for_progress(
            0, timeout_seconds, global_deadline
        )
        initial_snapshot = session.snapshot(initial_count, initial_ready_ns)
        initial_vmsize = initial_snapshot["proc"]["status"].get("VmSize")
        if initial_vmsize is None:
            raise ValueError("initial control snapshot has no VmSize for RLIMIT_AS")
        address_space_limit_kib = int(initial_vmsize) + cap_kib
        address_space_limit = apply_address_space_limit(
            session.process.pid, address_space_limit_kib
        )
        if target == 0:
            host_before = host_memory_snapshot(subject_pid=session.process.pid)
            authorize_chunk(writer, 0, global_deadline)
            final_count, final_ready_ns = session.wait_for_progress(
                0, timeout_seconds, global_deadline
            )
            final_snapshot = session.snapshot(final_count, final_ready_ns)
            host_after = host_memory_snapshot(subject_pid=session.process.pid)
            window = memory_health_window(
                host_before,
                host_after,
                max_some_fraction=max_memory_psi_some_fraction,
                max_full_fraction=max_memory_psi_full_fraction,
                max_host_swap_delta_kib=max_host_swap_delta_kib,
            )
            if not window["valid"]:
                retain_rejected_window(
                    "zero-worker",
                    final_count,
                    0,
                    final_snapshot,
                    host_before,
                    host_after,
                    window,
                )
                raise ValueError(
                    "invalid zero-worker memory window: " + "; ".join(window["reasons"])
                )
            check_post_snapshot(
                final_snapshot,
                host_after,
                cap_kib=cap_kib,
                min_available_kib=min_available_kib,
            )
            whole_child_health = memory_health_window(
                host_before_child,
                host_after,
                max_some_fraction=max_memory_psi_some_fraction,
                max_full_fraction=max_memory_psi_full_fraction,
                max_host_swap_delta_kib=max_host_swap_delta_kib,
            )
            if not whole_child_health["valid"]:
                retain_rejected_window(
                    "whole-child",
                    final_count,
                    0,
                    final_snapshot,
                    host_before_child,
                    host_after,
                    whole_child_health,
                )
                raise ValueError(
                    f"invalid {runtime} whole-child memory window: "
                    + "; ".join(whole_child_health["reasons"])
                )
            return {
                "baseline": initial_snapshot,
                "snapshot": final_snapshot,
                "progress": [
                    {
                        "spawned": 0,
                        "snapshot": final_snapshot,
                        "host_after": host_after,
                        "health_window": window,
                    }
                ],
                "address_space_limit": address_space_limit,
                "final_safety_slope_kib_per_process": initial_slope_kib,
                "whole_child_health_window": whole_child_health,
            }

        spawned = 0
        current_snapshot = initial_snapshot
        slope_kib = initial_slope_kib
        while spawned < target:
            remaining = target - spawned
            chunk = bounded_increment(
                remaining, configured_chunk, slope_kib, max_increment_kib
            )
            require_deadline(global_deadline, f"{runtime} process population {spawned}")
            host_before = host_memory_snapshot(subject_pid=session.process.pid)
            admission = check_increment_admission(
                count=chunk,
                cap_kib=cap_kib,
                current_rss_kib=int(current_snapshot["metrics_kib"]["rss_kib"]),
                slope_kib=slope_kib,
                host=host_before,
                available_fraction=available_fraction,
                min_available_kib=min_available_kib,
            )
            authorize_chunk(writer, chunk, global_deadline)
            spawned += chunk
            process_count, ready_ns = session.wait_for_progress(
                spawned, timeout_seconds, global_deadline
            )
            next_snapshot = session.snapshot(process_count, ready_ns)
            host_after = host_memory_snapshot(subject_pid=session.process.pid)
            window = memory_health_window(
                host_before,
                host_after,
                max_some_fraction=max_memory_psi_some_fraction,
                max_full_fraction=max_memory_psi_full_fraction,
                max_host_swap_delta_kib=max_host_swap_delta_kib,
            )
            if not window["valid"]:
                retain_rejected_window(
                    "chunk",
                    process_count,
                    spawned,
                    next_snapshot,
                    host_before,
                    host_after,
                    window,
                )
                raise ValueError(
                    f"invalid {runtime} memory window at {spawned} workers: "
                    + "; ".join(window["reasons"])
                )
            check_post_snapshot(
                next_snapshot,
                host_after,
                cap_kib=cap_kib,
                min_available_kib=min_available_kib,
            )
            rss_delta = int(next_snapshot["metrics_kib"]["rss_kib"]) - int(
                current_snapshot["metrics_kib"]["rss_kib"]
            )
            measured_slope = max(0.0, rss_delta / chunk)
            slope_kib = max(
                observed_slope_floor_kib,
                measured_slope * observed_slope_multiplier,
            )
            progress.append(
                {
                    "spawned": spawned,
                    "authorized_processes": chunk,
                    "admission": admission,
                    "measured_rss_slope_kib_per_process": measured_slope,
                    "next_safety_slope_kib_per_process": slope_kib,
                    "snapshot": next_snapshot,
                    "host_before": host_before,
                    "host_after": host_after,
                    "health_window": window,
                }
            )
            current_snapshot = next_snapshot
        whole_child_health = memory_health_window(
            host_before_child,
            progress[-1]["host_after"],
            max_some_fraction=max_memory_psi_some_fraction,
            max_full_fraction=max_memory_psi_full_fraction,
            max_host_swap_delta_kib=max_host_swap_delta_kib,
        )
        if not whole_child_health["valid"]:
            retain_rejected_window(
                "whole-child",
                process_count,
                target,
                current_snapshot,
                host_before_child,
                progress[-1]["host_after"],
                whole_child_health,
            )
            raise ValueError(
                f"invalid {runtime} whole-child memory window: "
                + "; ".join(whole_child_health["reasons"])
            )
        baseline_swap = int(initial_snapshot["proc"]["status"].get("VmSwap", 0))
        sample_swap = int(current_snapshot["proc"]["status"].get("VmSwap", 0))
        if sample_swap > baseline_swap:
            raise ValueError(
                f"{runtime} subject VmSwap increased by {sample_swap - baseline_swap} KiB"
            )
        return {
            "baseline": initial_snapshot,
            "snapshot": current_snapshot,
            "progress": progress,
            "address_space_limit": address_space_limit,
            "final_safety_slope_kib_per_process": slope_kib,
            "whole_child_health_window": whole_child_health,
        }
    finally:
        if writer is not None:
            os.close(writer)
        session.close()


def arguments(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--counts", type=parse_counts, default=parse_counts("10000,100000")
    )
    parser.add_argument(
        "--payload",
        choices=tuple(PAYLOAD_ENTRY_COUNTS),
        default="empty",
        help="worker mode: empty, 256 floats, 64 mixed tuples, or map_work then park",
    )
    parser.add_argument("--repetitions", type=positive_integer, default=3)
    parser.add_argument(
        "--readiness-timeout-seconds", type=positive_integer, default=300
    )
    parser.add_argument(
        "--global-timeout-seconds",
        type=positive_float,
        default=DEFAULT_GLOBAL_TIMEOUT_SECONDS,
    )
    parser.add_argument("--hold-ms", type=positive_integer, default=600_000)
    parser.add_argument("--memory-cap-mib", type=positive_integer)
    parser.add_argument(
        "--max-processes", type=positive_integer, default=DEFAULT_MAX_PROCESSES
    )
    parser.add_argument(
        "--assumed-kib-per-process",
        type=positive_integer,
        default=DEFAULT_ASSUMED_KIB_PER_PROCESS,
    )
    parser.add_argument(
        "--chunk-processes", type=positive_integer, default=DEFAULT_CHUNK_PROCESSES
    )
    parser.add_argument(
        "--max-increment-mib", type=positive_integer, default=DEFAULT_MAX_INCREMENT_MIB
    )
    parser.add_argument(
        "--min-available-mib", type=positive_integer, default=DEFAULT_MIN_AVAILABLE_MIB
    )
    parser.add_argument(
        "--max-available-fraction",
        type=safety_fraction,
        default=DEFAULT_MAX_AVAILABLE_FRACTION,
    )
    parser.add_argument(
        "--observed-slope-multiplier",
        type=positive_float,
        default=DEFAULT_OBSERVED_SLOPE_MULTIPLIER,
    )
    parser.add_argument(
        "--observed-slope-floor-kib",
        type=positive_integer,
        default=DEFAULT_OBSERVED_SLOPE_FLOOR_KIB,
    )
    parser.add_argument(
        "--max-memory-psi-some-fraction",
        type=nonnegative_fraction,
        default=DEFAULT_MAX_MEMORY_PSI_SOME_FRACTION,
    )
    parser.add_argument(
        "--max-memory-psi-full-fraction",
        type=nonnegative_fraction,
        default=DEFAULT_MAX_MEMORY_PSI_FULL_FRACTION,
    )
    parser.add_argument(
        "--max-host-swap-delta-kib",
        type=nonnegative_integer,
        default=DEFAULT_MAX_HOST_SWAP_DELTA_KIB,
    )
    parser.add_argument("--dream-bin", type=pathlib.Path)
    parser.add_argument("--erl", type=pathlib.Path)
    parser.add_argument("--output", type=pathlib.Path,
                        help="raw session JSON destination outside DREAM and erly checkouts")
    args = parser.parse_args(argv)
    if args.output is not None and any(
        (parent / ".git").exists()
        and ((parent / "crates/dreamvm").is_dir()
             or (parent / "crates/erly-symbols").is_dir())
        for parent in args.output.resolve().parents
    ):
        parser.error("--output must be outside DREAM and erly checkouts")
    return args


def host_provenance(
    initial_memory: Mapping[str, Any], environment_provenance: Mapping[str, Any]
) -> dict[str, Any]:
    cpuinfo = pathlib.Path("/proc/cpuinfo").read_text(
        encoding="ascii", errors="replace"
    )
    model_names = set()
    for line in cpuinfo.splitlines():
        name, separator, value = line.partition(":")
        if separator and name.strip() in {"model name", "Hardware"}:
            model_names.add(value.strip())
    affinity = (
        sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None
    )
    libc_name, libc_version = platform.libc_ver()
    as_soft, as_hard = resource.getrlimit(resource.RLIMIT_AS)
    return {
        "kernel": platform.uname()._asdict(),
        "cpu": {
            "logical_count": os.cpu_count(),
            "affinity_cpus": affinity,
            "model_names": sorted(model_names),
        },
        "memory": initial_memory,
        "allocator": {
            "libc": libc_name or None,
            "libc_version": libc_version or None,
            "inputs": environment_provenance["allocator_inputs"],
            "note": "linked allocator is not introspected beyond libc and environment",
        },
        "resource_limits": {
            "rlimit_as_soft": None if as_soft == resource.RLIM_INFINITY else as_soft,
            "rlimit_as_hard": None if as_hard == resource.RLIM_INFINITY else as_hard,
        },
    }


def packet_document(
    args: argparse.Namespace,
    *,
    started_unix_ns: int,
    status: str,
    environment_provenance: Mapping[str, Any],
    dream: pathlib.Path | None,
    otp: Mapping[str, Any] | None,
    initial_host: Mapping[str, Any] | None,
    cap_kib: int | None,
    pairs: Sequence[Mapping[str, Any]],
    partial_blocks: Sequence[Mapping[str, Any]],
    attempts: Sequence[Mapping[str, Any]],
    partial_observations: Sequence[Mapping[str, Any]],
    failure: Mapping[str, Any] | None,
) -> dict[str, Any]:
    provenance: dict[str, Any] = {
        "script": os.fspath(SCRIPT.relative_to(ROOT)),
        "script_sha256": sha256_file(SCRIPT),
        "fixture": os.fspath(FIXTURE.relative_to(ROOT)),
        "fixture_sha256": sha256_file(FIXTURE),
        "platform": sys.platform,
        "page_size_bytes": os.sysconf("SC_PAGE_SIZE"),
        "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"),
        "runtime_environment": dict(environment_provenance),
    }
    if dream is not None:
        provenance["dream_bin"] = os.fspath(dream)
        provenance["dream_bin_sha256"] = sha256_file(dream)
    if otp is not None:
        provenance["otp"] = dict(otp)
    if initial_host is not None:
        provenance["host"] = host_provenance(initial_host, environment_provenance)

    available_kib = (
        int(initial_host["effective_available_kib"])
        if initial_host is not None
        else None
    )
    min_available_kib = args.min_available_mib * KIB_PER_MIB
    return {
        "schema": "dreamvm-process-density-v3",
        "schema_version": 3,
        "measurement": "dreamvm_process_density",
        "campaign": {
            "status": status,
            "started_unix_ns": started_unix_ns,
            "finished_unix_ns": time.time_ns(),
            "failure": dict(failure) if failure is not None else None,
        },
        "provenance": provenance,
        "configuration": {
            "counts": list(args.counts),
            "payload_mode": args.payload,
            "payload_entries_per_worker": PAYLOAD_ENTRY_COUNTS[args.payload],
            "repetitions": args.repetitions,
            "readiness_timeout_seconds": args.readiness_timeout_seconds,
            "global_timeout_seconds": args.global_timeout_seconds,
            "hold_ms": args.hold_ms,
            "memory_safety": {
                "effective_available_kib_at_start": available_kib,
                "cap_kib": cap_kib,
                "max_processes": args.max_processes,
                "initial_assumed_kib_per_process": args.assumed_kib_per_process,
                "chunk_processes": args.chunk_processes,
                "max_increment_kib": args.max_increment_mib * KIB_PER_MIB,
                "min_available_kib": min_available_kib,
                "max_available_fraction": args.max_available_fraction,
                "observed_slope_multiplier": args.observed_slope_multiplier,
                "observed_slope_floor_kib": args.observed_slope_floor_kib,
                "max_memory_psi_some_fraction": (args.max_memory_psi_some_fraction),
                "max_memory_psi_full_fraction": (args.max_memory_psi_full_fraction),
                "max_host_swap_delta_kib": args.max_host_swap_delta_kib,
                "control_protocol": "FIFO-gated fixed-width process increments",
                "enforcement": (
                    "one child supplies its zero-worker baseline and target snapshot; "
                    "the parent applies RLIMIT_AS after baseline observation"
                ),
            },
            "runtime_order": "adjacent alternating DREAM and OTP blocks",
            "required_actual_scheduler_topology": {
                "schedulers": 1,
                "schedulers_online": 1,
            },
            "otp_scheduler_flags": ["+S", "1:1", "+sbwt", "none"],
        },
        "attempts": list(attempts),
        "partial_blocks": list(partial_blocks),
        "partial_observations": list(partial_observations),
        "pairs": list(pairs),
        "summaries": build_summaries(pairs) if pairs else None,
        "interpretation": (
            "Idle aggregate host-process foundation only. Signed same-PID "
            "marginals and matched DREAM-minus-OTP contrasts are descriptive. "
            "The packet makes no noninferiority or capacity claim and does not "
            "complete the RA-0 VM-owned density decomposition."
        ),
    }


def write_packet(output: pathlib.Path | None, packet: Mapping[str, Any]) -> None:
    encoded = json.dumps(packet, indent=2, sort_keys=True) + "\n"
    if output is None:
        sys.stdout.write(encoded)
    else:
        output.write_text(encoded, encoding="utf-8")


def main(argv: Sequence[str] | None = None) -> int:
    args = arguments(argv)
    started_unix_ns = time.time_ns()
    global_deadline = time.monotonic() + args.global_timeout_seconds
    environment, environment_provenance = runtime_environment()
    pairs: list[dict[str, Any]] = []
    partial_blocks: list[dict[str, Any]] = []
    attempts: list[dict[str, Any]] = []
    partial_observations: list[dict[str, Any]] = []
    dream: pathlib.Path | None = None
    otp: dict[str, Any] | None = None
    initial_host: dict[str, Any] | None = None
    cap_kib: int | None = None
    previous_handlers = install_signal_handlers()
    previous_timer = signal.getitimer(signal.ITIMER_REAL)
    signal.setitimer(signal.ITIMER_REAL, args.global_timeout_seconds)
    try:
        if not sys.platform.startswith("linux"):
            fail("Linux /proc is required")
        if not FIXTURE.is_file():
            fail(f"committed fixture is missing: {FIXTURE}")
        for required in (
            pathlib.Path("/proc/self/status"),
            pathlib.Path("/proc/self/smaps_rollup"),
        ):
            if not required.is_file():
                fail(f"required Linux proc source is unavailable: {required}")
        if max(args.counts) > args.max_processes:
            fail(
                f"requested N={max(args.counts)} exceeds "
                f"--max-processes={args.max_processes}"
            )

        dream, erl, otp = resolve_tools(
            args, environment=environment, global_deadline=global_deadline
        )
        initial_host = host_memory_snapshot()
        available_kib = int(initial_host["effective_available_kib"])
        min_available_kib = args.min_available_mib * KIB_PER_MIB
        cap_kib = (
            args.memory_cap_mib * KIB_PER_MIB
            if args.memory_cap_mib
            else default_memory_cap_kib(available_kib, args.max_available_fraction)
        )
        fraction_cap_kib = int(available_kib * args.max_available_fraction)
        if cap_kib > fraction_cap_kib:
            fail(
                f"memory cap {cap_kib / KIB_PER_MIB:.1f} MiB exceeds the declared "
                f"{args.max_available_fraction:.0%} share of current "
                "host/cgroup headroom"
            )
        if available_kib - cap_kib < min_available_kib:
            fail("memory cap would breach the declared host/cgroup availability floor")

        observed_slope = {
            runtime: float(args.assumed_kib_per_process) for runtime in ("dream", "otp")
        }
        for repetition_index in range(args.repetitions):
            repetition = repetition_index + 1
            for count_index, count in enumerate(args.counts):
                order = runtime_order(repetition_index, count_index)
                block_host_before = host_memory_snapshot()
                block_observations: dict[str, dict[str, Any]] = {}
                for runtime in order:
                    require_deadline(
                        global_deadline,
                        f"repetition {repetition}, {runtime}, N={count}",
                    )
                    print(
                        f"perf-process-density: repetition {repetition}, "
                        f"{runtime}, N={count}",
                        file=sys.stderr,
                    )
                    attempt = {
                        "attempt_id": f"r{repetition}-n{count}-{runtime}",
                        "repetition": repetition,
                        "worker_count": count,
                        "runtime": runtime,
                        "status": "running",
                        "started_unix_ns": time.time_ns(),
                    }
                    attempts.append(attempt)
                    try:
                        with tempfile.TemporaryDirectory(
                            prefix="dreamvm-process-density-"
                        ) as directory:
                            control_path = pathlib.Path(directory) / "control.fifo"
                            os.mkfifo(control_path, 0o600)
                            command = subject_commands(
                                dream,
                                erl,
                                count,
                                args.chunk_processes,
                                control_path,
                                args.hold_ms,
                                args.payload,
                            )[runtime]
                            measurement = measure_population(
                                runtime,
                                command,
                                count,
                                args.readiness_timeout_seconds,
                                control_path,
                                cap_kib=cap_kib,
                                min_available_kib=min_available_kib,
                                available_fraction=args.max_available_fraction,
                                configured_chunk=args.chunk_processes,
                                max_increment_kib=(
                                    args.max_increment_mib * KIB_PER_MIB
                                ),
                                initial_slope_kib=observed_slope[runtime],
                                observed_slope_multiplier=(
                                    args.observed_slope_multiplier
                                ),
                                observed_slope_floor_kib=(
                                    args.observed_slope_floor_kib
                                ),
                                environment=environment,
                                global_deadline=global_deadline,
                                max_memory_psi_some_fraction=(
                                    args.max_memory_psi_some_fraction
                                ),
                                max_memory_psi_full_fraction=(
                                    args.max_memory_psi_full_fraction
                                ),
                                max_host_swap_delta_kib=(args.max_host_swap_delta_kib),
                                failure_evidence=attempt,
                            )
                        baseline = measurement["baseline"]
                        sample = measurement["snapshot"]
                        observed_delta = int(sample["reported_process_count"]) - int(
                            baseline["reported_process_count"]
                        )
                        if observed_delta != count:
                            raise ValueError(
                                f"{runtime} final process-count delta {observed_delta} "
                                f"does not match target {count}"
                            )
                        marginal, per_process = marginal_metrics(
                            sample, baseline, count
                        )
                        observation = {
                            "observation_id": attempt["attempt_id"],
                            "repetition": repetition,
                            "runtime": runtime,
                            "worker_count": count,
                            "baseline": baseline,
                            "sample": sample,
                            "control_progress": measurement["progress"],
                            "address_space_limit": measurement["address_space_limit"],
                            "whole_child_health_window": measurement[
                                "whole_child_health_window"
                            ],
                            "marginal_kib": marginal,
                            "marginal_per_process_kib": per_process,
                        }
                        block_observations[runtime] = observation
                        observed_slope[runtime] = float(
                            measurement["final_safety_slope_kib_per_process"]
                        )
                        attempt["status"] = "valid"
                        attempt["finished_unix_ns"] = time.time_ns()
                    except Exception as error:
                        attempt["status"] = "failed"
                        attempt["finished_unix_ns"] = time.time_ns()
                        attempt["failure"] = {
                            "type": type(error).__name__,
                            "message": str(error),
                        }
                        partial_observations.extend(block_observations.values())
                        raise
                block_host_after = host_memory_snapshot()
                block_health = memory_health_window(
                    block_host_before,
                    block_host_after,
                    max_some_fraction=args.max_memory_psi_some_fraction,
                    max_full_fraction=args.max_memory_psi_full_fraction,
                    max_host_swap_delta_kib=args.max_host_swap_delta_kib,
                )
                if not block_health["valid"]:
                    partial_blocks.append(
                        {
                            "pair_id": f"r{repetition}-n{count}",
                            "repetition": repetition,
                            "worker_count": count,
                            "runtime_order": list(order),
                            "validity": {
                                "valid": False,
                                "whole_block_health_window": block_health,
                            },
                            "dream": block_observations["dream"],
                            "otp": block_observations["otp"],
                        }
                    )
                    raise ValueError(
                        f"invalid matched block r{repetition}-n{count}: "
                        + "; ".join(block_health["reasons"])
                    )
                pairs.append(
                    {
                        "pair_id": f"r{repetition}-n{count}",
                        "repetition": repetition,
                        "worker_count": count,
                        "runtime_order": list(order),
                        "validity": {
                            "valid": True,
                            "basis": (
                                "both adjacent runtime observations passed topology, "
                                "process conservation, memory, pressure, swap, and "
                                "cleanup checks"
                            ),
                            "whole_block_health_window": block_health,
                        },
                        "dream": block_observations["dream"],
                        "otp": block_observations["otp"],
                    }
                )

        packet = packet_document(
            args,
            started_unix_ns=started_unix_ns,
            status="complete",
            environment_provenance=environment_provenance,
            dream=dream,
            otp=otp,
            initial_host=initial_host,
            cap_kib=cap_kib,
            pairs=pairs,
            partial_blocks=partial_blocks,
            attempts=attempts,
            partial_observations=partial_observations,
            failure=None,
        )
        write_packet(args.output, packet)
        return 0
    except Exception as error:
        status = (
            "deadline-expired"
            if isinstance(error, (HarnessDeadlineExceeded, subprocess.TimeoutExpired))
            else "interrupted"
            if isinstance(error, HarnessInterrupted)
            else "failed"
        )
        if args.output is not None:
            packet = packet_document(
                args,
                started_unix_ns=started_unix_ns,
                status=status,
                environment_provenance=environment_provenance,
                dream=dream,
                otp=otp,
                initial_host=initial_host,
                cap_kib=cap_kib,
                pairs=pairs,
                partial_blocks=partial_blocks,
                attempts=attempts,
                partial_observations=partial_observations,
                failure={"type": type(error).__name__, "message": str(error)},
            )
            write_packet(args.output, packet)
        raise
    finally:
        try:
            cleanup_active_children()
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            restore_signal_handlers(previous_handlers)
            if previous_timer != (0.0, 0.0):
                signal.setitimer(signal.ITIMER_REAL, *previous_timer)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except HarnessInterrupted as error:
        print(f"perf-process-density: {error}", file=sys.stderr)
        raise SystemExit(128 + error.signum) from error
    except HarnessDeadlineExceeded as error:
        fail(str(error))
    except (
        OSError,
        RuntimeError,
        subprocess.CalledProcessError,
        subprocess.TimeoutExpired,
        ValueError,
    ) as error:
        fail(str(error))
