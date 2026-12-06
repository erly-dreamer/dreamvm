//! Iterative pattern study for start-of-match optimization.
//!
//! Computes `anchored`, `startline`, `start_bitmap`, `first_byte`, and
//! `min_len_bytes`. All speculative start-of-match optimizations are disabled
//! when [`CompileOptions::NO_START_OPTIMIZE`] is set.

use crate::ast::{
    AnchorKind, CharClass, ClassItem, CondKind, GroupKind, HirArena, HirId, HirNode, ParsedPattern,
    PosixClass, RepeatMode, Shorthand, VerbKind,
};
use crate::ir::{BitSet, StudyInfo};
use crate::options::{Bsr, CompileOptions, Newline};
use crate::ucd::{self, UnicodeProperty};

/// Upgrade greedy single-atom repeats to possessive when the immediately following
/// construct is provably disjoint (e.g., `a+b`, `\d+\s`, `\w+\W`, `[^\n]+\z`).
///
/// Disabled completely when [`CompileOptions::NO_AUTO_POSSESS`] is set.
pub(crate) fn auto_possess_pass(parsed: &mut ParsedPattern) {
    if parsed.options.contains(CompileOptions::NO_AUTO_POSSESS) {
        return;
    }
    let utf = parsed.options.contains(CompileOptions::UTF);
    let newline = parsed.newline;
    let bsr = parsed.bsr;

    // Collect candidate `Repeat` node IDs to upgrade from every `Concat`.
    let mut to_possessify: Vec<HirId> = Vec::new();
    for node in &parsed.arena.nodes {
        let HirNode::Concat(items) = node else {
            continue;
        };
        for i in 0..items.len() {
            let HirNode::Repeat {
                child,
                mode: RepeatMode::Greedy,
                ..
            } = parsed.arena.get(items[i])
            else {
                continue;
            };
            // Find the immediately following meaningful item in this Concat.
            let mut next_idx = i + 1;
            while next_idx < items.len()
                && matches!(
                    parsed.arena.get(items[next_idx]),
                    HirNode::Empty
                        | HirNode::KeepStart
                        | HirNode::Group {
                            kind: GroupKind::Define,
                            ..
                        }
                )
            {
                next_idx += 1;
            }
            if next_idx >= items.len() {
                continue;
            }
            if repeat_child_disjoint_from_follower(
                &parsed.arena,
                *child,
                items[next_idx],
                utf,
                newline,
                bsr,
            ) {
                to_possessify.push(items[i]);
            }
        }
    }

    for id in to_possessify {
        if let HirNode::Repeat { mode, .. } = &mut parsed.arena.nodes[id.0 as usize] {
            *mode = RepeatMode::Possessive;
        }
    }
}

/// Analyze `parsed` and produce [`StudyInfo`].
pub(crate) fn study_pattern(parsed: &ParsedPattern) -> StudyInfo {
    let explicit_anchored = parsed.options.contains(CompileOptions::ANCHORED);
    if parsed.options.contains(CompileOptions::NO_START_OPTIMIZE) {
        return StudyInfo {
            anchored: explicit_anchored,
            startline: false,
            dotstar_startline: false,
            start_bitmap: None,
            first_byte: None,
            req_byte: None,
            min_len_bytes: 0,
        };
    }

    let utf = parsed.options.contains(CompileOptions::UTF);
    let arena = &parsed.arena;
    let root = parsed.root;

    let mut anchored = explicit_anchored || is_anchored(arena, root);
    let startline = !anchored && is_startline(arena, root);
    let mut dotstar_startline = false;

    // Implicit leading `.*` anchoring when safe:
    // disabled under `NO_DOTSTAR_ANCHOR`, or if any backref/verb/recursion could observe start pos.
    if !anchored
        && !startline
        && !parsed.options.contains(CompileOptions::NO_DOTSTAR_ANCHOR)
        && !has_dotstar_hazard(arena)
    {
        match leading_dotstar_kind(arena, root) {
            Some(true) => anchored = true,
            Some(false) => dotstar_startline = true,
            None => {}
        }
    }

    let has_accept = arena.nodes.iter().any(|n| {
        matches!(
            n,
            HirNode::Verb {
                kind: VerbKind::Accept,
                ..
            }
        )
    });
    let min_len_bytes = if has_accept {
        0
    } else {
        compute_min_len_bytes(arena, root)
    };
    let no_verb = !has_any_verb(arena);
    let raw_bitmap = if min_len_bytes > 0 {
        compute_start_bitmap(arena, root, utf)
    } else {
        None
    };
    let first_byte = raw_bitmap.and_then(|bm| bm.single_byte());
    let start_bitmap = if no_verb { raw_bitmap } else { None };
    let req_byte = if no_verb {
        compute_req_byte(arena, root, utf, first_byte)
    } else {
        None
    };

    StudyInfo {
        anchored,
        startline,
        dotstar_startline,
        start_bitmap,
        first_byte,
        req_byte,
        min_len_bytes,
    }
}

