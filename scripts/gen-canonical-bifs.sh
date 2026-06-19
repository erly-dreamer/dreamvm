#!/usr/bin/env bash
#
# Regenerate crates/dreamvm-bif-erlang/src/canonical_bifs.rs from OTP's
# bif.tab, then verify every entry against the live (mise.toml-pinned) OTP
# emulator's erlang:is_builtin/3.
#
# `erlang:is_builtin(M, F, A)` reports the emulator's BIF set -- NOT the set
# of functions DREAM happens to implement as Rust BIFs. The authority is
# OTP `beam_common.c::erts_is_builtin`: true iff the export has a real
# bif_number, i.e. an entry in `erts/emulator/beam/bif.tab` (bif/ubif/hbif),
# plus three instruction-implemented special cases that do not appear in the
# tab: erlang:apply/2, erlang:apply/3, erlang:yield/0.
#
# Usage:
#   scripts/gen-canonical-bifs.sh [path/to/otp/checkout]
#
# Default OTP checkout: ~/github/erlang/otp (the workspace reference per
# CLAUDE.md's ecosystem-citizenship discipline). Run after an OTP version
# bump; the generated table is committed.
set -euo pipefail

OTP_DIR="${1:-$HOME/github/erlang/otp}"
BIF_TAB="$OTP_DIR/erts/emulator/beam/bif.tab"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$REPO_ROOT/crates/dreamvm-bif-erlang/src/canonical_bifs.rs"

[ -f "$BIF_TAB" ] || { echo "bif.tab not found: $BIF_TAB" >&2; exit 1; }

TSV="$(mktemp)"
trap 'rm -f "$TSV"' EXIT

python3 - "$BIF_TAB" "$TSV" <<'PY'
import re, sys
bif_tab, tsv = sys.argv[1], sys.argv[2]
rows = []
for line in open(bif_tab):
    line = line.strip()
    m = re.match(r'^(bif|ubif|hbif)\s+(\S+)', line)
    if not m:
        continue
    mfa = m.group(2)
    mm = re.match(r"^([a-z_][a-zA-Z0-9_]*):(.+)/(\d+)$", mfa)
    if not mm:
        sys.exit(f"unparseable bif.tab entry: {mfa}")
    mod, fun, ar = mm.group(1), mm.group(2), int(mm.group(3))
    if fun.startswith("'") and fun.endswith("'"):
        fun = fun[1:-1]
    rows.append((mod, fun, ar))
# Instruction-implemented special cases handled inline by erts_is_builtin.
for sc in [("erlang", "apply", 2), ("erlang", "apply", 3), ("erlang", "yield", 0)]:
    rows.append(sc)
rows = sorted(set(rows))
with open(tsv, "w") as f:
    for m, fn, a in rows:
        f.write(f"{m}\t{fn}\t{a}\n")
print(f"parsed {len(rows)} canonical BIFs", file=sys.stderr)
PY

# Verify every entry is_builtin=true against the live pinned emulator.
VALIDATE="$(mktemp --suffix=.escript)"
trap 'rm -f "$TSV" "$VALIDATE"' EXIT
cat > "$VALIDATE" <<'EOF'
#!/usr/bin/env escript
%%! -noshell
main([File]) ->
    {ok, Bin} = file:read_file(File),
    Lines = [L || L <- binary:split(Bin, <<"\n">>, [global]), L =/= <<>>],
    Bad = lists:filtermap(fun(L) ->
        [MB, FB, AB] = binary:split(L, <<"\t">>, [global]),
        M = binary_to_atom(MB), F = binary_to_atom(FB), A = binary_to_integer(AB),
        case erlang:is_builtin(M, F, A) of true -> false; false -> {true, {M,F,A}} end
    end, Lines),
    io:format("validated ~p entries, ~p mismatches~n", [length(Lines), length(Bad)]),
    [io:format("  NOT-BUILTIN-IN-OTP: ~p~n", [X]) || X <- Bad],
    case Bad of [] -> halt(0); _ -> halt(1) end.
EOF
echo "verifying against live OTP emulator..." >&2
mise exec -- escript "$VALIDATE" "$TSV" >&2

# Emit the Rust module.
python3 - "$TSV" "$OUT" <<'PY'
import sys
tsv, out = sys.argv[1], sys.argv[2]
rows = []
for line in open(tsv):
    m, f, a = line.rstrip("\n").split("\t")
    rows.append((m, f, int(a)))
