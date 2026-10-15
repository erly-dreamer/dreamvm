"""Run serialized F274 A/A then seven interleaved A/B pairs per row.

Usage: controller.py --out DISK_DIRECTORY --quiet-evidence PRECHECK_JSON
Root must first obtain worker quiet acknowledgements, check active tools and
grant the timing lease. A fresh low-load precheck is evidence, not permission.
The runner preserves two warm samples plus fourteen AA and fourteen AB samples.
"""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True

from common import (SCRIPT_NAMES, check_runtime_files, check_stdout, cpu_binding,
                    cpus_for, expected_digest, frozen_pair, sha, utc, write_json)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--quiet-evidence", type=Path, required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    for name in SCRIPT_NAMES:
        assert sha(Path(__file__).parent / name) == sha(out / name), name
    baseline, candidate, inputs = frozen_pair(out)
    quiet = json.loads(args.quiet_evidence.read_text())
    cpus = {cpu for row in inputs["rows"] for cpu in cpus_for(row)}
    assert cpus <= set(map(int, quiet["selected_cpu_busy_percent"]))
    assert max(quiet["selected_cpu_busy_percent"][str(cpu)] for cpu in cpus) < 5
    observed = datetime.fromisoformat(quiet["time_utc"].replace("Z", "+00:00"))
    assert 0 <= (datetime.now(timezone.utc) - observed).total_seconds() < 120
    topology = cpu_binding(cpus)
    assert baseline["cpu_binding"]["cpus"] == candidate["cpu_binding"]["cpus"] == topology["cpus"]
    for leg, binding in (("baseline", baseline), ("candidate", candidate)):
        smoke = json.loads((out / (leg + "-smoke.json")).read_text())
        assert smoke["passed"] and smoke["timing_evidence"] is False
        assert smoke["binary_sha256"] == binding["binary_sha256"]
        assert smoke["binding_sha256"] == sha(out / (leg + "-binding.json"))
        assert smoke["inputs_sha256"] == binding["inputs_sha256"]
        assert len(smoke["records"]) == len(inputs["rows"])
        for row, record in zip(inputs["rows"], smoke["records"]):
            expected = dict(row["env"], DREAM_ETS_BINDING_ROUNDS="128")
            assert record["label"] == row["label"] and record["environment"] == expected
            assert record["validated"] and record["returncode"] == 0
            check_stdout(record["stdout"], row, expected)
    commands = []
    for row in inputs["rows"]:
        output = out / (row["label"] + ".json")
        assert not output.exists(), output
        command = [sys.executable, str(out / "runner/perf-fixed-compare.py"),
                   "--baseline", str(out / "baseline"), "--candidate", str(out / "candidate"),
                   "--cpu", ",".join(map(str, cpus_for(row))), "--reps", "7",
                   "--task-cpu", "wait4-total", "--peak-rss", "--output", str(output)]
        for key, value in row["env"].items():
            command.extend(("--env", key + "=" + value))
        commands.append({"label": row["label"], "command": command})
    write_json(out / "campaign-binding.json", {
        "started_utc": utc(), "source": baseline["source"],
        "baseline_binding_sha256": sha(out / "baseline-binding.json"),
        "candidate_binding_sha256": sha(out / "candidate-binding.json"),
        "quiet_evidence": quiet, "quiet_evidence_sha256": sha(args.quiet_evidence),
        "cpu_binding": topology, "commands": commands,
        "counter_scope": inputs["metric_scope"], "interpretation": inputs["interpretation"],
        "runtime_fixture_scope": baseline["runtime_fixture_scope"],
    })
    completed = []
    for row, prepared in zip(inputs["rows"], commands):
        # This small runtime input check is outside every measured subprocess.
        check_runtime_files(out, baseline)
        check_runtime_files(out, candidate)
        print(utc(), row["label"], flush=True)
        subprocess.run(prepared["command"], cwd=baseline["source"]["root"], check=True)
        check_runtime_files(out, baseline)
        check_runtime_files(out, candidate)
        artifact = json.loads((out / (row["label"] + ".json")).read_text())
        assert artifact["binaries"]["A"]["sha256"] == baseline["binary_sha256"]
        assert artifact["binaries"]["B"]["sha256"] == candidate["binary_sha256"]
        assert artifact["task_cpu"] == "wait4-total" and artifact["peak_rss"]
        assert artifact["cpu"] == ",".join(map(str, cpus_for(row)))
        assert artifact["env"] == [key + "=" + value for key, value in row["env"].items()]
        assert artifact["arguments"] == [] and artifact["work_digest"] == expected_digest(row["env"])
        assert len(artifact["records"]) == 30
        expected_samples = {("warm", "A", 0), ("warm", "B", 0)}
        expected_samples |= {(phase, leg, repetition) for phase in ("AA", "AB")
                             for leg in ("A", "B") for repetition in range(7)}
        assert {(sample["phase"], sample["leg"], sample["repetition"])
                for sample in artifact["records"]} == expected_samples
        for sample in artifact["records"]:
            check_stdout(sample["stdout"], row, row["env"])
        completed.append(row["label"])
        print("completed", row["label"], flush=True)
    write_json(out / "campaign-completed.json", {"finished_utc": utc(), "rows": completed})


if __name__ == "__main__":
    main()