fn has_dotstar_hazard(arena: &HirArena) -> bool {
    arena.nodes.iter().any(|n| {
        matches!(
            n,
            HirNode::BackrefNum { .. }
                | HirNode::BackrefName { .. }
                | HirNode::BackrefNameId { .. }
                | HirNode::Recurse { .. }
                | HirNode::Verb { .. }
                | HirNode::Anchor(AnchorKind::StartOfMatch)
                | HirNode::Group {
                    kind: GroupKind::Lookbehind { .. } | GroupKind::ScanSubstring { .. },
                    ..
                }
        )
    })
}

fn has_any_verb(arena: &HirArena) -> bool {
    arena
        .nodes
        .iter()
        .any(|n| matches!(n, HirNode::Verb { .. }))
}

/// If the pattern begins with an uncaptured greedy/possessive `.*` (and no trailing
/// alternation breaks it), return `Some(dotall)`.
fn leading_dotstar_kind(arena: &HirArena, root: HirId) -> Option<bool> {
    let mut cur = root;
    loop {
        match arena.get(cur) {
            HirNode::Group {
                kind: GroupKind::NonCapture | GroupKind::Atomic | GroupKind::BranchReset,
                body,
                ..
            } => cur = *body,
            HirNode::Concat(items) => {
                let first = items.iter().copied().find(|&id| {
                    !matches!(
                        arena.get(id),
                        HirNode::Empty
                            | HirNode::Group {
                                kind: GroupKind::Define,
                                ..
                            }
                    )
                })?;
                cur = first;
            }
            HirNode::Repeat {
                child,
                min: 0,
                max: None,
                mode: RepeatMode::Greedy | RepeatMode::Possessive,
            } => {
                if let HirNode::Dot { dotall } = arena.get(*child) {
                    return Some(*dotall);
                }
                return None;
            }
            _ => return None,
        }
    }
}

/// Find a mandatory single-byte literal in the top-level required path for `memchr` prefiltering.
/// Prefers a byte different from `first_byte` when available.
fn compute_req_byte(
    arena: &HirArena,
    root: HirId,
    utf: bool,
    first_byte: Option<u8>,
) -> Option<u8> {
    let mut best: Option<u8> = None;
    let mut stack = vec![root];
    let mut steps = 0usize;

    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 512 {
            break;
        }
        match arena.get(id) {
            HirNode::Char {
                cp,
                caseless: false,
                ..
            } => {
                let byte = if !utf {
                    Some((*cp & 0xFF) as u8)
                } else if *cp < 128 {
                    Some(*cp as u8)
                } else {
                    None
                };
                if let Some(b) = byte {
                    if first_byte != Some(b) {
                        return Some(b);
                    }
                    if best.is_none() {
                        best = Some(b);
                    }
                }
            }
            HirNode::Concat(items) => {
                // Push forward so popping examines the last mandatory items first
                // (tail literals like `\w+needle` or `.*foo` yield the strongest prefilter).
                for &item in items {
                    stack.push(item);
                }
            }
            HirNode::Group {
                kind:
                    GroupKind::Capture(_)
                    | GroupKind::NonCapture
                    | GroupKind::Atomic
                    | GroupKind::BranchReset
                    | GroupKind::ScriptRun { .. },
                body,
                ..
            } => stack.push(*body),
            HirNode::Repeat { child, min, .. } if *min >= 1 => stack.push(*child),
            HirNode::Conditional {
                cond: CondKind::Always(true),
                yes_branch,
                ..
            } => stack.push(*yes_branch),
            HirNode::Conditional {
                cond: CondKind::Always(false),
                no_branch: Some(nb),
                ..
            } => stack.push(*nb),
            _ => {}
        }
    }
    best
}

