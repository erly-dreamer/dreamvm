//! Iterative pattern study for start-of-match optimization.
//!
//! Computes `anchored`, `startline`, `start_bitmap`, `first_byte`, and
//! `min_len_bytes`. All speculative start-of-match optimizations are disabled
//! when [`CompileOptions::NO_START_OPTIMIZE`] is set.

use crate::ast::{
    AnchorKind, CharClass, ClassItem, CondKind, GroupKind, HirArena, HirId, HirNode, ParsedPattern,
    PosixClass, Shorthand, VerbKind,
};
use crate::ir::{BitSet, StudyInfo};
use crate::options::CompileOptions;
use crate::ucd;

/// Analyze `parsed` and produce [`StudyInfo`].
pub(crate) fn study_pattern(parsed: &ParsedPattern) -> StudyInfo {
    let explicit_anchored = parsed.options.contains(CompileOptions::ANCHORED);
    if parsed.options.contains(CompileOptions::NO_START_OPTIMIZE) {
        return StudyInfo {
            anchored: explicit_anchored,
            startline: false,
            start_bitmap: None,
            first_byte: None,
            min_len_bytes: 0,
        };
    }

    let utf = parsed.options.contains(CompileOptions::UTF);
    let arena = &parsed.arena;
    let root = parsed.root;

    let anchored = explicit_anchored || is_anchored(arena, root);
    let startline = !anchored && is_startline(arena, root);
    let min_len_bytes = compute_min_len_bytes(arena, root);
    let start_bitmap = if min_len_bytes > 0 {
        compute_start_bitmap(arena, root, utf)
    } else {
        None
    };
    let first_byte = start_bitmap.and_then(|bm| bm.single_byte());

    StudyInfo {
        anchored,
        startline,
        start_bitmap,
        first_byte,
        min_len_bytes,
    }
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
            for b in 0u8..=127 {
                if match_ascii_posix(kind, b) {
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
