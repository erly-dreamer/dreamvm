"""Freeze one PM-built F274 leg; never build or execute its workload.

Usage: freeze.py LEG --root CHECKOUT --out DISK_DIRECTORY --expected-source SHA
  --target CARGO_TARGET_DIR --build-log CARGO_JSONL
  --source-before FILE --source-after FILE

Each source file must contain `git rev-parse HEAD HEAD^{tree}` captured before
and after the actual build, with a clean checkout at both boundaries. Root owns
the build lease and retains its exact command/log. Do not freeze an older source
merely because its executable remains in the target cache.
"""

import argparse
import json
import tomllib
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True

from common import (FIXTURE, INPUT, ORDINARY_FEATURES, OTP_FIXTURES, SCRIPT_NAMES,
                    SOURCE_FILES, TOOL_DIR, cpu_binding, cpus_for, git, sha,
                    source_identity, utc, validate_inputs, write_json)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("leg", choices=("baseline", "candidate"))
    for name in ("root", "out", "target", "build-log", "source-before", "source-after"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--expected-source", required=True)
    args = parser.parse_args()
    root, out, target = args.root.resolve(), args.out.resolve(), args.target.resolve()
    assert target.is_dir() and not target.is_relative_to(root)
    assert not target.is_relative_to(Path("/tmp")) and not target.is_relative_to(Path("/dev/shm"))
    assert out.is_relative_to(target), "keep frozen binaries and scratch on the target disk"
    source = source_identity(root)
    assert source["commit"] == git(root, "rev-parse", args.expected_source)
    before = args.source_before.read_text().splitlines()
    after = args.source_after.read_text().splitlines()
    assert before == after == [source["commit"], source["tree"]]
    inputs = tomllib.loads((root / INPUT).read_text())
    validate_inputs(inputs)
    records = [json.loads(line) for line in args.build_log.read_text().splitlines()
               if line.startswith("{")]
    finished = [record for record in records if record.get("reason") == "build-finished"]
    assert len(finished) == 1 and finished[0]["success"]
    artifacts = [record for record in records if record.get("reason") == "compiler-artifact"]
    benches = [record for record in artifacts
               if record["target"]["name"] == "ets_binding_scope" and record.get("executable")]
    libraries = [record for record in artifacts if record["target"]["name"] == "dreamvm_sched"
                 and "lib" in record["target"]["kind"] and not record["profile"]["test"]]
    assert len(benches) == len(libraries) == 1
    bench, library = benches[0], libraries[0]
    for artifact in (library, bench):
        assert artifact["profile"]["opt_level"] == "3"
        assert not artifact["profile"]["debug_assertions"]
        assert not artifact["profile"]["overflow_checks"]
        assert Path(artifact["manifest_path"]).resolve() == root / "crates/dreamvm-sched/Cargo.toml"
    expected_features = ORDINARY_FEATURES | ({"ets-binding-root-scope"} if args.leg == "candidate" else set())
    assert set(library["features"]) == set(bench["features"]) == expected_features
    executable = Path(bench["executable"]).resolve()
    assert executable.is_relative_to(target)
    erly_manifests = {Path(record["manifest_path"]).resolve() for record in artifacts
                      if record["target"]["name"] == "erly_symbols"}
    assert len(erly_manifests) == 1
    erly_root = next(iter(erly_manifests)).parent.parent.parent
    erly = source_identity(erly_root)
    fixture_manifests = {Path(record["manifest_path"]).resolve() for record in artifacts
                         if record["target"]["name"] == "dreamvm_test_fixtures"
                         and "lib" in record["target"]["kind"]}
    assert fixture_manifests == {root / "crates/dreamvm-test-fixtures/Cargo.toml"}
    fixture_manifest = next(iter(fixture_manifests))
    runtime_fixture = fixture_manifest.parent / "fixtures" / (FIXTURE + ".beam")
    files = [*SOURCE_FILES, ".cargo/config.toml",
             f"crates/dreamvm-test-fixtures/fixtures/{FIXTURE}.beam",
             f"crates/dreamvm-test-fixtures/sources/{FIXTURE}.erl"]
    files.extend(f"crates/dreamvm-test-fixtures/fixtures/otp/{name}.beam" for name in OTP_FIXTURES)
    hashes = {name: sha(root / name) for name in files}
    build_env = {name: value for name, value in os.environ.items()
                 if name in {"CARGO_TARGET_DIR", "TMPDIR", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
                             "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTUP_TOOLCHAIN"}
                 or name.startswith(("CARGO_PROFILE_RELEASE_", "CARGO_PROFILE_BENCH_"))}
    assert Path(build_env["CARGO_TARGET_DIR"]).resolve() == target
    assert Path(build_env["TMPDIR"]).resolve().is_relative_to(target)
    cpus = {cpu for row in inputs["rows"] for cpu in cpus_for(row)}
    assert cpus <= os.sched_getaffinity(0)
    out.mkdir(parents=True, exist_ok=True)
    assert not (out / args.leg).exists() and not (out / (args.leg + "-binding.json")).exists()

    def retain(src, dst):
        if dst.exists():
            assert sha(src) == sha(dst), dst
        else:
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        return sha(dst)

    retain(root / INPUT, out / "inputs.toml")
    scripts = {}
    for name in SCRIPT_NAMES:
        assert sha(Path(__file__).parent / name) == sha(root / TOOL_DIR / name), name
        scripts[name] = retain(root / TOOL_DIR / name, out / name)
    for name in ("perf-fixed-compare.py", "perf-peak-rss.py"):
        scripts["runner/" + name] = retain(root / "scripts" / name, out / "runner" / name)
    runtime_copy = "runtime-fixtures/" + runtime_fixture.name
    runtime_hash = retain(runtime_fixture, out / runtime_copy)
    shutil.copy2(executable, out / args.leg)
    (out / args.leg).chmod(0o555)
    for path, suffix in ((args.build_log, "build.jsonl"),
                         (args.source_before, "source-before.txt"),
                         (args.source_after, "source-after.txt")):
        retain(path, out / (args.leg + "-" + suffix))
    metadata = {
        "frozen_utc": utc(), "leg": args.leg, "source": source, "erly": erly,
        "source_files": hashes, "inputs_sha256": sha(out / "inputs.toml"),
        "binary_sha256": sha(out / args.leg), "binary_bytes": (out / args.leg).stat().st_size,
        "library_features": library["features"], "library_profile": library["profile"],
        "bench_profile": bench["profile"], "library_artifact": library, "bench_artifact": bench,
        "fixture_manifest_path": str(fixture_manifest),
        "runtime_files": [{"path": str(runtime_fixture), "sha256": runtime_hash, "frozen_file": runtime_copy}],
        "runtime_fixture_scope": "non-OTP Harness fixture_path uses compiled CARGO_MANIFEST_DIR; OTP preloads are embedded",
        "allocation_scope": "ordinary embedded System allocator; process peak RSS, no per-VM heap or allocation-saving claim",
        "build_source_before": before, "build_source_after": after,
        "cargo_build_json_sha256": sha(out / (args.leg + "-build.jsonl")),
        "required_build_command": ["cargo", "bench", "-p", "dreamvm-sched", "--bench",
                                   "ets_binding_scope", "--no-run", "--message-format=json", "--features",
                                   ",".join(inputs[args.leg + "_features"])],
        "rustc": subprocess.check_output(["rustc", "-Vv"], cwd=root, text=True),
        "cargo": subprocess.check_output(["cargo", "-V"], cwd=root, text=True),
        "build_environment": build_env, "cpu_binding": cpu_binding(cpus),
        "qualification_scripts": scripts,
    }
    assert source_identity(root) == source and source_identity(erly_root) == erly
    assert sha(runtime_fixture) == runtime_hash
    write_json(out / (args.leg + "-binding.json"), metadata)
    print(args.leg, metadata["binary_sha256"], library["features"], flush=True)


if __name__ == "__main__":
    main()
