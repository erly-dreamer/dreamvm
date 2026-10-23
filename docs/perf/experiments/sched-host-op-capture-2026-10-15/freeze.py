"""Freeze one PM-built F293 leg. Never builds or executes the workload.

Usage: freeze.py LEG --root CHECKOUT --out DISK_DIRECTORY --expected-source SHA
                 --target CARGO_TARGET_DIR --build-log CARGO_JSONL
The log must come from `cargo bench -p dreamvm-sched --bench host_op_capture
--no-run --message-format=json --features <leg features>` at the expected source.
Both legs must be frozen at the same committed source before any timing.
"""

import argparse
import json
import tomllib
import os
from pathlib import Path
import shutil
import subprocess
import sys

# Keep importing this helper from changing the source checkout.
sys.dont_write_bytecode = True

from common import (FIXTURES, INPUT, OTP_FIXTURES, SCRIPT_NAMES, SOURCE_FILES,
                    cpu_binding, git, sha, source_identity, utc, write_json)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("leg", choices=("baseline", "candidate", "production"))
    for name in ("root", "out", "target", "build-log"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--expected-source", required=True)
    args = parser.parse_args()
    root, out, target = args.root.resolve(), args.out.resolve(), args.target.resolve()
    assert target.is_dir() and not target.is_relative_to(root)
    assert not target.is_relative_to(Path("/tmp"))
    assert out.is_relative_to(target), "keep binaries and scratch on the slot disk"
    source = source_identity(root)
    assert source["commit"] == git(root, "rev-parse", args.expected_source)
    records = [json.loads(line) for line in args.build_log.read_text().splitlines()
               if line.startswith("{")]
    assert any(r.get("reason") == "build-finished" and r["success"] for r in records)
    artifacts = [r for r in records if r.get("reason") == "compiler-artifact"]
    benches = [r for r in artifacts if r["target"]["name"] == "host_op_capture" and r.get("executable")]
    libraries = [r for r in artifacts if r["target"]["name"] == "dreamvm_sched"
                 and "lib" in r["target"]["kind"] and not r["profile"]["test"]]
    assert len(benches) == len(libraries) == 1
    bench, lib = benches[0], libraries[0]
    assert lib["profile"]["opt_level"] == "3"
    assert not lib["profile"]["debug_assertions"] and not lib["profile"]["overflow_checks"]
    assert bench["profile"]["opt_level"] == "3"
    assert not bench["profile"]["debug_assertions"] and not bench["profile"]["overflow_checks"]
    assert lib["profile"]["debuginfo"] == bench["profile"]["debuginfo"] == 0
    assert lib["features"] == bench["features"]
    assert "host-op-capture-bench" in lib["features"]
    assert ("host-op-capture-lazy" in lib["features"]) == (args.leg == "candidate")
    assert "test-observability" not in lib["features"]
    executable = Path(bench["executable"]).resolve()
    assert executable.is_relative_to(target)
    assert (root / "crates/dreamvm-sched/Cargo.toml").resolve() == Path(lib["manifest_path"]).resolve()
    erly_manifests = {Path(r["manifest_path"]).resolve() for r in artifacts
                      if r["target"]["name"] == "erly_symbols"}
    assert len(erly_manifests) == 1
    erly_root = next(iter(erly_manifests)).parent.parent.parent
    erly = source_identity(erly_root)
    files = list(SOURCE_FILES)
    files.append(".cargo/config.toml")  # Local target/env wiring is outside the committed tree.
    for name in FIXTURES:
        files.extend((f"crates/dreamvm-test-fixtures/fixtures/{name}.beam",
                      f"crates/dreamvm-test-fixtures/sources/{name}.erl"))
    files.extend(f"crates/dreamvm-test-fixtures/fixtures/otp/{name}.beam" for name in OTP_FIXTURES)
    hashes = {name: sha(root / name) for name in files}
    inputs = tomllib.loads((root / INPUT).read_text())
    cpus = {int(cpu) for row in inputs["rows"] for cpu in row["cpu"].split(",")}
    out.mkdir(parents=True, exist_ok=True)
    assert not (out / args.leg).exists()
    assert not (out / (args.leg + "-binding.json")).exists()

    def retain(src, dst):
        if dst.exists():
            assert sha(src) == sha(dst), dst
        else:
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        return sha(dst)

    retain(root / INPUT, out / "inputs.toml")
    scripts = {name: retain(Path(__file__).parent / name, out / name) for name in SCRIPT_NAMES}
    for name in ("perf-fixed-compare.py", "perf-peak-rss.py"):
        scripts["runner/" + name] = retain(root / "scripts" / name, out / "runner" / name)
    shutil.copy2(executable, out / args.leg)
    (out / args.leg).chmod(0o555)
    retain(args.build_log, out / (args.leg + "-build.jsonl"))
    build_env = {name: value for name, value in os.environ.items()
                 if name in {"CARGO_TARGET_DIR", "TMPDIR", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                             "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTUP_TOOLCHAIN"}
                 or name.startswith(("CARGO_PROFILE_RELEASE_", "CARGO_PROFILE_BENCH_"))}
    assert Path(build_env["CARGO_TARGET_DIR"]).resolve() == target
    assert Path(build_env["TMPDIR"]).resolve().is_relative_to(target)
    metadata = {
        "frozen_utc": utc(), "leg": args.leg, "source": source, "erly": erly,
        "source_files": hashes, "inputs_sha256": sha(out / "inputs.toml"),
        "binary_sha256": sha(out / args.leg), "binary_bytes": (out / args.leg).stat().st_size,
        "library_features": lib["features"], "library_profile": lib["profile"],
        "bench_profile": bench["profile"], "library_artifact": lib, "bench_artifact": bench,
        "cargo_build_json_sha256": sha(out / (args.leg + "-build.jsonl")),
        "expected_build_command": ["cargo", "bench", "-p", "dreamvm-sched", "--bench",
                                   "host_op_capture", "--no-run", "--message-format=json", "--features",
                                   ",".join(inputs[("baseline" if args.leg == "production" else args.leg) + "_features"])],
        "rustc": subprocess.check_output(["rustc", "-Vv"], cwd=root, text=True),
        "cargo": subprocess.check_output(["cargo", "-V"], cwd=root, text=True),
        "build_environment": build_env, "cpu_binding": cpu_binding(cpus),
        "qualification_scripts": scripts,
    }
    assert source_identity(root) == source
    assert source_identity(erly_root) == erly
    write_json(out / (args.leg + "-binding.json"), metadata)
    print(args.leg, metadata["binary_sha256"], lib["features"], flush=True)


if __name__ == "__main__":
    main()
