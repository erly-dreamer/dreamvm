"""Replay preserved original baseline against selected ordinary production.

Root owns the quiet timing lease. This controller never builds. Freeze and
smoke production first, then pass the SHA256 of the independently reviewed
committed implementation diff. The original packet remains read-only.
"""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import tomllib
import os
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True

from common import SCRIPT_NAMES, check_stdout, cpu_binding, sha, utc, write_json

CUTOVER_FILES = {
    "crates/dreamvm-sched/Cargo.toml",
    "crates/dreamvm-sched/src/process_kernel.rs",
    "crates/dreamvm-sched/src/process_kernel_host_op_capture_perf.rs",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("original", "out", "quiet-evidence"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--approved-cutover-diff-sha256", required=True)
    args = parser.parse_args()
    assert "DREAM_HOST_CAPTURE_DIAGNOSTIC" not in os.environ
    original, out = args.original.resolve(), args.out.resolve()
    assert original != out
    assert not (out / "production-campaign-binding.json").exists()
    baseline = json.loads((original / "baseline-binding.json").read_text())
    production = json.loads((out / "production-binding.json").read_text())
    assert baseline["leg"] == "baseline" and production["leg"] == "production"
    for field in ("erly", "inputs_sha256", "library_features", "library_profile",
                  "bench_profile", "rustc", "cargo", "build_environment"):
        assert baseline[field] == production[field], field
    assert "host-op-capture-lazy" not in production["library_features"]
    assert baseline["source"]["status"] == production["source"]["status"] == ""
    assert baseline["source"]["root"] == production["source"]["root"]
    assert set(baseline["source_files"]) == set(production["source_files"])
    changed = {name for name, digest in baseline["source_files"].items()
               if production["source_files"][name] != digest}
    assert changed == CUTOVER_FILES, changed
    root = production["source"]["root"]
    diff_command = ["git", "-C", root, "diff", "--no-ext-diff", "--no-renames",
                    baseline["source"]["commit"], production["source"]["commit"],
                    "--", "crates", "scripts", "Cargo.toml", "Cargo.lock",
                    "mise.toml", "rust-toolchain.toml"]
    changed_code = subprocess.check_output(
        diff_command[:5] + ["--name-only"] + diff_command[5:], text=True)
    assert set(changed_code.splitlines()) == CUTOVER_FILES, changed_code
    diff = subprocess.check_output(diff_command)
    diff_hash = hashlib.sha256(diff).hexdigest()
    assert diff_hash == args.approved_cutover_diff_sha256
    (out / "production-approved-cutover.diff").write_bytes(diff)

    for directory, leg, binding in ((original, "baseline", baseline),
                                     (out, "production", production)):
        assert sha(directory / leg) == binding["binary_sha256"]
        assert sha(directory / "inputs.toml") == binding["inputs_sha256"]
        for relative, digest in binding["qualification_scripts"].items():
            assert sha(directory / relative) == digest, relative
        smoke = json.loads((directory / (leg + "-smoke.json")).read_text())
        assert smoke["passed"] and len(smoke["records"]) == 8
        assert smoke["binding_sha256"] == sha(directory / (leg + "-binding.json"))
        assert smoke["binary_sha256"] == binding["binary_sha256"]
    for name in SCRIPT_NAMES:
        assert sha(Path(__file__).parent / name) == sha(out / name), name
    for name in ("perf-fixed-compare.py", "perf-peak-rss.py"):
        assert sha(original / "runner" / name) == sha(out / "runner" / name), name

    quiet = json.loads(args.quiet_evidence.read_text())
    inputs = tomllib.loads((out / "inputs.toml").read_text())
    cpus = {int(cpu) for row in inputs["rows"] for cpu in row["cpu"].split(",")}
    assert cpus <= set(map(int, quiet["selected_cpu_busy_percent"]))
    assert max(quiet["selected_cpu_busy_percent"][str(cpu)] for cpu in cpus) < 5
    observed_at = datetime.fromisoformat(quiet["time_utc"].replace("Z", "+00:00"))
    assert 0 <= (datetime.now(timezone.utc) - observed_at).total_seconds() < 120
    current_cpus = cpu_binding(cpus)
    assert baseline["cpu_binding"]["cpus"] == production["cpu_binding"]["cpus"] == current_cpus["cpus"]
    commands = []
    for row in inputs["rows"]:
        output = out / ("production-" + row["name"] + ".json")
        assert not output.exists(), output
        command = [sys.executable, str(out / "runner/perf-fixed-compare.py"),
                   "--baseline", str(original / "baseline"),
                   "--candidate", str(out / "production"),
                   "--cpu", row["cpu"], "--reps", "7", "--task-cpu", "wait4-total",
                   "--peak-rss", "--output", str(output)]
        for key, value in row["env"].items():
            command.extend(("--env", key + "=" + value))
        commands.append({"row": row["name"], "command": command})
    write_json(out / "production-campaign-binding.json", {
        "started_utc": utc(), "original_source": baseline["source"],
        "production_source": production["source"], "approved_cutover_diff_sha256": diff_hash,
        "baseline_binding_sha256": sha(original / "baseline-binding.json"),
        "production_binding_sha256": sha(out / "production-binding.json"),
        "quiet_evidence": quiet, "quiet_evidence_sha256": sha(args.quiet_evidence),
        "cpu_binding": current_cpus, "commands": commands,
        "counter_scope": inputs["metric_scope"], "interpretation": inputs["interpretation"],
    })
    for row, prepared in zip(inputs["rows"], commands):
        print(utc(), row["name"], flush=True)
        subprocess.run(prepared["command"], cwd=root, check=True)
        artifact = json.loads((out / ("production-" + row["name"] + ".json")).read_text())
        assert len(artifact["records"]) == 30
        assert artifact["binaries"]["A"]["sha256"] == baseline["binary_sha256"]
        assert artifact["binaries"]["B"]["sha256"] == production["binary_sha256"]
        for sample in artifact["records"]:
            leg = "baseline" if sample["phase"] == "AA" or sample["leg"] == "A" else "production"
            check_stdout(sample["stdout"], row, row["env"], leg)
        assert sha(original / "baseline") == baseline["binary_sha256"]
        assert sha(out / "production") == production["binary_sha256"]
        print("completed", row["name"], flush=True)
    write_json(out / "production-campaign-completed.json", {"finished_utc": utc(), "rows": len(commands)})


if __name__ == "__main__":
    main()
