"""Run twelve frozen F274 shapes only under an explicit PM smoke lease.

Usage: smoke.py LEG --out DISK_DIRECTORY
This is correctness smoke, never timing evidence. It preserves failed/partial
reports; use a new evidence directory for another campaign rather than overwrite.
"""

import argparse
import json
import tomllib
import os
from pathlib import Path
import subprocess
import sys
import time

sys.dont_write_bytecode = True

from common import (SCRIPT_NAMES, check_runtime_files, check_stdout, cpus_for,
                    sha, utc, validate_inputs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("leg", choices=("baseline", "candidate"))
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    for name in SCRIPT_NAMES:
        assert sha(Path(__file__).parent / name) == sha(out / name), name
    report = out / (args.leg + "-smoke.json")
    pending = report.with_suffix(".pending")
    assert not report.exists() and not pending.exists()
    binding_path = out / (args.leg + "-binding.json")
    binding = json.loads(binding_path.read_text())
    assert sha(out / args.leg) == binding["binary_sha256"]
    assert sha(out / "inputs.toml") == binding["inputs_sha256"]
    for relative, digest in binding["qualification_scripts"].items():
        assert sha(out / relative) == digest, relative
    check_runtime_files(out, binding)
    inputs = tomllib.loads((out / "inputs.toml").read_text())
    validate_inputs(inputs)
    records = []

    def retain(passed=False):
        value = {"leg": args.leg, "passed": passed, "timing_evidence": False,
                 "binary_sha256": binding["binary_sha256"],
                 "binding_sha256": sha(binding_path), "inputs_sha256": binding["inputs_sha256"],
                 "records": records}
        pending.write_text(json.dumps(value, indent=2) + "\n")
        pending.replace(report)

    for row in inputs["rows"]:
        env = dict(row["env"])
        # Each of four owners runs 32 rounds, so collecting smoke really does GC.
        env["DREAM_ETS_BINDING_ROUNDS"] = "128"
        command = ["taskset", "-c", ",".join(map(str, cpus_for(row))), str(out / args.leg)]
        record = {"label": row["label"], "command": command, "environment": env,
                  "started_utc": utc(), "validated": False}
        records.append(record)
        retain()
        started = time.monotonic()
        try:
            check_runtime_files(out, binding)
            result = subprocess.run(command, cwd=binding["source"]["root"],
                                    env=dict(os.environ, LC_ALL="C", **env),
                                    capture_output=True, text=True, timeout=90)
            record.update(returncode=result.returncode, stdout=result.stdout, stderr=result.stderr)
            assert result.returncode == 0, f"workload exit {result.returncode}"
            record.update(check_stdout(result.stdout, row, env))
            check_runtime_files(out, binding)
            record["validated"] = True
        except subprocess.TimeoutExpired as error:
            def decode(value):
                return value.decode(errors="replace") if isinstance(value, bytes) else value
            record.update(error="timeout", stdout=decode(error.stdout), stderr=decode(error.stderr))
        except (AssertionError, OSError) as error:
            record["error"] = str(error)
        finally:
            record["elapsed_smoke_seconds"] = time.monotonic() - started
            record["finished_utc"] = utc()
            retain()
            print(row["label"], record["validated"], record.get("work_digest", record.get("error")), flush=True)
        if not record["validated"]:
            break
    passed = len(records) == len(inputs["rows"]) and all(record["validated"] for record in records)
    retain(passed=passed)
    assert passed, report


if __name__ == "__main__":
    main()
