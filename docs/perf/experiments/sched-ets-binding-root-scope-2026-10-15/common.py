"""Private F274 fixed-work qualification; execution requires the PM's lease."""

import hashlib
import json
import tomllib
import os
from pathlib import Path
import re
import subprocess
import time

TOOL_DIR = "docs/perf/experiments/sched-ets-binding-root-scope-2026-10-15"
INPUT = "docs/perf/experiments/sched-ets-binding-root-scope-inputs-2026-10-15.toml"
FIXTURE = "ets_binding_scope_probe"
OTP_FIXTURES = ("erlang", "erts_internal", "lists", "maps", "ets")
SCRIPT_NAMES = ("common.py", "freeze.py", "smoke.py", "controller.py")
ORDINARY_FEATURES = {"beam", "default", "native-processes", "ets-binding-bench"}
SOURCE_FILES = (
    "Cargo.toml", "Cargo.lock", "mise.toml", "rust-toolchain.toml",
    "crates/dreamvm-sched/Cargo.toml", "crates/dreamvm-sched/src/lib.rs",
    "crates/dreamvm-sched/src/beam.rs", "crates/dreamvm-sched/src/process_kernel.rs",
    "crates/dreamvm-sched/src/process_kernel_ets_binding_tests.rs",
    "crates/dreamvm-sched/src/root_inventory.rs", "crates/dreamvm-sched/src/task.rs",
    "crates/dreamvm-sched/src/resident_store.rs", "crates/dreamvm-sched/src/run_loop/mod.rs",
    "crates/dreamvm-sched/src/run_loop/drain.rs", "crates/dreamvm-sched/benches/ets_binding_scope.rs",
    "crates/dreamvm-process/src/table.rs", "crates/dreamvm-process/src/process.rs",
    "crates/dreamvm-interp/src/lib.rs", "crates/dreamvm-gc/src/heap.rs",
    "crates/dreamvm-term/src/execution_word/owned_term_visit.rs",
    "crates/dreamvm-term/src/execution_word/region_set/storage.rs",
    "crates/dreamvm/src/lib.rs", "crates/dreamvm-test-harness/src/lib.rs",
    "crates/dreamvm-test-fixtures/src/lib.rs", "crates/dreamvm-test-fixtures/fixtures/.provenance.toml",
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
        records[str(cpu)] = {}
        for field in ("topology/core_id", "topology/physical_package_id",
                      "topology/thread_siblings_list", "topology/core_type",
                      "cpufreq/scaling_governor", "cpufreq/scaling_driver"):
            path = root / field
            records[str(cpu)][field] = path.read_text().strip() if path.exists() else None
    return {"cpus": records, "allowed_affinity": sorted(os.sched_getaffinity(0)),
            "topology": subprocess.check_output(["lscpu", "-e=CPU,CORE,SOCKET,ONLINE"], text=True)}


def cpus_for(row):
    return [int(cpu) for cpu in row["env"]["DREAM_ETS_BINDING_CPUS"].split(",")]


def validate_inputs(inputs):
    shapes = {"one": ("match", 1, 0, 0), "batch": ("match", 16, 0, 0),
              "retained": ("match", 16, 64, 0), "collecting": ("match", 16, 64, 1),
              "wide": ("match", 64, 0, 0), "control": ("control", 1, 0, 0)}
    expected = {f"{case}-{owners}" for case in shapes for owners in (1, 4)}
    assert len(inputs["rows"]) == 12
    assert {row["label"] for row in inputs["rows"]} == expected
    assert inputs["baseline_features"] == ["ets-binding-bench"]
    assert inputs["candidate_features"] == ["ets-binding-bench", "ets-binding-root-scope"]
    for row in inputs["rows"]:
        env = row["env"]
        assert set(env) == {"DREAM_ETS_BINDING_WORK", "DREAM_ETS_BINDING_ROUNDS",
                            "DREAM_ETS_BINDING_ROWS", "DREAM_ETS_BINDING_RETAINED",
                            "DREAM_ETS_BINDING_GC", "DREAM_ETS_BINDING_CPUS"}
        case, owners = row["label"].rsplit("-", 1)
        cpus = cpus_for(row)
        assert len(cpus) == int(owners) and len(cpus) == len(set(cpus))
        assert cpus == ([2] if len(cpus) == 1 else [2, 3, 4, 5])
        assert (env["DREAM_ETS_BINDING_WORK"], int(env["DREAM_ETS_BINDING_ROWS"]),
                int(env["DREAM_ETS_BINDING_RETAINED"]), int(env["DREAM_ETS_BINDING_GC"])) == shapes[case]
        rounds = int(env["DREAM_ETS_BINDING_ROUNDS"])
        assert 0 < rounds <= 16_777_216 and rounds % len(cpus) == 0
        assert row["expected_digest"] == rounds * int(env["DREAM_ETS_BINDING_ROWS"])


def expected_digest(env):
    return str(int(env["DREAM_ETS_BINDING_ROUNDS"]) * int(env["DREAM_ETS_BINDING_ROWS"]))


def check_stdout(stdout, row, env):
    digests = re.findall(r"^work_digest=(\S+)$", stdout, re.M)
    assert digests == [expected_digest(env)], (row["label"], stdout)
    cpus = cpus_for(row)
    header = (f'work={env["DREAM_ETS_BINDING_WORK"]} rounds={env["DREAM_ETS_BINDING_ROUNDS"]} '
              f'rows={env["DREAM_ETS_BINDING_ROWS"]} retained={env["DREAM_ETS_BINDING_RETAINED"]} '
              f'gc={"true" if env["DREAM_ETS_BINDING_GC"] == "1" else "false"} '
              f'owners={len(cpus)} cpus={cpus}')
    assert stdout.splitlines().count(header) == 1, (row["label"], stdout)
    return {"work_digest": digests[0], "checked_header": header}


def check_runtime_files(out, binding):
    # Harness resolves non-OTP fixture_path through its compiled manifest path.
    # Compare that exact runtime path and the frozen copy outside measured work.
    for record in binding["runtime_files"]:
        assert sha(record["path"]) == record["sha256"], record["path"]
        assert sha(out / record["frozen_file"]) == record["sha256"], record["frozen_file"]


def frozen_pair(out):
    baseline = json.loads((out / "baseline-binding.json").read_text())
    candidate = json.loads((out / "candidate-binding.json").read_text())
    for field in ("source", "source_files", "erly", "inputs_sha256", "library_profile",
                  "bench_profile", "rustc", "cargo", "build_environment",
                  "qualification_scripts", "runtime_files", "build_source_before", "build_source_after"):
        assert baseline[field] == candidate[field], field
    assert set(baseline["library_features"]) == ORDINARY_FEATURES
    assert set(candidate["library_features"]) == ORDINARY_FEATURES | {"ets-binding-root-scope"}
    for leg, binding in (("baseline", baseline), ("candidate", candidate)):
        assert sha(out / leg) == binding["binary_sha256"], leg
        check_runtime_files(out, binding)
    assert sha(out / "inputs.toml") == baseline["inputs_sha256"]
    for relative, digest in baseline["qualification_scripts"].items():
        assert sha(out / relative) == digest, relative
    inputs = tomllib.loads((out / "inputs.toml").read_text())
    validate_inputs(inputs)
    return baseline, candidate, inputs