/// Conservatively test whether repeating `child` greedily can be auto-possessed
/// given `follower` immediately after it.
fn repeat_child_disjoint_from_follower(
    arena: &HirArena,
    child: HirId,
    follower: HirId,
    utf: bool,
    newline: Newline,
    bsr: Bsr,
) -> bool {
    // Only auto-possess single-character atoms (never groups/alternations/backrefs).
    let child_node = arena.get(child);
    if !matches!(
        child_node,
        HirNode::Char { .. } | HirNode::Class(_) | HirNode::Dot { .. } | HirNode::NotNewline
    ) {
        return false;
    }

    // Peel wrapper nodes from `follower` to find its mandatory leading atom or anchor.
    let mut f = follower;
    loop {
        match arena.get(f) {
            HirNode::Group {
                kind: GroupKind::NonCapture | GroupKind::Atomic | GroupKind::BranchReset,
                body,
                ..
            } => f = *body,
            HirNode::Repeat { child: fc, min, .. } if *min >= 1 => f = *fc,
            HirNode::Concat(items) => {
                let Some(&first) = items.first() else {
                    return false;
                };
                f = first;
            }
            _ => break,
        }
    }

    match arena.get(f) {
        // Anything single-atom followed by `\z` (`EndOfSubject`) can never benefit from backtracking!
        HirNode::Anchor(AnchorKind::EndOfSubject) => return true,
        // `[^\n]+$` (or `\N+$`) with `Newline::Lf`: if child cannot match `\n`, backtracking cannot help!
        HirNode::Anchor(AnchorKind::Eol {
            multiline: true, ..
        })
        | HirNode::Anchor(AnchorKind::EndOfSubjectBeforeNewline) => {
            if newline == Newline::Lf && atom_cannot_match_byte(child_node, b'\n', utf) {
                return true;
            }
            return false;
        }
        HirNode::AnyNewline => {
            if matches!(
                child_node,
                HirNode::NotNewline | HirNode::Dot { dotall: false }
            ) && ((bsr == Bsr::AnyCrLf && matches!(newline, Newline::AnyCrLf | Newline::Any))
                || (bsr == Bsr::Unicode && newline == Newline::Any))
            {
                return true;
            }
            return false;
        }
        _ => {}
    }

    atoms_disjoint(child_node, arena.get(f), utf, newline)
}

