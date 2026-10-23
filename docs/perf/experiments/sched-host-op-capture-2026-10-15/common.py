"""Private F293 qualification helpers; execution requires the PM's CPU lease."""

import ast
import hashlib
import json
import tomllib
import os
from pathlib import Path
import re
import subprocess
import time

INPUT = "docs/perf/experiments/sched-host-op-capture-inputs-2026-10-15.toml"
FIXTURES = ("jit_tailchain", "system_monitor_large_heap", "trace_port_lifecycle")
OTP_FIXTURES = ("erlang", "erts_internal", "lists")
SCRIPT_NAMES = ("common.py", "freeze.py", "smoke.py", "controller.py", "production_replay.py")
SOURCE_FILES = (
    "Cargo.toml", "Cargo.lock", "mise.toml", "rust-toolchain.toml",
    "crates/dreamvm-sched/Cargo.toml", "crates/dreamvm-sched/src/lib.rs",
    "crates/dreamvm-sched/src/beam.rs", "crates/dreamvm-sched/src/process_kernel.rs",
    "crates/dreamvm-sched/src/process_kernel_host_op_capture_perf.rs",
    "crates/dreamvm-sched/src/resident_store.rs", "crates/dreamvm-sched/src/host_attachment.rs",
    "crates/dreamvm-sched/src/run_loop/mod.rs", "crates/dreamvm-sched/src/run_loop/drain.rs",
    "crates/dreamvm-sched/benches/host_op_capture.rs",
    "crates/dreamvm-node-substrate/src/host_op.rs",
    "crates/dreamvm-process/src/table.rs", "crates/dreamvm-process/src/process.rs",
    "crates/dreamvm-alloc/src/accounting.rs", "crates/dreamvm-bif-erlang/src/trace.rs",
    "scripts/perf-fixed-compare.py", "scripts/perf-peak-rss.py", INPUT,
)


def utc():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def sha(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as source:
        for chunk in iter(lambda: source.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_json(path, value):
    with Path(path).open("x") as output:
        json.dump(value, output, indent=2)
        output.write("\n")


def git(root, *arguments):
    return subprocess.check_output(["git", "-C", str(root), *arguments], text=True).strip()


def source_identity(root):
    status = git(root, "status", "--porcelain", "--untracked-files=all")
    assert not status, (root, status)
    return {"root": str(root.resolve()), "commit": git(root, "rev-parse", "HEAD"),
            "tree": git(root, "rev-parse", "HEAD^{tree}"), "status": status}


def cpu_binding(cpus):
    records = {}
    for cpu in sorted(cpus):
        root = Path(f"/sys/devices/system/cpu/cpu{cpu}")
        record = {}
        for field in ("topology/core_id", "topology/physical_package_id",
                      "topology/thread_siblings_list", "topology/core_type",
                      "cpufreq/scaling_governor", "cpufreq/scaling_driver"):
            path = root / field
            record[field] = path.read_text().strip() if path.exists() else None
        records[str(cpu)] = record
    return {"cpus": records, "allowed_affinity": sorted(os.sched_getaffinity(0)),
            "topology": subprocess.check_output(
                ["lscpu", "-e=CPU,CORE,SOCKET,ONLINE"], text=True)}


def expected_digest(row, env):
    owners = row["owners"]
    total = int(env["DREAM_HOST_CAPTURE_TOTAL"])
    peer_total = int(env["DREAM_HOST_CAPTURE_PEER_TOTAL"])
    if row["work"] == "empty":
        return ";".join(f"owner={i}:empty-drives={total // owners}" for i in range(owners))
    if row["work"] == "compute":
        return ";".join(f"owner={i}:compute={total // owners}" for i in range(owners))
    receipt = "monitor-receipts" if row["work"] == "monitor" else "port-open-control-close-receipts"
    return ";".join([f"owner=0:{receipt}={total}",
                     *(f"owner={i}:peer-compute={peer_total}" for i in range(1, owners))])


def check_stdout(stdout, row, env, leg):
    driver_cpu = env["DREAM_HOST_CAPTURE_CPUS"].split(",")[0]
    assert re.findall(r"^runtime=current-thread driver_cpu=(\d+) driver_threads=1$", stdout, re.M) == [driver_cpu], stdout
    digest = re.findall(r"^work_digest=(\S+)$", stdout, re.M)
    assert digest == [expected_digest(row, env)], (row["name"], stdout)
    lazy = "true" if leg in {"candidate", "production"} else "false"
    assert re.search(rf"^ordinary_library=true test=false observers=false lazy={lazy} "
                     r"scope_bytes=\d+ eager_sender_bytes=\d+$", stdout, re.M), stdout
    match = re.search(r"^slots_and_service_polls=(.+)$", stdout, re.M)
    assert match, stdout
    counts = ast.literal_eval(match[1])
    assert len(counts) == row["owners"]
    assert all(len(pair) == 2 and all(type(n) is int and n >= 0 for n in pair) for pair in counts)
    return {"work_digest": digest[0], "slots_and_service_polls": counts}


def frozen_pair(out):
    baseline = json.loads((out / "baseline-binding.json").read_text())
    candidate = json.loads((out / "candidate-binding.json").read_text())
    for field in ("source", "source_files", "erly", "inputs_sha256", "library_profile",
                  "bench_profile", "rustc", "cargo", "build_environment", "qualification_scripts"):
        assert baseline[field] == candidate[field], field
    assert set(candidate["library_features"]) - set(baseline["library_features"]) == {"host-op-capture-lazy"}
    assert set(baseline["library_features"]) <= set(candidate["library_features"])
    for leg, binding in (("baseline", baseline), ("candidate", candidate)):
        assert sha(out / leg) == binding["binary_sha256"], leg
    assert sha(out / "inputs.toml") == baseline["inputs_sha256"]
    for relative, digest in baseline["qualification_scripts"].items():
        assert sha(out / relative) == digest, relative
    return baseline, candidate, tomllib.loads((out / "inputs.toml").read_text())
