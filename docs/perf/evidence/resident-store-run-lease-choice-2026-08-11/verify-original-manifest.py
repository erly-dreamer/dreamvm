#!/usr/bin/env python3
"""Verify the retained portion of the original absolute-path manifest."""

from __future__ import annotations

import hashlib
from pathlib import Path


ROOT = Path(__file__).resolve().parent
ORIGINAL_BINARY = Path(
    "/home/devuser/dream-slot-2-disk/resident-choice-target/release/"
    "resident-choice-prototype"
)
ORIGINAL_BINARY_SHA256 = (
    "0fd02c67cd8f6c4ac41865b27129c42740fbb44488cd5be37ffcf059fa6255e8"
)
ORIGINAL_PROTOTYPE = Path(
    "/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype"
)
ORIGINAL_RESULTS = Path(
    "/home/devuser/dream-slot-2-disk/tmp/resident-choice-results"
)


def archived_path(original: Path) -> Path | None:
    if original == ORIGINAL_BINARY:
        return None
    if original.is_relative_to(ORIGINAL_PROTOTYPE):
        relative = original.relative_to(ORIGINAL_PROTOTYPE)
        if relative == Path("Cargo.toml"):
            return ROOT / "Cargo.toml.original"
        return ROOT / relative
    if original.is_relative_to(ORIGINAL_RESULTS):
        return ROOT / "results" / original.relative_to(ORIGINAL_RESULTS)
    raise AssertionError(f"unexpected original manifest path: {original}")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    manifest = ROOT / "results" / "all-artifact-sha256.txt"
    lines = manifest.read_text(encoding="ascii").splitlines()
    assert len(lines) == 86, f"expected 86 original entries, found {len(lines)}"
    omitted = 0
    for line in lines:
        expected, original_text = line.split("  ", 1)
        original = Path(original_text)
        archived = archived_path(original)
        if archived is None:
            assert expected == ORIGINAL_BINARY_SHA256
            omitted += 1
            continue
        assert archived.is_file(), f"missing archived file: {archived}"
        actual = sha256(archived)
        assert actual == expected, (
            f"digest mismatch for {archived}: expected {expected}, found {actual}"
        )
    assert omitted == 1, f"expected one omitted binary, found {omitted}"
    print("verified 85 retained original entries and one omitted binary digest")


if __name__ == "__main__":
    main()