fn atom_cannot_match_byte(node: &HirNode, byte: u8, utf: bool) -> bool {
    match node {
        HirNode::NotNewline | HirNode::Dot { dotall: false } => byte == b'\n',
        HirNode::Char {
            cp,
            caseless,
            restrict,
            turkish,
        } => {
            if *caseless {
                !ucd::caseless_eq(*cp, byte as u32, utf, *restrict, *turkish)
            } else {
                *cp != byte as u32
            }
        }
        HirNode::Class(cls) => {
            if let Some(bs) = exact_byte_set(cls) {
                !bs.contains(byte)
            } else if cls.negated {
                cls.items
                    .iter()
                    .any(|item| matches!(*item, ClassItem::Single(cp) if cp == byte as u32))
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Conservatively check whether two single-character HIR nodes have provably empty intersection.
fn atoms_disjoint(a: &HirNode, b: &HirNode, utf: bool, newline: Newline) -> bool {
    // Direct complement shorthand or Unicode property pairs (`\w` vs `\W`, `\d` vs `\D`, `\p{X}` vs `\P{X}`, `\d` vs `\s`).
    if let (HirNode::Class(ca), HirNode::Class(cb)) = (a, b)
        && !ca.negated
        && !cb.negated
        && ca.items.len() == 1
        && cb.items.len() == 1
    {
        match (ca.items[0], cb.items[0]) {
            (
                ClassItem::Shorthand {
                    kind: ka,
                    negated: na,
                },
                ClassItem::Shorthand {
                    kind: kb,
                    negated: nb,
                },
            ) => {
                if ka == kb && na != nb && ca.ucp == cb.ucp {
                    return true;
                }
                // `\d` and `\s` (and `\h`, `\v`) are always disjoint in both ASCII and UCP modes.
                if !na
                    && !nb
                    && ((ka == Shorthand::Digit
                        && matches!(
                            kb,
                            Shorthand::Space | Shorthand::HorizSpace | Shorthand::VertSpace
                        ))
                        || (kb == Shorthand::Digit
                            && matches!(
                                ka,
                                Shorthand::Space | Shorthand::HorizSpace | Shorthand::VertSpace
                            ))
                        || (ka == Shorthand::Word
                            && matches!(
                                kb,
                                Shorthand::Space | Shorthand::HorizSpace | Shorthand::VertSpace
                            ))
                        || (kb == Shorthand::Word
                            && matches!(
                                ka,
                                Shorthand::Space | Shorthand::HorizSpace | Shorthand::VertSpace
                            )))
                {
                    return true;
                }
            }
            (
                ClassItem::Property {
                    prop: pa,
                    negated: na,
                },
                ClassItem::Property {
                    prop: pb,
                    negated: nb,
                },
            ) => {
                let pa = if ca.caseless { pa.fold_caseless() } else { pa };
                let pb = if cb.caseless { pb.fold_caseless() } else { pb };
                if pa == pb && na != nb {
                    return true;
                }
                if !na && !nb && props_disjoint(pa, pb) {
                    return true;
                }
            }
            _ => {}
        }
    }

    // `\N` or non-dotall `.` with `Newline::Lf` vs literal `\n`.
    if newline == Newline::Lf {
        let is_non_nl =
            |n: &HirNode| matches!(n, HirNode::NotNewline | HirNode::Dot { dotall: false });
        let is_nl = |n: &HirNode| {
            matches!(
                n,
                HirNode::Char {
                    cp: 0x0A,
                    caseless: false,
                    ..
                }
            )
        };
        if (is_non_nl(a) && is_nl(b)) || (is_nl(a) && is_non_nl(b)) {
            return true;
        }
    }

    // Exact bitmap intersection check: sound when both atoms are pure single-byte sets
    // (or in UTF mode, when at least one is pure ASCII `< 128` and the other's ASCII subset is disjoint!).
    if let (Some((bs_a, ascii_only_a)), Some((bs_b, ascii_only_b))) = (
        atom_ascii_or_byte_set(a, utf),
        atom_ascii_or_byte_set(b, utf),
    ) && (!utf || ascii_only_a || ascii_only_b)
    {
        let overlaps = (0..4).any(|i| (bs_a.words[i] & bs_b.words[i]) != 0);
        if !overlaps {
            return true;
        }
    }

    false
}

fn props_disjoint(a: UnicodeProperty, b: UnicodeProperty) -> bool {
    match (a, b) {
        (UnicodeProperty::GeneralCategory(ga), UnicodeProperty::GeneralCategory(gb)) => ga != gb,
        (UnicodeProperty::MajorCategory(ma), UnicodeProperty::MajorCategory(mb)) => ma != mb,
        (UnicodeProperty::DigitUcp, UnicodeProperty::SpaceUcp)
        | (UnicodeProperty::SpaceUcp, UnicodeProperty::DigitUcp)
        | (UnicodeProperty::WordUcp, UnicodeProperty::SpaceUcp)
        | (UnicodeProperty::SpaceUcp, UnicodeProperty::WordUcp) => true,
        _ => false,
    }
}

/// Return `(bitset_of_bytes_0_to_255, matches_only_below_128)` if we can soundly compute
/// the exact `< 128` (or `0..=255` in non-UTF) membership of `node`.
fn atom_ascii_or_byte_set(node: &HirNode, utf: bool) -> Option<(BitSet, bool)> {
    match node {
        HirNode::Char {
            cp,
            caseless,
            restrict,
            turkish,
        } => {
            let mut bs = BitSet::default();
            let mut ascii_only = true;
            if *caseless {
                let mut eqs = Vec::with_capacity(4);
                ucd::caseless_equivalents(*cp, utf, *restrict, *turkish, &mut eqs);
                for eq in eqs {
                    if !utf {
                        bs.set((eq & 0xFF) as u8);
                    } else if eq < 128 {
                        bs.set(eq as u8);
                    } else {
                        ascii_only = false;
                    }
                }
            } else if !utf {
                bs.set((*cp & 0xFF) as u8);
            } else if *cp < 128 {
                bs.set(*cp as u8);
            } else {
                ascii_only = false;
            }
            Some((bs, ascii_only))
        }
        HirNode::Class(cls) => {
            if !utf {
                return exact_byte_set(cls).map(|bs| (bs, false));
            }
            // In UTF mode, compute exact ASCII (< 128) bitset and whether any >= 128 char can match.
            let mut bs = BitSet::default();
            let mut only_ascii = !cls.negated;
            for &item in &cls.items {
                match item {
                    ClassItem::Single(cp) => {
                        if cls.caseless {
                            let mut eqs = Vec::with_capacity(4);
                            ucd::caseless_equivalents(
                                cp,
                                true,
                                cls.restrict,
                                cls.turkish,
                                &mut eqs,
                            );
                            for eq in eqs {
                                if eq < 128 {
                                    bs.set(eq as u8);
                                } else {
                                    only_ascii = false;
                                }
                            }
                        } else if cp < 128 {
                            bs.set(cp as u8);
                        } else {
                            only_ascii = false;
                        }
                    }
                    ClassItem::Range(lo, hi) => {
                        if hi >= 128 {
                            only_ascii = false;
                        }
                        for cp in lo..=hi.min(127) {
                            if cls.caseless {
                                let mut eqs = Vec::with_capacity(4);
                                ucd::caseless_equivalents(
                                    cp,
                                    true,
                                    cls.restrict,
                                    cls.turkish,
                                    &mut eqs,
                                );
                                for eq in eqs {
                                    if eq < 128 {
                                        bs.set(eq as u8);
                                    } else {
                                        only_ascii = false;
                                    }
                                }
                            } else {
                                bs.set(cp as u8);
                            }
                        }
                        // Non-ASCII code points inside `lo..=hi` (e.g. U+212A Kelvin sign
                        // or U+017F long s) can fold into ASCII under caseless matching.
                        if cls.caseless && hi >= 128 {
                            let mut eqs = Vec::with_capacity(4);
                            for b in 0u8..=127 {
                                eqs.clear();
                                ucd::caseless_equivalents(
                                    b as u32,
                                    true,
                                    cls.restrict,
                                    cls.turkish,
                                    &mut eqs,
                                );
                                if eqs.iter().any(|&eq| eq >= lo && eq <= hi) {
                                    bs.set(b);
                                }
                            }
                        }
                    }
                    ClassItem::Shorthand { kind, negated } => {
                        if negated
                            || cls.ucp
                            || matches!(kind, Shorthand::HorizSpace | Shorthand::VertSpace)
                        {
                            only_ascii = false;
                        }
                        let mut tmp = BitSet::default();
                        for b in 0u8..=127 {
                            let hit = match kind {
                                Shorthand::Digit => b.is_ascii_digit(),
                                Shorthand::Word => b.is_ascii_alphanumeric() || b == b'_',
                                Shorthand::Space => matches!(b, 9..=13 | 32),
                                Shorthand::HorizSpace => b == 9 || b == 32,
                                Shorthand::VertSpace => matches!(b, 10..=13),
                            };
                            if hit ^ negated {
                                tmp.set(b);
                            }
                        }
                        bs.union_with(&tmp);
                    }
                    ClassItem::Posix { kind, negated } => {
                        if negated || (cls.ucp && kind != PosixClass::Ascii) {
                            only_ascii = false;
                        }
                        let eff_kind = if cls.caseless
                            && !(cls.ucp && kind != PosixClass::Ascii)
                            && matches!(kind, PosixClass::Upper | PosixClass::Lower)
                        {
                            PosixClass::Alpha
                        } else {
                            kind
                        };
                        for b in 0u8..=127 {
                            if match_ascii_posix(eff_kind, b) ^ negated {
                                bs.set(b);
                            }
                        }
                    }
                    ClassItem::Property { prop, negated } => {
                        if prop != UnicodeProperty::Ascii || negated {
                            only_ascii = false;
                        }
                        let eff_prop = if cls.caseless {
                            prop.fold_caseless()
                        } else {
                            prop
                        };
                        for b in 0u8..=127 {
                            if eff_prop.matches(b as u32, true) ^ negated {
                                bs.set(b);
                            }
                        }
                    }
                }
            }
            if cls.negated {
                // Invert ONLY bits 0..=127 so `bs` represents exact ASCII membership.
                bs.words[0] = !bs.words[0];
                bs.words[1] = !bs.words[1];
                bs.words[2] = 0;
                bs.words[3] = 0;
            }
            Some((bs, only_ascii))
        }
        _ => None,
    }
}

fn exact_byte_set(cls: &CharClass) -> Option<BitSet> {
    if cls.utf {
        return None;
    }
    let mut bs = BitSet::default();
    for &item in &cls.items {
        fill_ascii_item(&mut bs, item, cls)?;
    }
    if cls.negated {
        bs.invert();
    }
    Some(bs)
}

/// Conservatively check whether every match MUST start at subject start (or `start_offset` for `\G`).
fn is_anchored(arena: &HirArena, root: HirId) -> bool {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        match arena.get(id) {
            HirNode::Anchor(
                AnchorKind::StartOfSubject
                | AnchorKind::StartOfMatch
                | AnchorKind::Bol { multiline: false },
            ) => {}
            HirNode::Concat(items) => {
                let mut found = false;
                for &item in items {
                    match arena.get(item) {
                        HirNode::Empty
                        | HirNode::KeepStart
                        | HirNode::Group {
                            kind: GroupKind::Define,
                            ..
                        } => continue,
                        HirNode::Verb { kind, .. } if *kind != VerbKind::Accept => continue,
                        _ => {
                            stack.push(item);
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    return false;
                }
            }
            HirNode::Alt(branches) => {
                if branches.is_empty() {
                    return false;
                }
                for &b in branches {
                    stack.push(b);
                }
            }
            HirNode::Group {
                kind:
                    GroupKind::Capture(_)
                    | GroupKind::NonCapture
                    | GroupKind::Atomic
                    | GroupKind::BranchReset
                    | GroupKind::ScriptRun { .. },
                body,
                ..
            } => stack.push(*body),
            HirNode::Repeat { child, min, .. } if *min >= 1 => stack.push(*child),
            _ => return false,
        }
    }
    true
}

/// Conservatively check whether every branch begins with multiline `^`.
fn is_startline(arena: &HirArena, root: HirId) -> bool {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        match arena.get(id) {
            HirNode::Anchor(AnchorKind::Bol { multiline: true }) => {}
            HirNode::Concat(items) => {
                let mut found = false;
                for &item in items {
                    match arena.get(item) {
                        HirNode::Empty
                        | HirNode::KeepStart
                        | HirNode::Group {
                            kind: GroupKind::Define,
                            ..
                        } => continue,
                        HirNode::Verb { kind, .. } if *kind != VerbKind::Accept => continue,
                        _ => {
                            stack.push(item);
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    return false;
                }
            }
            HirNode::Alt(branches) => {
                if branches.is_empty() {
                    return false;
                }
                for &b in branches {
                    stack.push(b);
                }
            }
            HirNode::Group {
                kind:
                    GroupKind::Capture(_)
                    | GroupKind::NonCapture
                    | GroupKind::Atomic
                    | GroupKind::BranchReset
                    | GroupKind::ScriptRun { .. },
                body,
                ..
            } => stack.push(*body),
            _ => return false,
        }
    }
    true
}

/// Iteratively compute a sound lower bound on the number of bytes required for any match.
fn compute_min_len_bytes(arena: &HirArena, root: HirId) -> usize {
    let n = arena.nodes.len();
    let mut mins = vec![0usize; n];
    let mut stack = vec![(root, false)];

    while let Some((id, visited)) = stack.pop() {
        if !visited {
            stack.push((id, true));
            match arena.get(id) {
                HirNode::Concat(items) | HirNode::Alt(items) => {
                    for &c in items {
                        stack.push((c, false));
                    }
                }
                HirNode::Group { kind, body, .. } => {
                    if !matches!(
                        kind,
                        GroupKind::Lookahead { .. }
                            | GroupKind::Lookbehind { .. }
                            | GroupKind::Define
                            | GroupKind::ScanSubstring { .. }
                    ) {
                        stack.push((*body, false));
                    }
                }
                HirNode::Repeat { child, min, .. } if *min > 0 => {
                    stack.push((*child, false));
                }
                HirNode::Conditional {
                    yes_branch,
                    no_branch,
                    ..
                } => {
                    stack.push((*yes_branch, false));
                    if let Some(nb) = no_branch {
                        stack.push((*nb, false));
                    }
                }
                _ => {}
            }
            continue;
        }

        mins[id.0 as usize] = match arena.get(id) {
            HirNode::Empty
            | HirNode::Anchor(_)
            | HirNode::KeepStart
            | HirNode::BackrefNum { .. }
            | HirNode::BackrefName { .. }
            | HirNode::BackrefNameId { .. }
            | HirNode::Recurse { .. }
            | HirNode::Verb { .. } => 0,
            HirNode::Char { .. }
            | HirNode::Dot { .. }
            | HirNode::NotNewline
            | HirNode::AnyByte
            | HirNode::AnyNewline
            | HirNode::ExtGrapheme
            | HirNode::Class(_)
            | HirNode::ExtClass(_) => 1,
            HirNode::Concat(items) => {
                // Stop summing if an `(*ACCEPT)` is reached, since it can succeed early.
                let mut acc = 0usize;
                for &c in items {
                    if matches!(
                        arena.get(c),
                        HirNode::Verb {
                            kind: VerbKind::Accept,
                            ..
                        }
                    ) {
                        break;
                    }
                    acc = acc.saturating_add(mins[c.0 as usize]);
                }
                acc
            }
            HirNode::Alt(items) => items.iter().map(|c| mins[c.0 as usize]).min().unwrap_or(0),
            HirNode::Group { kind, body, .. } => match kind {
                GroupKind::Lookahead { .. }
                | GroupKind::Lookbehind { .. }
                | GroupKind::Define
                | GroupKind::ScanSubstring { .. } => 0,
                _ => mins[body.0 as usize],
            },
            HirNode::Repeat { child, min, .. } => {
                mins[child.0 as usize].saturating_mul(*min as usize)
            }
            HirNode::Conditional {
                cond,
                yes_branch,
                no_branch,
            } => match cond {
                CondKind::Always(true) => mins[yes_branch.0 as usize],
                CondKind::Always(false) => no_branch.map_or(0, |nb| mins[nb.0 as usize]),
                _ => {
                    let ym = mins[yes_branch.0 as usize];
                    let nm = no_branch.map_or(0, |nb| mins[nb.0 as usize]);
                    ym.min(nm)
                }
            },
        };
    }
    mins[root.0 as usize]
}

/// Conservatively compute a 256-bit bitmap of possible first bytes at the start of a match.
/// Returns `None` if unconstrained (e.g. `.`, nullable leading prefix, or complex class).
fn compute_start_bitmap(arena: &HirArena, root: HirId, utf: bool) -> Option<BitSet> {
    let mut result = BitSet::default();
    let mut stack = vec![root];
    let mut visited_count = 0usize;

    while let Some(id) = stack.pop() {
        visited_count += 1;
        if visited_count > 1024 {
            return None;
        }
        match arena.get(id) {
            HirNode::Char {
                cp,
                caseless,
                restrict,
                turkish,
            } => {
                if *caseless {
                    let mut eqs = Vec::with_capacity(4);
                    ucd::caseless_equivalents(*cp, utf, *restrict, *turkish, &mut eqs);
                    for eq_cp in eqs {
                        add_first_byte(&mut result, eq_cp, utf);
                    }
                } else {
                    add_first_byte(&mut result, *cp, utf);
                }
            }
            HirNode::Class(cls) => {
                let bm = class_first_bytes(cls)?;
                result.union_with(&bm);
            }
            HirNode::Concat(items) => {
                let mut found = false;
                for &item in items {
                    match arena.get(item) {
                        HirNode::Empty
                        | HirNode::Anchor(_)
                        | HirNode::KeepStart
                        | HirNode::Group {
                            kind:
                                GroupKind::Lookahead { .. }
                                | GroupKind::Lookbehind { .. }
                                | GroupKind::Define
                                | GroupKind::ScanSubstring { .. },
                            ..
                        } => continue,
                        HirNode::Verb { kind, .. } if *kind != VerbKind::Accept => continue,
                        _ => {
                            stack.push(item);
                            found = true;
                            break;
                        }
                    }
                }
                if !found {
                    return None;
                }
            }
            HirNode::Alt(branches) => {
                if branches.is_empty() {
                    return None;
                }
                for &b in branches {
                    stack.push(b);
                }
            }
            HirNode::Group {
                kind:
                    GroupKind::Capture(_)
                    | GroupKind::NonCapture
                    | GroupKind::Atomic
                    | GroupKind::BranchReset
                    | GroupKind::ScriptRun { .. },
                body,
                ..
            } => stack.push(*body),
            HirNode::Repeat { child, min, .. } if *min >= 1 => {
                stack.push(*child);
            }
            _ => return None,
        }
    }

    if result.count_ones() == 0 || result.count_ones() == 256 {
        None
    } else {
        Some(result)
    }
}

fn add_first_byte(bs: &mut BitSet, cp: u32, utf: bool) {
    if !utf {
        bs.set((cp & 0xFF) as u8);
        return;
    }
    if let Some(ch) = char::from_u32(cp) {
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        bs.set(encoded.as_bytes()[0]);
    }
}

fn class_first_bytes(cls: &CharClass) -> Option<BitSet> {
    // Only build a start bitmap for simple positive ASCII/single-byte classes.
    if cls.negated {
        if !cls.utf {
            let mut bm = BitSet::default();
            for item in &cls.items {
                fill_ascii_item(&mut bm, *item, cls)?;
            }
            bm.invert();
            return Some(bm);
        }
        return None;
    }
    let mut bm = BitSet::default();
    for item in &cls.items {
        fill_ascii_item(&mut bm, *item, cls)?;
    }
    Some(bm)
}

fn fill_ascii_item(bm: &mut BitSet, item: ClassItem, cls: &CharClass) -> Option<()> {
    match item {
        ClassItem::Single(cp) => {
            if cls.caseless {
                let mut eqs = Vec::with_capacity(4);
                ucd::caseless_equivalents(cp, cls.utf, cls.restrict, cls.turkish, &mut eqs);
                for eq in eqs {
                    add_first_byte(bm, eq, cls.utf);
                }
            } else {
                add_first_byte(bm, cp, cls.utf);
            }
            Some(())
        }
        ClassItem::Range(lo, hi) => {
            if cls.utf && hi > 0x7F {
                return None;
            }
            let cap = hi.min(0xFF);
            for cp in lo..=cap {
                if cls.caseless {
                    let mut eqs = Vec::with_capacity(4);
                    ucd::caseless_equivalents(cp, cls.utf, cls.restrict, cls.turkish, &mut eqs);
                    for eq in eqs {
                        add_first_byte(bm, eq, cls.utf);
                    }
                } else {
                    add_first_byte(bm, cp, cls.utf);
                }
            }
            Some(())
        }
        ClassItem::Shorthand { kind, negated } => {
            if negated || (cls.utf && cls.ucp) {
                return None;
            }
            if cls.utf && matches!(kind, Shorthand::HorizSpace | Shorthand::VertSpace) {
                return None;
            }
            match kind {
                Shorthand::Digit => {
                    for b in b'0'..=b'9' {
                        bm.set(b);
                    }
                }
                Shorthand::Word => {
                    for b in b'0'..=b'9' {
                        bm.set(b);
                    }
                    for b in b'A'..=b'Z' {
                        bm.set(b);
                    }
                    for b in b'a'..=b'z' {
                        bm.set(b);
                    }
                    bm.set(b'_');
                }
                Shorthand::Space => {
                    for b in [9u8, 10, 11, 12, 13, 32] {
                        bm.set(b);
                    }
                }
                Shorthand::HorizSpace => {
                    for b in [9u8, 32, 0xA0] {
                        bm.set(b);
                    }
                }
                Shorthand::VertSpace => {
                    for b in [10u8, 11, 12, 13, 0x85] {
                        bm.set(b);
                    }
                }
            }
            Some(())
        }
        ClassItem::Posix { kind, negated } => {
            if negated || (cls.utf && cls.ucp && kind != PosixClass::Ascii) {
                return None;
            }
            let eff_kind = if cls.caseless && matches!(kind, PosixClass::Upper | PosixClass::Lower)
            {
                PosixClass::Alpha
            } else {
                kind
            };
            for b in 0u8..=127 {
                if match_ascii_posix(eff_kind, b) {
                    bm.set(b);
                }
            }
            Some(())
        }
        ClassItem::Property { .. } => None,
    }
}

#[inline]
pub(crate) fn match_ascii_posix(kind: PosixClass, b: u8) -> bool {
    match kind {
        PosixClass::Alnum => b.is_ascii_alphanumeric(),
        PosixClass::Alpha => b.is_ascii_alphabetic(),
        PosixClass::Ascii => b.is_ascii(),
        PosixClass::Blank => b == b' ' || b == b'\t',
        PosixClass::Cntrl => b.is_ascii_control(),
        PosixClass::Digit => b.is_ascii_digit(),
        PosixClass::Graph => b.is_ascii_graphic(),
        PosixClass::Lower => b.is_ascii_lowercase(),
        PosixClass::Print => (0x20..=0x7E).contains(&b),
        PosixClass::Punct => b.is_ascii_punctuation(),
        PosixClass::Space => matches!(b, 9..=13 | 32),
        PosixClass::Upper => b.is_ascii_uppercase(),
        PosixClass::Word => b.is_ascii_alphanumeric() || b == b'_',
        PosixClass::Xdigit => b.is_ascii_hexdigit(),
    }
}
