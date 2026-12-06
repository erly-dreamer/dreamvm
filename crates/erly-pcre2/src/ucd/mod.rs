//! Unicode 16.0.0 property lookup, case-folding, and UAX #29 grapheme cluster matching.

pub(crate) mod tables;

use tables::{
    BIDI_CLASS_ALIASES, BLOCK_SHIFT, BLOCK_SIZE, BPROP_ALIASES, BPROP_EXTENDED_PICTOGRAPHIC,
    BPROP_HEX_DIGIT, CASE_FOLD_INDEX, CASE_FOLD_SETS, GC_CC, GC_CF, GC_CN, GC_CO, GC_CS, GC_LL,
    GC_LM, GC_LO, GC_LT, GC_LU, GC_MC, GC_ME, GC_MN, GC_ND, GC_NL, GC_NO, GC_PC, GC_PD, GC_PE,
    GC_PF, GC_PI, GC_PO, GC_PS, GC_SC, GC_SK, GC_SM, GC_SO, GC_ZL, GC_ZP, GC_ZS, GCB_CONTROL,
    GCB_CR, GCB_EXTEND, GCB_L, GCB_LF, GCB_LV, GCB_LVT, GCB_PREPEND, GCB_REGIONAL_INDICATOR,
    GCB_SPACINGMARK, GCB_T, GCB_V, GCB_ZWJ, INCB_CONSONANT, INCB_EXTEND, INCB_LINKER, RECORDS,
    SCRIPT_ALIASES, SCX_LISTS, STAGE1, STAGE2, UcdRecord,
};

/// Major General Category indices.
pub(crate) const MAJOR_C: u8 = 0;
pub(crate) const MAJOR_L: u8 = 1;
pub(crate) const MAJOR_M: u8 = 2;
pub(crate) const MAJOR_N: u8 = 3;
pub(crate) const MAJOR_P: u8 = 4;
pub(crate) const MAJOR_S: u8 = 5;
pub(crate) const MAJOR_Z: u8 = 6;

/// A compiled Unicode property predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnicodeProperty {
    GeneralCategory(u8),
    MajorCategory(u8),
    CasedLetter,
    Script(u8),
    ScriptExt(u8),
    BidiClass(u8),
    Binary(u64),
    Any,
    Assigned,
    Ascii,
    Xan,
    Xps,
    Xsp,
    Xuc,
    Xwd,
    Incb,
    DigitUcp,
    WordUcp,
    SpaceUcp,
    HorizSpace,
    VertSpace,
    PosixAlnumUcp,
    PosixAlphaUcp,
    PosixBlankUcp,
    PosixCntrlUcp,
    PosixDigitUcp,
    PosixGraphUcp,
    PosixLowerUcp,
    PosixPrintUcp,
    PosixPunctUcp,
    PosixSpaceUcp,
    PosixUpperUcp,
    PosixWordUcp,
    PosixXdigitUcp,
}

/// Look up the UCD record for a Unicode code point in O(1).
#[inline]
pub(crate) fn record(cp: u32) -> UcdRecord {
    if cp > 0x10_FFFF {
        return UcdRecord {
            gc: GC_CN,
            script: 0,
            scx_idx: 0,
            gcb_incb: 0,
            bidi_class: 0,
            bprops: 0,
        };
    }
    let idx = cp as usize;
    let blk = STAGE1[idx >> BLOCK_SHIFT] as usize;
    let rec_idx = STAGE2[blk * BLOCK_SIZE + (idx & (BLOCK_SIZE - 1))] as usize;
    RECORDS[rec_idx]
}

#[inline]
pub(crate) const fn is_major_c(gc: u8) -> bool {
    gc <= GC_CS
}

#[inline]
pub(crate) const fn is_major_l(gc: u8) -> bool {
    gc >= GC_LL && gc <= GC_LU
}

#[inline]
pub(crate) const fn is_major_m(gc: u8) -> bool {
    gc >= GC_MC && gc <= GC_MN
}

