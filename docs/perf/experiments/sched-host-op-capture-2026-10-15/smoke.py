"""Run all eight frozen F293 shapes only under an explicit PM smoke lease.

Usage: smoke.py LEG --out DISK_DIRECTORY
This is correctness smoke, not timing evidence. An existing report is preserved.
Run after each freeze; no candidate build is needed to smoke the baseline.
"""

import argparse
import json
import tomllib
import os
from pathlib import Path
import subprocess
import sys
import time

# Keep importing this helper from changing the source checkout.
sys.dont_write_bytecode = True

from common import SCRIPT_NAMES, check_stdout, sha, utc, write_json


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("leg", choices=("baseline", "candidate", "production"))
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    for name in SCRIPT_NAMES:
        assert sha(Path(__file__).parent / name) == sha(out / name), name
    target = out / (args.leg + "-smoke.json")
    assert not target.exists(), target
    binding = json.loads((out / (args.leg + "-binding.json")).read_text())
    assert sha(out / args.leg) == binding["binary_sha256"]
    assert sha(out / "inputs.toml") == binding["inputs_sha256"]
    for relative, digest in binding["qualification_scripts"].items():
        assert sha(out / relative) == digest, relative
    inputs = tomllib.loads((out / "inputs.toml").read_text())
    records = []
    for row in inputs["rows"]:
        env = dict(row["env"])
        total = 128 if row["work"] == "compute" else 32
        if row["work"] in {"monitor", "port"}:
            total = row["owners"]
        env["DREAM_HOST_CAPTURE_TOTAL"] = str(total)
        env["DREAM_HOST_CAPTURE_PEER_TOTAL"] = "128"
        command = ["taskset", "-c", row["cpu"], str(out / args.leg)]
        record = {"name": row["name"], "command": command, "environment": env,
                  "started_utc": utc(), "validated": False}
        before = time.monotonic()
        try:
            result = subprocess.run(command, cwd=binding["source"]["root"],
                                    env=dict(os.environ, LC_ALL="C", **env),
                                    capture_output=True, text=True, timeout=90)
            record.update(returncode=result.returncode, stdout=result.stdout, stderr=result.stderr)
            assert result.returncode == 0, f"workload exit {result.returncode}"
            record.update(check_stdout(result.stdout, row, env, args.leg))
            record["validated"] = True
        except subprocess.TimeoutExpired as error:
            decode = lambda value: value.decode(errors="replace") if isinstance(value, bytes) else value
            record.update(error="timeout", stdout=decode(error.stdout), stderr=decode(error.stderr))
        except AssertionError as error:
            record["error"] = str(error)
        finally:
            record["elapsed_smoke_seconds"] = time.monotonic() - before
            record["finished_utc"] = utc()
            records.append(record)
            # Preserve a partial report even if a later case fails.
            print(row["name"], record["validated"], record.get("work_digest", record.get("error")), flush=True)
        if not record["validated"]:
            break
    passed = len(records) == len(inputs["rows"]) and all(record["validated"] for record in records)
    write_json(target, {"leg": args.leg, "passed": passed, "timing_evidence": False,
                        "binary_sha256": binding["binary_sha256"],
                        "binding_sha256": sha(out / (args.leg + "-binding.json")),
                        "inputs_sha256": binding["inputs_sha256"], "records": records})
    assert passed, target


if __name__ == "__main__":
    main()
