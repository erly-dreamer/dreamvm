#!/usr/bin/env python3
"""Git merge driver for `crates/xtask/reexport-baseline.txt`.

Every parallel wave of re-export work edits this file, so every rebase
conflicts on it. The resolution is mechanical but not one git can guess, and
getting it wrong is quiet rather than loud, which is why it is a script rather
than a habit.

The rule, in two halves:

**Union of deletions.** A line is deleted when its gap is fixed. If either side
deleted a line the ancestor had, that gap is fixed, and taking either side
wholesale resurrects the other side's fixed gaps. So a line the ancestor
carried survives only if BOTH sides still carry it.

**Reason rewrites are preserved.** A line's third field argues why the gap is
tolerated, and a wave may rewrite it -- typically turning a `todo:` marker into
an argued exemption. Keying the merge purely on line survival silently reverted
nine such rewrites during the burn-down. So for a surviving line, a side that
changed the reason wins over a side that left it at the ancestor's.

Both sides changing the same reason differently is a real disagreement and
conflicts loudly rather than picking one.

Usage (via .gitattributes + a `merge.reexport-baseline.driver` config entry):

    merge-reexport-baseline.py %O %A %B

%O is the ancestor, %A ours (and the file the result is written to), %B theirs.
Exit 0 on a clean merge, 1 on conflict, leaving %A untouched so the normal
conflict path takes over.

Run with `--self-test` to exercise the rules without touching a repo.
"""

from __future__ import annotations

import sys

Key = tuple[str, str]


def parse(path: str) -> tuple[list[str], dict[Key, str]]:
    """Split a ledger into its header block and its keyed data lines.

    The header is the leading run of comment and blank lines; it carries the
    format documentation and the rules the gate enforces, so it merges as a
    unit rather than line by line.
    """
    header: list[str] = []
    rows: dict[Key, str] = {}
    seen_data = False
    with open(path, encoding="utf-8") as handle:
        for raw in handle:
            line = raw.rstrip("\n")
            if not seen_data and (line.startswith("#") or not line.strip()):
                header.append(line)
                continue
            if not line.strip():
                continue
            seen_data = True
            fields = line.split("\t")
            if len(fields) < 3:
                # Not a shape this driver understands. Refusing beats
                # silently dropping a line whose format changed.
                raise ValueError(f"{path}: malformed ledger line: {line!r}")
            crate, typ, reason = fields[0], fields[1], "\t".join(fields[2:])
            rows[(crate, typ)] = reason
    return header, rows


def merge_header(base: list[str], ours: list[str], theirs: list[str]) -> list[str]:
    if ours == theirs:
        return ours
    if ours == base:
        return theirs
    if theirs == base:
        return ours
    raise Conflict("both sides rewrote the ledger header differently")


class Conflict(Exception):
    """Both sides made incompatible edits; hand back to git."""


def merge_rows(
    base: dict[Key, str], ours: dict[Key, str], theirs: dict[Key, str]
) -> dict[Key, str]:
    merged: dict[Key, str] = {}
    for key in set(ours) | set(theirs):
        in_base = key in base
        in_ours = key in ours
        in_theirs = key in theirs

        if in_base and not (in_ours and in_theirs):
            # Union of deletions: one side fixed this gap.
            continue
        if not in_base and not (in_ours or in_theirs):
            continue

        if in_ours and in_theirs:
            our_reason, their_reason = ours[key], theirs[key]
            if our_reason == their_reason:
                merged[key] = our_reason
            elif in_base and our_reason == base[key]:
                merged[key] = their_reason
            elif in_base and their_reason == base[key]:
                merged[key] = our_reason
            else:
                raise Conflict(
                    f"both sides rewrote the reason for {key[0]} {key[1]} differently"
                )
        else:
            # A gap only one side introduced: it is new work, keep it.
            merged[key] = ours[key] if in_ours else theirs[key]
    return merged


def render(header: list[str], rows: dict[Key, str]) -> str:
    lines = list(header)
    for (crate, typ) in sorted(rows):
        lines.append(f"{crate}\t{typ}\t{rows[crate, typ]}")
    return "\n".join(lines) + "\n"


def main(argv: list[str]) -> int:
    if len(argv) >= 2 and argv[1] == "--self-test":
        return self_test()
    if len(argv) < 4:
        print(
            "usage: merge-reexport-baseline.py <ancestor> <ours> <theirs>",
            file=sys.stderr,
        )
        return 2
    ancestor, ours_path, theirs_path = argv[1], argv[2], argv[3]
    try:
        base_h, base_r = parse(ancestor)
        our_h, our_r = parse(ours_path)
        their_h, their_r = parse(theirs_path)
        header = merge_header(base_h, our_h, their_h)
        rows = merge_rows(base_r, our_r, their_r)
    except Conflict as exc:
        print(f"reexport-baseline merge driver: {exc}", file=sys.stderr)
        return 1
    except ValueError as exc:
        print(f"reexport-baseline merge driver: {exc}", file=sys.stderr)
        return 1
    with open(ours_path, "w", encoding="utf-8") as handle:
        handle.write(render(header, rows))
    return 0


def self_test() -> int:
    """Exercise each rule the driver exists to enforce."""
    hdr = ["# header"]

    def rows(*pairs: tuple[str, str, str]) -> dict[Key, str]:
        return {(c, t): r for c, t, r in pairs}

    # Union of deletions: ours keeps, theirs deleted -> gone.
    base = rows(("a", "x::T", "todo:"), ("b", "y::U", "todo:"))
    ours = rows(("a", "x::T", "todo:"), ("b", "y::U", "todo:"))
    theirs = rows(("a", "x::T", "todo:"))
    assert merge_rows(base, ours, theirs) == rows(("a", "x::T", "todo:")), "deletion"

    # And symmetrically.
    assert merge_rows(base, theirs, ours) == rows(("a", "x::T", "todo:")), "deletion sym"

    # Reason rewrite on one side survives a survivor line.
    base = rows(("a", "x::T", "todo:"))
    ours = rows(("a", "x::T", "todo:"))
    theirs = rows(("a", "x::T", "argued reason"))
    assert merge_rows(base, ours, theirs) == rows(
        ("a", "x::T", "argued reason")
    ), "rewrite kept"
    assert merge_rows(base, theirs, ours) == rows(
        ("a", "x::T", "argued reason")
    ), "rewrite kept sym"

    # A rewrite must not resurrect a line the other side deleted.
    base = rows(("a", "x::T", "todo:"))
    ours = rows(("a", "x::T", "argued reason"))
    theirs = {}
    assert merge_rows(base, ours, theirs) == {}, "deletion beats rewrite"

    # Divergent rewrites conflict rather than picking one.
    ours = rows(("a", "x::T", "reason one"))
    theirs = rows(("a", "x::T", "reason two"))
    try:
        merge_rows(base, ours, theirs)
    except Conflict:
        pass
    else:  # pragma: no cover
        raise AssertionError("divergent rewrites must conflict")

    # A gap only one side introduced is new work and is kept.
    base = {}
    ours = rows(("a", "x::T", "todo:unreviewed"))
    theirs = {}
    assert merge_rows(base, ours, theirs) == ours, "new gap kept"

    # Header: one side edited, the other did not.
    assert merge_header(hdr, hdr, ["# new"]) == ["# new"], "header theirs"
    assert merge_header(hdr, ["# new"], hdr) == ["# new"], "header ours"
    try:
        merge_header(hdr, ["# a"], ["# b"])
    except Conflict:
        pass
    else:  # pragma: no cover
        raise AssertionError("divergent headers must conflict")

    print("merge-reexport-baseline self-test: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