rows = sorted(set(rows))
body = "\n".join(
    f'    ("{m.replace(chr(92), chr(92)*2).replace(chr(34), chr(92)+chr(34))}", '
    f'"{f.replace(chr(92), chr(92)*2).replace(chr(34), chr(92)+chr(34))}", {a}),'
    for m, f, a in rows
)
header = '''//! Canonical OTP C-BIF set for `erlang:is_builtin/3`.
//!
//! `erlang:is_builtin(M, F, A)` returns `true` iff `M:F/A` is a *built-in
//! function implemented in the emulator* -- not merely a function DREAM
//! happens to implement as a Rust BIF. The two sets differ: DREAM implements
//! many stdlib functions natively (e.g. `erlang:binary_to_integer/1`,
//! `unicode:characters_to_binary/1`, `lists:reverse/1`) that C BEAM
//! implements in Erlang. Those are NOT builtins for the purposes of
//! `is_builtin/3`, even though DREAM serves them from `BIF_REGISTRY`.
//!
//! ## OTP semantics (the authority)
//!
//! `erts/emulator/beam/beam_common.c` `erts_is_builtin(Mod, Name, arity)`:
//! returns true iff the export exists with `ep->bif_number != -1` -- i.e. the
//! MFA is declared in `erts/emulator/beam/bif.tab` (as `bif`, `ubif`, or
//! `hbif`) -- plus three instruction-implemented special cases handled inline
//! by `erts_is_builtin`: `erlang:apply/2`, `erlang:apply/3`, and
//! `erlang:yield/0` (none appear in `bif.tab`). `is_builtin_3` in `bif.c`
//! delegates straight to `erts_is_builtin`.
//!
//! ## This table
//!
//! [`CANONICAL_BIFS`] is the full `bif.tab` set (bif + ubif + hbif) plus the
//! three special cases, sorted by `(module, function, arity)` for binary
//! search. Every entry was verified `is_builtin = true` against the live
//! `mise.toml`-pinned OTP emulator (29.0.1); the set has no false members.
//!
//! ## Regenerating
//!
//! When the pinned OTP version bumps, regenerate from that OTP's
//! `erts/emulator/beam/bif.tab` and re-verify against the live emulator. See
//! `scripts/gen-canonical-bifs.sh`.

/// The canonical OTP C-BIF set, sorted by `(module, function, arity)`.
///
/// Generated from OTP `bif.tab` (bif/ubif/hbif) + the three
/// instruction-implemented special cases (`erlang:apply/2`, `erlang:apply/3`,
/// `erlang:yield/0`). Do not edit by hand; regenerate via
/// `scripts/gen-canonical-bifs.sh`.
pub(crate) static CANONICAL_BIFS: &[(&str, &str, u32)] = &['''
footer = '''];

/// Returns `true` iff `module:function/arity` is a canonical OTP C-BIF, i.e.
/// what `erlang:is_builtin/3` reports `true` for. Binary search over
/// [`CANONICAL_BIFS`].
pub(crate) fn is_canonical_bif(module: &str, function: &str, arity: u32) -> bool {
    CANONICAL_BIFS
        .binary_search_by(|&(m, f, a)| {
            m.cmp(module)
                .then_with(|| f.cmp(function))
                .then_with(|| a.cmp(&arity))
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_unique() {
        for w in CANONICAL_BIFS.windows(2) {
            assert!(
                w[0] < w[1],
                "CANONICAL_BIFS must be strictly sorted: {:?} >= {:?}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn known_c_bifs_are_members() {
        // Real C BIFs from bif.tab.
        assert!(is_canonical_bif("erlang", "length", 1));
        assert!(is_canonical_bif("erlang", "atom_to_list", 1));
        assert!(is_canonical_bif("lists", "reverse", 2));
        assert!(is_canonical_bif("unicode", "characters_to_binary", 2));
        // Instruction-implemented special cases.
        assert!(is_canonical_bif("erlang", "apply", 2));
        assert!(is_canonical_bif("erlang", "apply", 3));
        assert!(is_canonical_bif("erlang", "yield", 0));
    }

    #[test]
    fn erlang_implemented_stdlib_are_not_members() {
        // OTP implements these in Erlang, not as C BIFs -- is_builtin/3 = false.
        // (Differential-verified against OTP 29.0.1; surfaced by xref.)
        assert!(!is_canonical_bif("erlang", "binary_to_integer", 1));
        assert!(!is_canonical_bif("erlang", "binary_to_integer", 2));
        assert!(!is_canonical_bif("erlang", "list_to_integer", 1));
        assert!(!is_canonical_bif("unicode", "characters_to_binary", 1));
        assert!(!is_canonical_bif("unicode", "characters_to_list", 1));
        assert!(!is_canonical_bif("lists", "reverse", 1));
    }

    #[test]
    fn user_functions_are_not_members() {
        assert!(!is_canonical_bif("my_module", "foo", 1));
    }
}
'''
open(out, "w").write(header + "\n" + body + "\n" + footer)
print(f"wrote {out} ({len(rows)} entries)", file=sys.stderr)
PY

echo "done. run: cargo fmt -p dreamvm-bif-erlang && cargo test -p dreamvm-bif-erlang" >&2
