"""Run serialized F293 A/A then seven interleaved A/B comparisons.

Usage: controller.py --out DISK_DIRECTORY --quiet-evidence PRECHECK_JSON
Root must first obtain worker quiet acknowledgements and issue a timing lease.
An idle precheck is necessary host evidence, not permission to start timing.
The runner retains 30 raw records per row: two warms, 14 A/A and 14 A/B.
"""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys

# Keep importing this helper from changing the source checkout.
sys.dont_write_bytecode = True

from common import (SCRIPT_NAMES, check_stdout, cpu_binding, frozen_pair, sha, utc, write_json)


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
    cpus = {int(cpu) for row in inputs["rows"] for cpu in row["cpu"].split(",")}
    assert cpus <= set(map(int, quiet["selected_cpu_busy_percent"]))
    assert max(quiet["selected_cpu_busy_percent"][str(cpu)] for cpu in cpus) < 5
    observed_at = datetime.fromisoformat(quiet["time_utc"].replace("Z", "+00:00"))
    assert 0 <= (datetime.now(timezone.utc) - observed_at).total_seconds() < 120
    current_cpus = cpu_binding(cpus)
    assert baseline["cpu_binding"]["cpus"] == candidate["cpu_binding"]["cpus"] == current_cpus["cpus"]
    for leg, binding in (("baseline", baseline), ("candidate", candidate)):
        smoke = json.loads((out / (leg + "-smoke.json")).read_text())
        assert smoke["passed"] and smoke["binary_sha256"] == binding["binary_sha256"]
        assert smoke["binding_sha256"] == sha(out / (leg + "-binding.json"))
        assert len(smoke["records"]) == len(inputs["rows"])
    commands = []
    for row in inputs["rows"]:
        output = out / (row["name"] + ".json")
        assert not output.exists(), output
        command = [sys.executable, str(out / "runner/perf-fixed-compare.py"),
                   "--baseline", str(out / "baseline"), "--candidate", str(out / "candidate"),
                   "--cpu", row["cpu"], "--reps", "7", "--task-cpu", "wait4-total",
                   "--peak-rss", "--output", str(output)]
        for key, value in row["env"].items():
            command.extend(("--env", key + "=" + value))
        commands.append({"row": row["name"], "command": command})
    write_json(out / "campaign-binding.json", {
        "started_utc": utc(), "source": baseline["source"],
        "baseline_binding_sha256": sha(out / "baseline-binding.json"),
        "candidate_binding_sha256": sha(out / "candidate-binding.json"),
        "quiet_evidence": quiet, "quiet_evidence_sha256": sha(args.quiet_evidence),
        "cpu_binding": current_cpus, "commands": commands,
        "counter_scope": inputs["metric_scope"], "interpretation": inputs["interpretation"],
    })
    for row, prepared in zip(inputs["rows"], commands):
        print(utc(), row["name"], flush=True)
        subprocess.run(prepared["command"], cwd=baseline["source"]["root"], check=True)
        artifact = json.loads((out / (row["name"] + ".json")).read_text())
        assert len(artifact["records"]) == 30
        assert artifact["binaries"]["A"]["sha256"] == baseline["binary_sha256"]
        assert artifact["binaries"]["B"]["sha256"] == candidate["binary_sha256"]
        for sample in artifact["records"]:
            leg = "baseline" if sample["phase"] == "AA" or sample["leg"] == "A" else "candidate"
            check_stdout(sample["stdout"], row, row["env"], leg)
        print("completed", row["name"], flush=True)
    write_json(out / "campaign-completed.json", {"finished_utc": utc(), "rows": len(commands)})


if __name__ == "__main__":
    main()