#[inline]
pub(crate) const fn is_major_n(gc: u8) -> bool {
    gc >= GC_ND && gc <= GC_NO
}

#[inline]
pub(crate) const fn is_major_p(gc: u8) -> bool {
    gc >= GC_PC && gc <= GC_PS
}

#[inline]
pub(crate) const fn is_major_s(gc: u8) -> bool {
    gc >= GC_SC && gc <= GC_SO
}

#[inline]
pub(crate) const fn is_major_z(gc: u8) -> bool {
    gc >= GC_ZL && gc <= GC_ZS
}

#[inline]
pub(crate) fn is_word_ucp(cp: u32) -> bool {
    let gc = record(cp).gc;
    is_major_l(gc) || is_major_n(gc) || gc == GC_MN || gc == GC_PC
}

#[inline]
pub(crate) fn is_word_ascii(cp: u32) -> bool {
    cp < 128 && (matches!(cp as u8, b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_'))
}

#[inline]
pub(crate) fn is_space_ucp(cp: u32) -> bool {
    matches!(cp, 9..=13 | 0x85 | 0x180E) || is_major_z(record(cp).gc)
}

#[inline]
pub(crate) fn is_horiz_space(cp: u32, utf: bool) -> bool {
    if !utf {
        return matches!(cp, 9 | 32 | 0xA0);
    }
    cp == 9 || cp == 0x180E || record(cp).gc == GC_ZS
}

#[inline]
pub(crate) fn is_vert_space(cp: u32, utf: bool) -> bool {
    if !utf {
        return matches!(cp, 10..=13 | 0x85);
    }
    matches!(cp, 10..=13 | 0x85 | 0x2028 | 0x2029)
}

impl UnicodeProperty {
    /// Evaluate whether `cp` satisfies this Unicode property.
    #[inline]
    pub(crate) fn matches(self, cp: u32, utf: bool) -> bool {
        match self {
            Self::GeneralCategory(gc) => record(cp).gc == gc,
            Self::MajorCategory(major) => {
                let gc = record(cp).gc;
                match major {
                    MAJOR_C => is_major_c(gc),
                    MAJOR_L => is_major_l(gc),
                    MAJOR_M => is_major_m(gc),
                    MAJOR_N => is_major_n(gc),
                    MAJOR_P => is_major_p(gc),
                    MAJOR_S => is_major_s(gc),
                    MAJOR_Z => is_major_z(gc),
                    _ => false,
                }
            }
            Self::CasedLetter => {
                let gc = record(cp).gc;
                gc == GC_LL || gc == GC_LT || gc == GC_LU
            }
            Self::Script(id) => record(cp).script == id,
            Self::ScriptExt(id) => {
                let rec = record(cp);
                if rec.scx_idx == 0 {
                    rec.script == id
                } else {
                    let start = rec.scx_idx as usize;
                    let len = SCX_LISTS[start] as usize;
                    SCX_LISTS[start + 1..start + 1 + len].contains(&id)
                }
            }
            Self::BidiClass(bc) => record(cp).bidi_class == bc,
            Self::Binary(mask) => (record(cp).bprops & mask) != 0,
            Self::Any => cp <= 0x10_FFFF,
            Self::Assigned => record(cp).gc != GC_CN,
            Self::Ascii => cp <= 0x7F,
            Self::Xan | Self::PosixAlnumUcp => {
                let gc = record(cp).gc;
                is_major_l(gc) || is_major_n(gc)
            }
            Self::Xps | Self::Xsp | Self::SpaceUcp | Self::PosixSpaceUcp => is_space_ucp(cp),
            Self::Xuc => {
                cp == b'$' as u32
                    || cp == b'@' as u32
                    || cp == b'`' as u32
                    || (cp >= 0xA0 && !(0xD800..=0xDFFF).contains(&cp))
            }
            Self::Xwd | Self::WordUcp | Self::PosixWordUcp => is_word_ucp(cp),
            Self::Incb => record(cp).incb() != 0,
            Self::DigitUcp | Self::PosixDigitUcp => record(cp).gc == GC_ND,
            Self::HorizSpace => is_horiz_space(cp, utf),
            Self::VertSpace => is_vert_space(cp, utf),
            Self::PosixAlphaUcp => is_major_l(record(cp).gc),
            Self::PosixBlankUcp => is_horiz_space(cp, true),
            Self::PosixCntrlUcp => record(cp).gc == GC_CC,
            Self::PosixGraphUcp => {
                let gc = record(cp).gc;
                !is_major_c(gc) && !is_major_z(gc)
            }
            Self::PosixLowerUcp => record(cp).gc == GC_LL,
            Self::PosixPrintUcp => {
                let gc = record(cp).gc;
                !is_major_c(gc) && gc != GC_ZL && gc != GC_ZP
            }
            Self::PosixPunctUcp => {
                let gc = record(cp).gc;
                is_major_p(gc) || is_major_s(gc)
            }
            Self::PosixUpperUcp => record(cp).gc == GC_LU,
            Self::PosixXdigitUcp => (record(cp).bprops & BPROP_HEX_DIGIT) != 0,
        }
    }
}

fn normalize_prop_name(s: &str) -> String {
    s.bytes()
        .filter(|b| b.is_ascii_alphanumeric())
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn lookup_alias_u8(table: &[(&str, u8)], norm: &str) -> Option<u8> {
    table
        .binary_search_by_key(&norm, |&(k, _)| k)
        .ok()
        .map(|i| table[i].1)
}

fn lookup_alias_u64(table: &[(&str, u64)], norm: &str) -> Option<u64> {
    table
        .binary_search_by_key(&norm, |&(k, _)| k)
        .ok()
        .map(|i| table[i].1)
}

/// Parse a `\p{...}` / `\P{...}` property specification (the text inside `{...}`).
/// Returns `(property, inverted_by_leading_caret)`.
pub(crate) fn parse_property(raw: &str) -> Option<(UnicodeProperty, bool)> {
    let trimmed = raw.trim();
    let (inverted, spec) = if let Some(rest) = trimmed.strip_prefix('^') {
        (true, rest.trim())
    } else {
        (false, trimmed)
    };
    if spec.is_empty() {
        return None;
    }

    // Handle `L&` special case before stripping non-alphanumerics.
    if spec.eq_ignore_ascii_case("L&") {
        return Some((UnicodeProperty::CasedLetter, inverted));
    }

    // Check for `key:value` or `key=value` syntax.
    if let Some(sep_pos) = spec.find([':', '=']) {
        let key = normalize_prop_name(&spec[..sep_pos]);
        let val = normalize_prop_name(&spec[sep_pos + 1..]);
        let prop = match key.as_str() {
            "sc" | "script" => UnicodeProperty::Script(lookup_alias_u8(SCRIPT_ALIASES, &val)?),
            "scx" | "scriptextensions" => {
                UnicodeProperty::ScriptExt(lookup_alias_u8(SCRIPT_ALIASES, &val)?)
            }
            "bc" | "bidiclass" => {
                UnicodeProperty::BidiClass(lookup_alias_u8(BIDI_CLASS_ALIASES, &val)?)
            }
            _ => return None,
        };
        return Some((prop, inverted));
    }

    // Bare property name: General Category, PCRE2 special, Binary Property, or Script_Extensions.
    let norm = normalize_prop_name(spec);
    let prop = match norm.as_str() {
        // Major General Categories
        "c" | "other" => UnicodeProperty::MajorCategory(MAJOR_C),
        "l" | "letter" => UnicodeProperty::MajorCategory(MAJOR_L),
        "lc" | "casedletter" => UnicodeProperty::CasedLetter,
        "m" | "mark" | "combiningmark" => UnicodeProperty::MajorCategory(MAJOR_M),
        "n" | "number" => UnicodeProperty::MajorCategory(MAJOR_N),
        "p" | "punctuation" => UnicodeProperty::MajorCategory(MAJOR_P),
        "s" | "symbol" => UnicodeProperty::MajorCategory(MAJOR_S),
        "z" | "separator" => UnicodeProperty::MajorCategory(MAJOR_Z),
        // Particular General Categories
        "cc" | "control" | "cntrl" => UnicodeProperty::GeneralCategory(GC_CC),
        "cf" | "format" => UnicodeProperty::GeneralCategory(GC_CF),
        "cn" | "unassigned" => UnicodeProperty::GeneralCategory(GC_CN),
        "co" | "privateuse" => UnicodeProperty::GeneralCategory(GC_CO),
        "cs" | "surrogate" => UnicodeProperty::GeneralCategory(GC_CS),
        "ll" | "lowercaseletter" => UnicodeProperty::GeneralCategory(GC_LL),
        "lm" | "modifierletter" => UnicodeProperty::GeneralCategory(GC_LM),
        "lo" | "otherletter" => UnicodeProperty::GeneralCategory(GC_LO),
        "lt" | "titlecaseletter" => UnicodeProperty::GeneralCategory(GC_LT),
        "lu" | "uppercaseletter" => UnicodeProperty::GeneralCategory(GC_LU),
        "mc" | "spacingmark" => UnicodeProperty::GeneralCategory(GC_MC),
        "me" | "enclosingmark" => UnicodeProperty::GeneralCategory(GC_ME),
        "mn" | "nonspacingmark" => UnicodeProperty::GeneralCategory(GC_MN),
        "nd" | "decimalnumber" | "digit" => UnicodeProperty::GeneralCategory(GC_ND),
        "nl" | "letternumber" => UnicodeProperty::GeneralCategory(GC_NL),
        "no" | "othernumber" => UnicodeProperty::GeneralCategory(GC_NO),
        "pc" | "connectorpunctuation" => UnicodeProperty::GeneralCategory(GC_PC),
        "pd" | "dashpunctuation" => UnicodeProperty::GeneralCategory(GC_PD),
        "pe" | "closepunctuation" => UnicodeProperty::GeneralCategory(GC_PE),
        "pf" | "finalpunctuation" => UnicodeProperty::GeneralCategory(GC_PF),
        "pi" | "initialpunctuation" => UnicodeProperty::GeneralCategory(GC_PI),
        "po" | "otherpunctuation" => UnicodeProperty::GeneralCategory(GC_PO),
        "ps" | "openpunctuation" => UnicodeProperty::GeneralCategory(GC_PS),
        "sc" | "currencysymbol" => UnicodeProperty::GeneralCategory(GC_SC),
        "sk" | "modifiersymbol" => UnicodeProperty::GeneralCategory(GC_SK),
        "sm" | "mathsymbol" => UnicodeProperty::GeneralCategory(GC_SM),
        "so" | "othersymbol" => UnicodeProperty::GeneralCategory(GC_SO),
        "zl" | "lineseparator" => UnicodeProperty::GeneralCategory(GC_ZL),
        "zp" | "paragraphseparator" => UnicodeProperty::GeneralCategory(GC_ZP),
        "zs" | "spaceseparator" => UnicodeProperty::GeneralCategory(GC_ZS),
        // PCRE2 special properties
        "any" => UnicodeProperty::Any,
        "assigned" => UnicodeProperty::Assigned,
        "ascii" => UnicodeProperty::Ascii,
        "xan" => UnicodeProperty::Xan,
        "xps" => UnicodeProperty::Xps,
        "xsp" => UnicodeProperty::Xsp,
        "xuc" => UnicodeProperty::Xuc,
        "xwd" => UnicodeProperty::Xwd,
        "incb" => UnicodeProperty::Incb,
        _ => {
            if let Some(mask) = lookup_alias_u64(BPROP_ALIASES, &norm) {
                UnicodeProperty::Binary(mask)
            } else {
                // In PCRE2, bare script names match Script_Extensions (`scx`).
                let script_id = lookup_alias_u8(SCRIPT_ALIASES, &norm)?;
                UnicodeProperty::ScriptExt(script_id)
            }
        }
    };
    Some((prop, inverted))
}

/// Canonical simple case-folding representative (smallest code point in equivalence class).
#[inline]
fn fold_canonical(cp: u32) -> u32 {
    if let Ok(idx) = CASE_FOLD_INDEX.binary_search_by_key(&cp, |&(k, _)| k) {
        let off = CASE_FOLD_INDEX[idx].1 as usize;
        CASE_FOLD_SETS[off + 1]
    } else {
        cp
    }
}

/// Check whether two code points are equal under caseless matching.
#[inline]
pub(crate) fn caseless_eq(a: u32, b: u32, utf: bool, restrict: bool, turkish: bool) -> bool {
    if a == b {
        return true;
    }
    if !utf {
        // Non-UTF mode: ASCII case folding only (raw byte semantics).
        return a < 128 && b < 128 && (a as u8).eq_ignore_ascii_case(&(b as u8));
    }
    if turkish {
        // Turkish casing: I (0x49) <-> ı (0x0131), i (0x69) <-> İ (0x0130).
        if matches!(a, 0x49 | 0x69 | 0x0130 | 0x0131) || matches!(b, 0x49 | 0x69 | 0x0130 | 0x0131)
        {
            return matches!(
                (a, b),
                (0x49, 0x0131) | (0x0131, 0x49) | (0x69, 0x0130) | (0x0130, 0x69)
            );
        }
    }
    if restrict && ((a < 128) != (b < 128)) {
        return false;
    }
    fold_canonical(a) == fold_canonical(b)
}

/// Push all caseless equivalents of `cp` (including `cp` itself) into `out`.
pub(crate) fn caseless_equivalents(
    cp: u32,
    utf: bool,
    restrict: bool,
    turkish: bool,
    out: &mut Vec<u32>,
) {
    if !utf {
        out.push(cp);
        if cp < 128 {
            let b = cp as u8;
            if b.is_ascii_lowercase() {
                out.push(b.to_ascii_uppercase() as u32);
            } else if b.is_ascii_uppercase() {
                out.push(b.to_ascii_lowercase() as u32);
            }
        }
        return;
    }
    if turkish {
        match cp {
            0x49 | 0x0131 => {
                out.push(0x49);
                out.push(0x0131);
                return;
            }
            0x69 | 0x0130 => {
                out.push(0x69);
                out.push(0x0130);
                return;
            }
            _ => {}
        }
    }
    if let Ok(idx) = CASE_FOLD_INDEX.binary_search_by_key(&cp, |&(k, _)| k) {
        let off = CASE_FOLD_INDEX[idx].1 as usize;
        let len = CASE_FOLD_SETS[off] as usize;
        let cp_ascii = cp < 128;
        for &eq_cp in &CASE_FOLD_SETS[off + 1..off + 1 + len] {
            if !restrict || (eq_cp < 128) == cp_ascii {
                out.push(eq_cp);
            }
        }
    } else {
        out.push(cp);
    }
}

/// Decode one UTF-8 scalar value starting at `subject[pos]`.
/// Returns `(codepoint, next_byte_pos)`. Assumes valid UTF-8 in UTF mode.
#[inline]
pub(crate) fn decode_utf8(subject: &[u8], pos: usize) -> Option<(u32, usize)> {
    let b0 = *subject.get(pos)?;
    if b0 < 0x80 {
        return Some((b0 as u32, pos + 1));
    }
    if b0 < 0xC2 {
        return None;
    }
    if b0 < 0xE0 {
        let b1 = *subject.get(pos + 1)?;
        if (b1 & 0xC0) != 0x80 {
            return None;
        }
        let cp = ((b0 as u32 & 0x1F) << 6) | (b1 as u32 & 0x3F);
        return Some((cp, pos + 2));
    }
    if b0 < 0xF0 {
        let b1 = *subject.get(pos + 1)?;
        let b2 = *subject.get(pos + 2)?;
        if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 {
            return None;
        }
        let cp = ((b0 as u32 & 0x0F) << 12) | ((b1 as u32 & 0x3F) << 6) | (b2 as u32 & 0x3F);
        if cp < 0x800 || (0xD800..=0xDFFF).contains(&cp) {
            return None;
        }
        return Some((cp, pos + 3));
    }
    if b0 <= 0xF4 {
        let b1 = *subject.get(pos + 1)?;
        let b2 = *subject.get(pos + 2)?;
        let b3 = *subject.get(pos + 3)?;
        if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
            return None;
        }
        let cp = ((b0 as u32 & 0x07) << 18)
            | ((b1 as u32 & 0x3F) << 12)
            | ((b2 as u32 & 0x3F) << 6)
            | (b3 as u32 & 0x3F);
        if !(0x1_0000..=0x10_FFFF).contains(&cp) {
            return None;
        }
        return Some((cp, pos + 4));
    }
    None
}

/// Decode the UTF-8 scalar value immediately preceding `pos`.
#[inline]
pub(crate) fn decode_utf8_before(subject: &[u8], pos: usize) -> Option<(u32, usize)> {
    if pos == 0 || pos > subject.len() {
        return None;
    }
    let mut start = pos - 1;
    let mut steps = 0usize;
    while start > 0 && (subject[start] & 0xC0) == 0x80 && steps < 3 {
        start -= 1;
        steps += 1;
    }
    let (cp, end) = decode_utf8(subject, start)?;
    if end == pos { Some((cp, start)) } else { None }
}

/// Step backward by `n` characters from `pos` in UTF or raw-byte mode.
#[inline]
pub(crate) fn step_back_chars(
    subject: &[u8],
    mut pos: usize,
    n: usize,
    utf: bool,
) -> Option<usize> {
    if !utf {
        return pos.checked_sub(n);
    }
    for _ in 0..n {
        let (_, prev) = decode_utf8_before(subject, pos)?;
        pos = prev;
    }
    Some(pos)
}

/// Match one UAX #29 (Unicode 16.0.0) Extended Grapheme Cluster (`\X`) starting at `pos`.
/// Returns the end byte offset of the matched cluster, or `None` if at end of subject.
pub(crate) fn match_grapheme_cluster(subject: &[u8], pos: usize, utf: bool) -> Option<usize> {
    if pos >= subject.len() {
        return None;
    }
    if !utf {
        // Non-UTF mode: CRLF is one cluster; any other single byte is one cluster.
        if subject[pos] == b'\r' && subject.get(pos + 1) == Some(&b'\n') {
            return Some(pos + 2);
        }
        return Some(pos + 1);
    }

    let (first_cp, mut cur) = decode_utf8(subject, pos)?;
    let first_rec = record(first_cp);
    let mut prev_gcb = first_rec.gcb();

    // GB3: CR x LF; GB4: (Control | CR | LF) ÷
    if prev_gcb == GCB_CR {
        if let Some((next_cp, next_pos)) = decode_utf8(subject, cur)
            && next_cp == 0x0A
        {
            return Some(next_pos);
        }
        return Some(cur);
    }
    if prev_gcb == GCB_LF || prev_gcb == GCB_CONTROL {
        return Some(cur);
    }

    // Track state for GB11 (Extended_Pictographic Extend* ZWJ x Extended_Pictographic),
    // GB9c (InCB=Consonant [InCB=Extend|Linker]* InCB=Linker [InCB=Extend|Linker]* x InCB=Consonant),
    // and GB12/13 (RI pair counting within this cluster).
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EmojiState {
        None,
        PictOrExtend,
        AfterZwj,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum IncbState {
        None,
        Consonant,
        AfterLinker,
    }

    let mut emoji_state = if (first_rec.bprops & BPROP_EXTENDED_PICTOGRAPHIC) != 0 {
        EmojiState::PictOrExtend
    } else {
        EmojiState::None
    };
    let mut incb_state = if first_rec.incb() == INCB_CONSONANT {
        IncbState::Consonant
    } else {
        IncbState::None
    };
    let mut ri_count: usize = usize::from(prev_gcb == GCB_REGIONAL_INDICATOR);

    while let Some((next_cp, next_pos)) = decode_utf8(subject, cur) {
        let next_rec = record(next_cp);
        let next_gcb = next_rec.gcb();
        let next_incb = next_rec.incb();
        let next_is_ext_pict = (next_rec.bprops & BPROP_EXTENDED_PICTOGRAPHIC) != 0;

        // GB4 / GB5: always break around Control, CR, LF (CR x LF already handled above).
        if matches!(next_gcb, GCB_CONTROL | GCB_CR | GCB_LF) {
            break;
        }

        let no_break =
            // GB6: L x (L | V | LV | LVT)
            (prev_gcb == GCB_L && matches!(next_gcb, GCB_L | GCB_V | GCB_LV | GCB_LVT))
            // GB7: (LV | V) x (V | T)
            || (matches!(prev_gcb, GCB_LV | GCB_V) && matches!(next_gcb, GCB_V | GCB_T))
            // GB8: (LVT | T) x T
            || (matches!(prev_gcb, GCB_LVT | GCB_T) && next_gcb == GCB_T)
            // GB9: x (Extend | ZWJ)
            || matches!(next_gcb, GCB_EXTEND | GCB_ZWJ)
            // GB9a: x SpacingMark
            || next_gcb == GCB_SPACINGMARK
            // GB9b: Prepend x
            || prev_gcb == GCB_PREPEND
            // GB9c: Indic Conjunct Break
            || (incb_state == IncbState::AfterLinker && next_incb == INCB_CONSONANT)
            // GB11: ExtPict Extend* ZWJ x ExtPict
            || (emoji_state == EmojiState::AfterZwj && next_is_ext_pict)
            // GB12/13: RI x RI when an odd number of RIs precede
            || (prev_gcb == GCB_REGIONAL_INDICATOR
                && next_gcb == GCB_REGIONAL_INDICATOR
                && (ri_count % 2 == 1));

        if !no_break {
            break;
        }

        // Advance cluster and update state machines.
        cur = next_pos;
        prev_gcb = next_gcb;

        if next_gcb == GCB_REGIONAL_INDICATOR {
            ri_count += 1;
        } else {
            ri_count = 0;
        }

        emoji_state = if next_is_ext_pict
            || (emoji_state == EmojiState::PictOrExtend && next_gcb == GCB_EXTEND)
        {
            EmojiState::PictOrExtend
        } else if emoji_state == EmojiState::PictOrExtend && next_gcb == GCB_ZWJ {
            EmojiState::AfterZwj
        } else {
            EmojiState::None
        };

        incb_state = match (incb_state, next_incb) {
            (_, INCB_CONSONANT) => IncbState::Consonant,
            (IncbState::Consonant | IncbState::AfterLinker, INCB_LINKER) => IncbState::AfterLinker,
            (IncbState::Consonant, INCB_EXTEND) => IncbState::Consonant,
            (IncbState::AfterLinker, INCB_EXTEND) => IncbState::AfterLinker,
            _ => IncbState::None,
        };
    }

    Some(cur)
}

/// Check whether `subject[start..end]` is a valid PCRE2 10.47 script run
/// (`(*script_run:...)` / `(*atomic_script_run:...)`).
///
/// Rules (PCRE2 10.47 / UTS #39):
/// - In non-UTF mode, all runs are valid.
/// - All decimal digits (`Nd`) in the run must belong to the same decimal digit set.
/// - All non-`Common`/non-`Inherited` characters must share at least one common script
///   (via `Script_Extensions`), OR all belong to one of the three East Asian multi-script
///   sets: Japanese (`Han` + `Hiragana` + `Katakana`), Taiwanese (`Han` + `Bopomofo`),
///   or Korean (`Han` + `Hangul`).
pub(crate) fn is_valid_script_run(subject: &[u8], start: usize, end: usize, utf: bool) -> bool {
    if !utf || start >= end {
        return true;
    }

    // Script IDs assigned deterministically by `gen-pcre2-ucd`:
    // 0 = Unknown, 1 = Common, 2 = Inherited.
    const SCRIPT_COMMON: u8 = 1;
    const SCRIPT_INHERITED: u8 = 2;

    let han_id = lookup_alias_u8(SCRIPT_ALIASES, "han").unwrap_or(255);
    let hira_id = lookup_alias_u8(SCRIPT_ALIASES, "hiragana").unwrap_or(255);
    let kata_id = lookup_alias_u8(SCRIPT_ALIASES, "katakana").unwrap_or(255);
    let bopo_id = lookup_alias_u8(SCRIPT_ALIASES, "bopomofo").unwrap_or(255);
    let hang_id = lookup_alias_u8(SCRIPT_ALIASES, "hangul").unwrap_or(255);

    let mut required_scripts: Option<Vec<u8>> = None;
    let mut allow_japanese = true;
    let mut allow_taiwanese = true;
    let mut allow_korean = true;
    let mut digit_base: Option<u32> = None;

    let mut pos = start;
    while pos < end {
        let Some((cp, next)) = decode_utf8(subject, pos) else {
            return false;
        };
        pos = next;
        let rec = record(cp);

        // 1. Decimal digit set consistency check.
        if rec.gc == GC_ND {
            let base = decimal_digit_zero_base(cp);
            if let Some(prev_base) = digit_base {
                if prev_base != base {
                    return false;
                }
            } else {
                digit_base = Some(base);
            }
        }

        // 2. Script / Script_Extensions check.
        let single_buf = [rec.script];
        let cp_scripts: &[u8] = if rec.scx_idx == 0 {
            if rec.script == SCRIPT_COMMON || rec.script == SCRIPT_INHERITED {
                continue;
            }
            &single_buf
        } else {
            let s = rec.scx_idx as usize;
            let len = SCX_LISTS[s] as usize;
            &SCX_LISTS[s + 1..s + 1 + len]
        };

        if allow_japanese {
            allow_japanese = cp_scripts
                .iter()
                .any(|&s| s == han_id || s == hira_id || s == kata_id);
        }
        if allow_taiwanese {
            allow_taiwanese = cp_scripts.iter().any(|&s| s == han_id || s == bopo_id);
        }
        if allow_korean {
            allow_korean = cp_scripts.iter().any(|&s| s == han_id || s == hang_id);
        }

        match &mut required_scripts {
            None => {
                required_scripts = Some(cp_scripts.to_vec());
            }
            Some(req) => {
                req.retain(|s| cp_scripts.contains(s));
            }
        }

        let single_ok = required_scripts.as_ref().is_none_or(|req| !req.is_empty());
        if !single_ok && !allow_japanese && !allow_taiwanese && !allow_korean {
            return false;
        }
    }

    true
}

/// Return the code point of digit `0` for any `Nd` decimal digit code point.
fn decimal_digit_zero_base(cp: u32) -> u32 {
    // Mathematical Alphanumeric Symbols contain 5 contiguous 10-digit blocks starting at U+1D7CE.
    if (0x1D7CE..=0x1D7FF).contains(&cp) {
        return 0x1D7CE + ((cp - 0x1D7CE) / 10) * 10;
    }
    let mut base = cp;
    let mut steps = 0u32;
    while base > 0 && steps < 9 && record(base - 1).gc == GC_ND {
        base -= 1;
        steps += 1;
    }
    base
}
