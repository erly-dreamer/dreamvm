//! Iterative heap-stack PCRE2 10.47 pattern parser.
//!
//! Zero OS-stack recursion is used during parsing, reference resolution, or
//! lookbehind-bound validation. Parenthesis nesting is bounded by
//! [`PARENS_NEST_LIMIT`] and variable-length lookbehind by [`MAX_VARLOOKBEHIND`].

use std::collections::{BTreeMap, HashMap};

use crate::ast::{
    AnchorKind, CharClass, ClassItem, CondKind, ExtClassAstOp, GroupKind, HirArena, HirId, HirNode,
    ParsedPattern, PosixClass, RecurseTarget, RepeatMode, ScanTarget, Shorthand, VerbKind,
};
use crate::options::{Bsr, CompileError, CompileOptions, Newline};
use crate::ucd;

/// Maximum permitted parenthesis nesting depth (matches OTP's compile nesting ceiling).
pub(crate) const PARENS_NEST_LIMIT: usize = 1000;
/// Maximum permitted variable-length lookbehind branch length in characters (PCRE2 10.47 `MAX_VARLOOKBEHIND`).
pub(crate) const MAX_VARLOOKBEHIND: u32 = 255;
/// Maximum permitted fixed-length lookbehind branch length in characters (PCRE2 10.47).
pub(crate) const MAX_FIXLOOKBEHIND: u32 = 65_535;
/// Maximum permitted `{m,n}` quantifier repeat count (PCRE2 10.47).
const MAX_REPEAT_COUNT: u32 = 65_535;
/// Maximum length of a subpattern name.
const MAX_NAME_LEN: usize = 128;

// PCRE2-style diagnostic codes (clean-room numeric constants).
const ERR_END_BACKSLASH: i32 = 101;
const ERR_UNMATCHED_CLOSING_PAREN: i32 = 122;
const ERR_MISSING_CLOSING_PAREN: i32 = 114;
const ERR_MISSING_CLOSING_BRACKET: i32 = 106;
const ERR_RANGE_OUT_OF_ORDER: i32 = 108;
const ERR_NOTHING_TO_REPEAT: i32 = 109;
const ERR_BAD_QUANTIFIER: i32 = 104;
const ERR_UNKNOWN_POSIX: i32 = 130;
const ERR_UNKNOWN_PROPERTY: i32 = 147;
const ERR_UNSUPPORTED_ESCAPE: i32 = 137;
const ERR_BAD_HEX_OR_OCTAL: i32 = 134;
const ERR_LOOKBEHIND_TOO_LONG: i32 = 125;
const ERR_LOOKBEHIND_UNBOUNDED: i32 = 125;
const ERR_DUP_NAME: i32 = 143;
const ERR_BAD_NAME: i32 = 142;
const ERR_NONEXISTENT_SUBPATTERN: i32 = 115;
const ERR_PARENS_NEST_LIMIT: i32 = 119;
const ERR_NEVER_UTF: i32 = 174;
/// PCRE2's text for `ERR74`, an early error reported at offset 0.
const NEVER_UTF_MESSAGE: &str = "using UTF is disabled by the application";
const ERR_INVALID_UTF: i32 = 199;
const ERR_UNKNOWN_VERB: i32 = 160;
const ERR_COND_TOO_MANY_BRANCHES: i32 = 127;
const ERR_SYNTAX: i32 = 124;

#[derive(Clone, Copy, Debug)]
struct ActiveFlags {
    caseless: bool,
    multiline: bool,
    dotall: bool,
    extended: bool,
    extended_more: bool,
    ungreedy: bool,
    dupnames: bool,
    no_auto_capture: bool,
    ucp: bool,
    caseless_restrict: bool,
    turkish_casing: bool,
}

impl ActiveFlags {
    fn from_options(opts: CompileOptions) -> Self {
        let extended_more = opts.contains(CompileOptions::EXTENDED_MORE);
        Self {
            caseless: opts.contains(CompileOptions::CASELESS),
            multiline: opts.contains(CompileOptions::MULTILINE),
            dotall: opts.contains(CompileOptions::DOTALL),
            extended: opts.contains(CompileOptions::EXTENDED) || extended_more,
            extended_more,
            ungreedy: opts.contains(CompileOptions::UNGREEDY),
            dupnames: opts.contains(CompileOptions::DUPNAMES),
            no_auto_capture: opts.contains(CompileOptions::NO_AUTO_CAPTURE),
            ucp: opts.contains(CompileOptions::UCP),
            caseless_restrict: opts.contains(CompileOptions::CASELESS_RESTRICT),
            turkish_casing: opts.contains(CompileOptions::TURKISH_CASING),
        }
    }
}

enum FrameKind {
    Root,
    Group(GroupKind),
    Conditional {
        cond: Option<CondKind>,
    },
    /// Temporary frame while parsing the assertion header of `(?(?=...)yes|no)`.
    CondAssertion {
        kind: GroupKind,
    },
}

struct ParseFrame {
    kind: FrameKind,
    open_offset: usize,
    saved_flags: ActiveFlags,
    alts: Vec<Vec<HirId>>,
    current: Vec<HirId>,
    /// For `BranchReset`: `(base_group_num, max_group_num)`.
    branch_reset: Option<(u32, u32)>,
}

/// Deferred decimal escape (`\10`..`\99`) resolved once `capture_count` is final.
struct PendingDecimalEscape {
    node_id: HirId,
    decimal_val: u32,
    groups_so_far: u32,
    octal_val: Option<u8>,
    offset: usize,
    caseless: bool,
    restrict: bool,
    turkish: bool,
}

/// Parse `pattern` into a validated [`ParsedPattern`].
pub(crate) fn parse_pattern(
    pattern: &[u8],
    mut options: CompileOptions,
    mut newline: Newline,
    mut bsr: Bsr,
) -> Result<ParsedPattern, CompileError> {
    if options.contains(CompileOptions::NEVER_UTF) && options.contains(CompileOptions::UTF) {
        return Err(CompileError::new(ERR_NEVER_UTF, 0, NEVER_UTF_MESSAGE));
    }

    // 1. Parse leading compile-time `(*VERB)` directives.
    let mut pos = 0usize;
    let mut default_notempty = false;
    let mut default_notempty_atstart = false;
    let mut limit_match: Option<u32> = None;
    let mut limit_depth: Option<u32> = None;
    let mut limit_heap: Option<u32> = None;

    while pattern[pos..].starts_with(b"(*") {
        let verb_start = pos;
        let Some(rel_close) = pattern[pos + 2..].iter().position(|&b| b == b')') else {
            return Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                verb_start,
                "unterminated (*VERB)",
            ));
        };
        let verb_bytes = &pattern[pos + 2..pos + 2 + rel_close];
        let verb_str = std::str::from_utf8(verb_bytes)
            .map_err(|_| CompileError::new(ERR_UNKNOWN_VERB, verb_start, "non-ASCII verb name"))?;

        let consumed = match verb_str {
            "UTF" | "UTF8" => {
                if options.contains(CompileOptions::NEVER_UTF) {
                    // PCRE2 reports this after skipping the directive's closing paren.
                    let after_directive = pos + 2 + rel_close + 1;
                    return Err(CompileError::new(
                        ERR_NEVER_UTF,
                        after_directive,
                        NEVER_UTF_MESSAGE,
                    ));
                }
                options.insert(CompileOptions::UTF);
                true
            }
            "UCP" => {
                options.insert(CompileOptions::UCP);
                true
            }
            "CR" => {
                newline = Newline::Cr;
                true
            }
            "LF" => {
                newline = Newline::Lf;
                true
            }
            "CRLF" => {
                newline = Newline::CrLf;
                true
            }
            "ANY" => {
                newline = Newline::Any;
                true
            }
            "ANYCRLF" => {
                newline = Newline::AnyCrLf;
                true
            }
            "NUL" => {
                newline = Newline::Nul;
                true
            }
            "BSR_ANYCRLF" => {
                bsr = Bsr::AnyCrLf;
                true
            }
            "BSR_UNICODE" => {
                bsr = Bsr::Unicode;
                true
            }
            "NO_AUTO_POSSESS" => {
                options.insert(CompileOptions::NO_AUTO_POSSESS);
                true
            }
            "NO_START_OPT" => {
                options.insert(CompileOptions::NO_START_OPTIMIZE);
                true
            }
            "NO_DOTSTAR_ANCHOR" => {
                options.insert(CompileOptions::NO_DOTSTAR_ANCHOR);
                true
            }
            "NOTEMPTY" => {
                default_notempty = true;
                true
            }
            "NOTEMPTY_ATSTART" => {
                default_notempty_atstart = true;
                true
            }
            "CASELESS_RESTRICT" => {
                options.insert(CompileOptions::CASELESS_RESTRICT);
                true
            }
            "TURKISH_CASING" => {
                options.insert(CompileOptions::TURKISH_CASING);
                true
            }
            _ => {
                if let Some(num_str) = verb_str.strip_prefix("LIMIT_MATCH=") {
                    let n = parse_u32_verb(num_str, verb_start)?;
                    limit_match = Some(n);
                    true
                } else if let Some(num_str) = verb_str
                    .strip_prefix("LIMIT_DEPTH=")
                    .or_else(|| verb_str.strip_prefix("LIMIT_RECURSION="))
                {
                    let n = parse_u32_verb(num_str, verb_start)?;
                    limit_depth = Some(n);
                    true
                } else if let Some(num_str) = verb_str.strip_prefix("LIMIT_HEAP=") {
                    let n = parse_u32_verb(num_str, verb_start)?;
                    limit_heap = Some(n);
                    true
                } else {
                    // Not a leading compile-time verb; stop scanning leading verbs so the
                    // main parser handles or rejects it (e.g. `(*FAIL)`).
                    false
                }
            }
        };

        if consumed {
            pos += 2 + rel_close + 1;
        } else {
            break;
        }
    }

    let utf = options.contains(CompileOptions::UTF);
    if utf && let Err(e) = std::str::from_utf8(pattern) {
        return Err(CompileError::new(
            ERR_INVALID_UTF,
            e.valid_up_to(),
            "invalid UTF-8 in pattern",
        ));
    }

    let mut parser = Parser {
        pattern,
        pos,
        utf,
        newline,
        options,
        flags: ActiveFlags::from_options(options),
        arena: HirArena::new(),
        next_group: 0,
        max_group: 0,
        name_to_groups: BTreeMap::new(),
        pending_decimals: Vec::new(),
        frames: vec![ParseFrame {
            kind: FrameKind::Root,
            open_offset: 0,
            saved_flags: ActiveFlags::from_options(options),
            alts: Vec::new(),
            current: Vec::new(),
            branch_reset: None,
        }],
    };

    let root = parser.parse_all()?;
    parser.resolve_references()?;

    // Build sorted `(name, group_number)` table and `named_groups` table.
    let mut names: Vec<(String, u32)> = Vec::new();
    let mut named_groups: Vec<Vec<u32>> = Vec::new();
    let mut name_to_id: HashMap<String, u32> = HashMap::new();
    for (name, mut groups) in parser.name_to_groups {
        groups.sort_unstable();
        groups.dedup();
        let id = named_groups.len() as u32;
        for &g in &groups {
            names.push((name.clone(), g));
        }
        named_groups.push(groups);
        name_to_id.insert(name, id);
    }

    // Rewrite named backrefs, named conditionals, named recursions, and scan_substring targets.
    for node in &mut parser.arena.nodes {
        match node {
            HirNode::BackrefName {
                name,
                offset,
                caseless,
                restrict,
                turkish,
            } => {
                let Some(&name_id) = name_to_id.get(name.as_str()) else {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        *offset,
                        format!("reference to non-existent named subpattern `{name}`"),
                    ));
                };
                *node = HirNode::BackrefNameId {
                    name_id,
                    caseless: *caseless,
                    restrict: *restrict,
                    turkish: *turkish,
                };
            }
            HirNode::Recurse { target, offset } => {
                if let RecurseTarget::Named(name) = target {
                    let Some(&name_id) = name_to_id.get(name.as_str()) else {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            *offset,
                            format!("subroutine call to non-existent named subpattern `{name}`"),
                        ));
                    };
                    let first_group = named_groups[name_id as usize][0];
                    *target = RecurseTarget::Group(first_group);
                }
            }
            HirNode::Conditional { cond, .. } => match cond {
                CondKind::NamedGroupSet { name, offset } => {
                    let Some(&name_id) = name_to_id.get(name.as_str()) else {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            *offset,
                            format!("reference to non-existent named subpattern `{name}`"),
                        ));
                    };
                    *cond = CondKind::NamedGroupId(name_id);
                }
                CondKind::InRecursionNamed { name, offset } => {
                    let Some(&name_id) = name_to_id.get(name.as_str()) else {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            *offset,
                            format!("reference to non-existent named subpattern `{name}`"),
                        ));
                    };
                    *cond = CondKind::InRecursionNameId(name_id);
                }
                _ => {}
            },
            HirNode::Group {
                kind: GroupKind::ScanSubstring { targets, resolved },
                ..
            } => {
                resolved.clear();
                for t in targets.iter() {
                    match t {
                        ScanTarget::Group { group, offset } => {
                            if *group == 0 || *group > parser.max_group {
                                return Err(CompileError::new(
                                    ERR_NONEXISTENT_SUBPATTERN,
                                    *offset,
                                    format!(
                                        "scan_substring reference to non-existent group {group}"
                                    ),
                                ));
                            }
                            resolved.push(*group);
                        }
                        ScanTarget::Named { name, offset } => {
                            let Some(&name_id) = name_to_id.get(name.as_str()) else {
                                return Err(CompileError::new(
                                    ERR_NONEXISTENT_SUBPATTERN,
                                    *offset,
                                    format!(
                                        "scan_substring reference to non-existent named group `{name}`"
                                    ),
                                ));
                            };
                            resolved.extend_from_slice(&named_groups[name_id as usize]);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let (max_lookbehind, char_bounds) = validate_lookbehinds(&mut parser.arena, root)?;

    Ok(ParsedPattern {
        arena: parser.arena,
        root,
        capture_count: parser.max_group,
        options,
        newline,
        bsr,
        default_notempty,
        default_notempty_atstart,
        limit_match,
        limit_depth,
        limit_heap,
        names,
        named_groups,
        max_lookbehind,
        char_bounds,
    })
}

fn parse_u32_verb(s: &str, offset: usize) -> Result<u32, CompileError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CompileError::new(
            ERR_SYNTAX,
            offset,
            "invalid numeric argument in (*LIMIT_...)",
        ));
    }
    s.parse::<u32>()
        .map_err(|_| CompileError::new(ERR_SYNTAX, offset, "numeric verb argument out of range"))
}

struct Parser<'a> {
    pattern: &'a [u8],
    pos: usize,
    utf: bool,
    newline: Newline,
    options: CompileOptions,
    flags: ActiveFlags,
    arena: HirArena,
    next_group: u32,
    max_group: u32,
    name_to_groups: BTreeMap<String, Vec<u32>>,
    pending_decimals: Vec<PendingDecimalEscape>,
    frames: Vec<ParseFrame>,
}

impl<'a> Parser<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.pattern.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, delta: usize) -> Option<u8> {
        self.pattern.get(self.pos + delta).copied()
    }

    fn next_char(&mut self) -> Option<u32> {
        if self.pos >= self.pattern.len() {
            return None;
        }
        if !self.utf {
            let b = self.pattern[self.pos] as u32;
            self.pos += 1;
            return Some(b);
        }
        let (cp, next) = ucd::decode_utf8(self.pattern, self.pos)?;
        self.pos = next;
        Some(cp)
    }

    fn push_item(&mut self, id: HirId) {
        self.frames
            .last_mut()
            .expect("root frame always present")
            .current
            .push(id);
    }

    fn alloc_group(&mut self) -> u32 {
        self.next_group += 1;
        if self.next_group > self.max_group {
            self.max_group = self.next_group;
        }
        self.next_group
    }

    fn register_name(
        &mut self,
        name: String,
        group_num: u32,
        offset: usize,
    ) -> Result<(), CompileError> {
        let allow_dup = self.options.contains(CompileOptions::DUPNAMES) || self.flags.dupnames;
        let entry = self.name_to_groups.entry(name).or_default();
        if !allow_dup && entry.iter().any(|&existing| existing != group_num) {
            return Err(CompileError::new(
                ERR_DUP_NAME,
                offset,
                "two named subpatterns have the same name (PCRE2_DUPNAMES not set)",
            ));
        }
        if !entry.contains(&group_num) {
            entry.push(group_num);
        }
        Ok(())
    }

    /// Return the byte length of an extended-mode (`(?x)`) whitespace character at `self.pos`.
    fn extended_ws_len(&self) -> Option<usize> {
        let b = *self.pattern.get(self.pos)?;
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C) {
            return Some(1);
        }
        if !self.utf {
            return (b == 0x85).then_some(1);
        }
        // In UTF mode, PCRE2 extended whitespace also includes U+0085 (NEL),
        // U+200E (LRM), U+200F (RLM), U+2028 (LS), and U+2029 (PS).
        if b == 0xC2 && self.peek_at(1) == Some(0x85) {
            return Some(2);
        }
        if b == 0xE2
            && self.peek_at(1) == Some(0x80)
            && matches!(self.peek_at(2), Some(0x8E | 0x8F | 0xA8 | 0xA9))
        {
            return Some(3);
        }
        None
    }

    /// Skip extended-mode whitespace and `#` comments when `(?x)` is active.
    fn skip_extended_trivia(&mut self) {
        if !self.flags.extended {
            return;
        }
        while self.pos < self.pattern.len() {
            if let Some(ws_len) = self.extended_ws_len() {
                self.pos += ws_len;
                continue;
            }
            if self.pattern[self.pos] == b'#' {
                self.pos += 1;
                while self.pos < self.pattern.len() {
                    if let Some(nl_len) = self.newline.match_at(self.pattern, self.pos, self.utf) {
                        self.pos += nl_len;
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
    }

    fn parse_all(&mut self) -> Result<HirId, CompileError> {
        while self.pos < self.pattern.len() {
            self.skip_extended_trivia();
            if self.pos >= self.pattern.len() {
                break;
            }
            let b = self.pattern[self.pos];

            match b {
                b'(' => self.parse_open_paren()?,
                b')' => self.parse_close_paren()?,
                b'|' => self.parse_alternation()?,
                b'[' => {
                    let cls = self.parse_char_class()?;
                    let id = self.arena.push(HirNode::Class(cls));
                    self.push_item(id);
                }
                b'^' => {
                    self.pos += 1;
                    let id = self.arena.push(HirNode::Anchor(AnchorKind::Bol {
                        multiline: self.flags.multiline,
                    }));
                    self.push_item(id);
                }
                b'$' => {
                    self.pos += 1;
                    let id = self.arena.push(HirNode::Anchor(AnchorKind::Eol {
                        multiline: self.flags.multiline,
                        dollar_endonly: self.options.contains(CompileOptions::DOLLAR_ENDONLY),
                    }));
                    self.push_item(id);
                }
                b'.' => {
                    self.pos += 1;
                    let id = self.arena.push(HirNode::Dot {
                        dotall: self.flags.dotall,
                    });
                    self.push_item(id);
                }
                b'*' | b'+' | b'?' => self.parse_simple_quantifier()?,
                b'{' => self.parse_brace_or_literal()?,
                b'\\' => self.parse_escape_outside_class()?,
                _ => {
                    let cp = self.next_char().ok_or_else(|| {
                        CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 in pattern")
                    })?;
                    let id = self.arena.push(HirNode::Char {
                        cp,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                }
            }
        }

        if self.frames.len() > 1 {
            return Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                self.pattern.len(),
                "missing closing parenthesis",
            ));
        }

        let root_frame = self.frames.pop().expect("root frame present");
        Ok(self.finish_branches(root_frame.alts, root_frame.current))
    }

    fn finish_branches(&mut self, mut alts: Vec<Vec<HirId>>, current: Vec<HirId>) -> HirId {
        if alts.is_empty() {
            return self.make_concat(current);
        }
        alts.push(current);
        let branch_ids: Vec<HirId> = alts.into_iter().map(|seq| self.make_concat(seq)).collect();
        self.arena.push(HirNode::Alt(branch_ids))
    }

    fn make_concat(&mut self, seq: Vec<HirId>) -> HirId {
        match seq.len() {
            0 => self.arena.push(HirNode::Empty),
            1 => seq[0],
            _ => self.arena.push(HirNode::Concat(seq)),
        }
    }

    fn push_frame(
        &mut self,
        kind: FrameKind,
        open_offset: usize,
        branch_reset: Option<(u32, u32)>,
    ) -> Result<(), CompileError> {
        if self.frames.len() > PARENS_NEST_LIMIT {
            return Err(CompileError::new(
                ERR_PARENS_NEST_LIMIT,
                open_offset,
                "parentheses are too deeply nested (stack check)",
            ));
        }
        self.frames.push(ParseFrame {
            kind,
            open_offset,
            saved_flags: self.flags,
            alts: Vec::new(),
            current: Vec::new(),
            branch_reset,
        });
        Ok(())
    }

    fn parse_open_paren(&mut self) -> Result<(), CompileError> {
        let open_offset = self.pos;
        self.pos += 1; // consume '('

        // Check for `(*...)` backtracking control verbs and verb-form groups.
        if self.peek() == Some(b'*') {
            self.pos += 1; // consume '*'
            return self.parse_star_verb_or_group(open_offset);
        }

        if self.peek() != Some(b'?') {
            // Plain `(...)`: capturing unless `NO_AUTO_CAPTURE`.
            let kind = if self.flags.no_auto_capture {
                GroupKind::NonCapture
            } else {
                GroupKind::Capture(self.alloc_group())
            };
            self.push_frame(FrameKind::Group(kind), open_offset, None)?;
            return Ok(());
        }

        self.pos += 1; // consume '?'
        let Some(next) = self.peek() else {
            return Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                open_offset,
                "unterminated (? group",
            ));
        };

        match next {
            b')' => {
                // Empty option-setting group `(?)` is a valid PCRE2 no-op.
                self.pos += 1;
            }
            b':' => {
                self.pos += 1;
                self.push_frame(FrameKind::Group(GroupKind::NonCapture), open_offset, None)?;
            }
            b'>' => {
                self.pos += 1;
                self.push_frame(FrameKind::Group(GroupKind::Atomic), open_offset, None)?;
            }
            b'|' => {
                self.pos += 1;
                let base = self.next_group;
                self.push_frame(
                    FrameKind::Group(GroupKind::BranchReset),
                    open_offset,
                    Some((base, base)),
                )?;
            }
            b'=' => {
                self.pos += 1;
                self.push_frame(
                    FrameKind::Group(GroupKind::Lookahead {
                        positive: true,
                        atomic: true,
                    }),
                    open_offset,
                    None,
                )?;
            }
            b'!' => {
                self.pos += 1;
                self.push_frame(
                    FrameKind::Group(GroupKind::Lookahead {
                        positive: false,
                        atomic: true,
                    }),
                    open_offset,
                    None,
                )?;
            }
            b'*' => {
                self.pos += 1;
                self.push_frame(
                    FrameKind::Group(GroupKind::Lookahead {
                        positive: true,
                        atomic: false,
                    }),
                    open_offset,
                    None,
                )?;
            }
            b'[' => {
                self.pos += 1;
                let ops = self.parse_extended_char_class(open_offset)?;
                let id = self.arena.push(HirNode::ExtClass(ops));
                self.push_item(id);
            }
            b'<' => {
                self.pos += 1;
                match self.peek() {
                    Some(b'=') => {
                        self.pos += 1;
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: true,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                    }
                    Some(b'!') => {
                        self.pos += 1;
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: false,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                    }
                    Some(b'*') => {
                        self.pos += 1;
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: true,
                                atomic: false,
                            }),
                            open_offset,
                            None,
                        )?;
                    }
                    _ => {
                        let name = self.parse_group_name(b'>', open_offset)?;
                        let num = self.alloc_group();
                        self.register_name(name, num, open_offset)?;
                        self.push_frame(
                            FrameKind::Group(GroupKind::Capture(num)),
                            open_offset,
                            None,
                        )?;
                    }
                }
            }
            b'\'' => {
                self.pos += 1;
                let name = self.parse_group_name(b'\'', open_offset)?;
                let num = self.alloc_group();
                self.register_name(name, num, open_offset)?;
                self.push_frame(FrameKind::Group(GroupKind::Capture(num)), open_offset, None)?;
            }
            b'P' => {
                self.pos += 1;
                match self.peek() {
                    Some(b'<') => {
                        self.pos += 1;
                        let name = self.parse_group_name(b'>', open_offset)?;
                        let num = self.alloc_group();
                        self.register_name(name, num, open_offset)?;
                        self.push_frame(
                            FrameKind::Group(GroupKind::Capture(num)),
                            open_offset,
                            None,
                        )?;
                    }
                    Some(b'=') => {
                        self.pos += 1;
                        let name = self.parse_group_name(b')', open_offset)?;
                        let id = self.arena.push(HirNode::BackrefName {
                            name,
                            offset: open_offset,
                            caseless: self.flags.caseless,
                            restrict: self.flags.caseless_restrict,
                            turkish: self.flags.turkish_casing,
                        });
                        self.push_item(id);
                    }
                    Some(b'>') => {
                        self.pos += 1;
                        let name = self.parse_group_name(b')', open_offset)?;
                        let id = self.arena.push(HirNode::Recurse {
                            target: RecurseTarget::Named(name),
                            offset: open_offset,
                        });
                        self.push_item(id);
                    }
                    _ => {
                        return Err(CompileError::new(
                            ERR_SYNTAX,
                            open_offset,
                            "unrecognized character after (?P",
                        ));
                    }
                }
            }
            b'#' => {
                // Comment `(?#...)`
                self.pos += 1;
                let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b')') else {
                    return Err(CompileError::new(
                        ERR_MISSING_CLOSING_PAREN,
                        open_offset,
                        "unterminated (?# comment",
                    ));
                };
                self.pos += rel + 1;
            }
            b'(' => {
                self.parse_conditional_open(open_offset)?;
            }
            b'R' => {
                self.pos += 1;
                if self.peek() != Some(b')') {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        self.pos,
                        "expected ')' after (?R",
                    ));
                }
                self.pos += 1;
                let id = self.arena.push(HirNode::Recurse {
                    target: RecurseTarget::Whole,
                    offset: open_offset,
                });
                self.push_item(id);
            }
            b'&' => {
                self.pos += 1;
                let name = self.parse_group_name(b')', open_offset)?;
                let id = self.arena.push(HirNode::Recurse {
                    target: RecurseTarget::Named(name),
                    offset: open_offset,
                });
                self.push_item(id);
            }
            b'0'..=b'9' | b'+' => {
                let target = self.parse_numeric_subroutine_target(b')', open_offset)?;
                let id = self.arena.push(HirNode::Recurse {
                    target,
                    offset: open_offset,
                });
                self.push_item(id);
            }
            b'-' if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => {
                let target = self.parse_numeric_subroutine_target(b')', open_offset)?;
                let id = self.arena.push(HirNode::Recurse {
                    target,
                    offset: open_offset,
                });
                self.push_item(id);
            }
            b'i' | b'J' | b'm' | b'n' | b's' | b'U' | b'x' | b'r' | b'-' | b'^' => {
                self.parse_inline_flags(open_offset)?;
            }
            _ => {
                return Err(CompileError::new(
                    ERR_SYNTAX,
                    open_offset,
                    "unrecognized character after (?",
                ));
            }
        }
        Ok(())
    }

    fn parse_numeric_subroutine_target(
        &mut self,
        terminator: u8,
        open_offset: usize,
    ) -> Result<RecurseTarget, CompileError> {
        let sign = match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                1i8
            }
            Some(b'-') => {
                self.pos += 1;
                -1i8
            }
            _ => 0i8,
        };
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek() != Some(terminator) {
            return Err(CompileError::new(
                ERR_SYNTAX,
                self.pos,
                "expected closing delimiter in subroutine call",
            ));
        }
        let digits = std::str::from_utf8(&self.pattern[start..self.pos]).expect("ascii");
        self.pos += 1; // consume terminator
        let num = parse_positive_u32(digits, start)?;
        match sign {
            0 => {
                if num == 0 {
                    Ok(RecurseTarget::Whole)
                } else {
                    Ok(RecurseTarget::Group(num))
                }
            }
            1 => {
                if num == 0 {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        open_offset,
                        "relative subroutine offset cannot be 0",
                    ));
                }
                let target = self
                    .next_group
                    .checked_add(num)
                    .ok_or_else(|| CompileError::new(ERR_SYNTAX, open_offset, "group overflow"))?;
                Ok(RecurseTarget::Group(target))
            }
            -1 => {
                if num == 0 || num > self.next_group {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        open_offset,
                        "relative subroutine reference out of range",
                    ));
                }
                Ok(RecurseTarget::Group(self.next_group + 1 - num))
            }
            _ => unreachable!(),
        }
    }

    fn parse_star_verb_or_group(&mut self, open_offset: usize) -> Result<(), CompileError> {
        // Shorthand mark `(*:name)`
        if self.peek() == Some(b':') {
            self.pos += 1;
            let arg = self.read_verb_arg(open_offset)?;
            if arg.is_empty() || arg.len() > 255 {
                return Err(CompileError::new(
                    ERR_SYNTAX,
                    open_offset,
                    "invalid mark name length in (*:name)",
                ));
            }
            let id = self.arena.push(HirNode::Verb {
                kind: VerbKind::Mark,
                arg: Some(arg),
            });
            self.push_item(id);
            return Ok(());
        }

        // Read verb identifier up to `:` or `)`.
        let name_start = self.pos;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            self.pos += 1;
        }
        let name_str = std::str::from_utf8(&self.pattern[name_start..self.pos])
            .map_err(|_| CompileError::new(ERR_UNKNOWN_VERB, open_offset, "invalid verb name"))?;

        match self.peek() {
            Some(b':') => {
                self.pos += 1; // consume ':'
                // Check group-opening verbs first (body continues until matching ')').
                match name_str {
                    "pla" | "positive_lookahead" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookahead {
                                positive: true,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "nla" | "negative_lookahead" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookahead {
                                positive: false,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "plb" | "positive_lookbehind" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: true,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "nlb" | "negative_lookbehind" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: false,
                                atomic: true,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "napla" | "non_atomic_positive_lookahead" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookahead {
                                positive: true,
                                atomic: false,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "naplb" | "non_atomic_positive_lookbehind" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::Lookbehind {
                                positive: true,
                                atomic: false,
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "atomic" => {
                        self.push_frame(FrameKind::Group(GroupKind::Atomic), open_offset, None)?;
                        return Ok(());
                    }
                    "script_run" | "sr" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::ScriptRun { atomic: false }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "atomic_script_run" | "asr" => {
                        self.push_frame(
                            FrameKind::Group(GroupKind::ScriptRun { atomic: true }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    "scan_substring" | "scs" => {
                        let targets = self.parse_scan_substring_targets(open_offset)?;
                        self.push_frame(
                            FrameKind::Group(GroupKind::ScanSubstring {
                                targets,
                                resolved: Vec::new(),
                            }),
                            open_offset,
                            None,
                        )?;
                        return Ok(());
                    }
                    _ => {}
                }

                // Backtracking control verb with `:arg` up to `)`.
                let arg = self.read_verb_arg(open_offset)?;
                if arg.len() > 255 {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        open_offset,
                        "verb argument exceeds 255 bytes",
                    ));
                }
                let kind = match name_str {
                    "MARK" => {
                        if arg.is_empty() {
                            return Err(CompileError::new(
                                ERR_SYNTAX,
                                open_offset,
                                "(*MARK) requires a non-empty name",
                            ));
                        }
                        VerbKind::Mark
                    }
                    "ACCEPT" => VerbKind::Accept,
                    "FAIL" | "F" => VerbKind::Fail,
                    "PRUNE" => VerbKind::Prune,
                    "SKIP" => VerbKind::Skip,
                    "THEN" => VerbKind::Then,
                    "COMMIT" => VerbKind::Commit,
                    _ => {
                        return Err(CompileError::new(
                            ERR_UNKNOWN_VERB,
                            open_offset,
                            format!("unrecognized verb (*{name_str}:...)"),
                        ));
                    }
                };
                let arg_opt = (!arg.is_empty()).then_some(arg);
                let id = self.arena.push(HirNode::Verb { kind, arg: arg_opt });
                self.push_item(id);
                Ok(())
            }
            Some(b')') => {
                self.pos += 1; // consume ')'
                let kind = match name_str {
                    "ACCEPT" => VerbKind::Accept,
                    "FAIL" | "F" => VerbKind::Fail,
                    "PRUNE" => VerbKind::Prune,
                    "SKIP" => VerbKind::Skip,
                    "THEN" => VerbKind::Then,
                    "COMMIT" => VerbKind::Commit,
                    _ => {
                        return Err(CompileError::new(
                            ERR_UNKNOWN_VERB,
                            open_offset,
                            format!("unrecognized verb (*{name_str})"),
                        ));
                    }
                };
                let id = self.arena.push(HirNode::Verb { kind, arg: None });
                self.push_item(id);
                Ok(())
            }
            _ => Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                open_offset,
                "unterminated (*...) verb",
            )),
        }
    }

    fn read_verb_arg(&mut self, open_offset: usize) -> Result<Vec<u8>, CompileError> {
        let start = self.pos;
        let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b')') else {
            return Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                open_offset,
                "unterminated (*VERB:arg)",
            ));
        };
        let arg = self.pattern[start..start + rel].to_vec();
        self.pos = start + rel + 1;
        Ok(arg)
    }

    fn parse_scan_substring_targets(
        &mut self,
        open_offset: usize,
    ) -> Result<Vec<ScanTarget>, CompileError> {
        if self.peek() != Some(b'(') {
            return Err(CompileError::new(
                ERR_SYNTAX,
                self.pos,
                "expected '(' group list after (*scan_substring:",
            ));
        }
        self.pos += 1; // consume '('
        let mut targets = Vec::new();
        loop {
            while self.peek().is_some_and(|c| c == b' ' || c == b'\t') {
                self.pos += 1;
            }
            let item_off = self.pos;
            match self.peek() {
                Some(b'<') => {
                    self.pos += 1;
                    let name = self.parse_group_name(b'>', item_off)?;
                    targets.push(ScanTarget::Named {
                        name,
                        offset: item_off,
                    });
                }
                Some(b'\'') => {
                    self.pos += 1;
                    let name = self.parse_group_name(b'\'', item_off)?;
                    targets.push(ScanTarget::Named {
                        name,
                        offset: item_off,
                    });
                }
                Some(b'+') => {
                    self.pos += 1;
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    let d = parse_positive_u32(
                        std::str::from_utf8(&self.pattern[start..self.pos]).expect("ascii"),
                        start,
                    )?;
                    if d == 0 {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            self.pos,
                            "a relative value of zero is not allowed",
                        ));
                    }
                    let g = self
                        .next_group
                        .checked_add(d)
                        .ok_or_else(|| CompileError::new(ERR_SYNTAX, item_off, "group overflow"))?;
                    targets.push(ScanTarget::Group {
                        group: g,
                        offset: item_off,
                    });
                }
                Some(b'-') => {
                    self.pos += 1;
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    let d = parse_positive_u32(
                        std::str::from_utf8(&self.pattern[start..self.pos]).expect("ascii"),
                        start,
                    )?;
                    if d == 0 || d > self.next_group {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            item_off,
                            "relative group out of range in scan_substring",
                        ));
                    }
                    targets.push(ScanTarget::Group {
                        group: self.next_group + 1 - d,
                        offset: item_off,
                    });
                }
                Some(b'0'..=b'9') => {
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    let g = parse_positive_u32(
                        std::str::from_utf8(&self.pattern[start..self.pos]).expect("ascii"),
                        start,
                    )?;
                    targets.push(ScanTarget::Group {
                        group: g,
                        offset: item_off,
                    });
                }
                _ => {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        item_off,
                        "invalid capture reference in (*scan_substring:(...))",
                    ));
                }
            }
            while self.peek().is_some_and(|c| c == b' ' || c == b'\t') {
                self.pos += 1;
            }
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b')') => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        open_offset,
                        "expected ',' or ')' in (*scan_substring:(...))",
                    ));
                }
            }
        }
        if targets.is_empty() {
            return Err(CompileError::new(
                ERR_SYNTAX,
                open_offset,
                "empty group list in (*scan_substring:())",
            ));
        }
        Ok(targets)
    }

    fn parse_extended_char_class(
        &mut self,
        open_offset: usize,
    ) -> Result<Vec<ExtClassAstOp>, CompileError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum OpTok {
            LParen,
            LBracket, // nested (?[ ... ])
            Not,
            And,
            Or,
            Sub,
            Xor,
        }
        fn prec(op: OpTok) -> u8 {
            match op {
                OpTok::Not => 3,
                OpTok::And => 2,
                OpTok::Or | OpTok::Sub | OpTok::Xor => 1,
                OpTok::LParen | OpTok::LBracket => 0,
            }
        }
        fn push_op(out: &mut Vec<ExtClassAstOp>, op: OpTok) {
            match op {
                OpTok::Not => out.push(ExtClassAstOp::Not),
                OpTok::And => out.push(ExtClassAstOp::And),
                OpTok::Or => out.push(ExtClassAstOp::Or),
                OpTok::Sub => out.push(ExtClassAstOp::Sub),
                OpTok::Xor => out.push(ExtClassAstOp::Xor),
                OpTok::LParen | OpTok::LBracket => {}
            }
        }

        let mut out: Vec<ExtClassAstOp> = Vec::new();
        let mut ops: Vec<OpTok> = vec![OpTok::LBracket];
        let mut expect_operand = true;

        while self.pos < self.pattern.len() {
            let b = self.pattern[self.pos];
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
                continue;
            }
            if b == b'\\' {
                if self.peek_at(1) == Some(b'E') {
                    self.pos += 2;
                    continue;
                }
                if self.pattern[self.pos..].starts_with(b"\\Q\\E") {
                    self.pos += 4;
                    continue;
                }
            }
            if b == b'#' && self.flags.extended {
                while self.pos < self.pattern.len() && self.pattern[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }

            if b == b']' && self.peek_at(1) == Some(b')') {
                if expect_operand {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        self.pos,
                        "expected operand before ]) in extended character class",
                    ));
                }
                self.pos += 2;
                let mut closed = false;
                while let Some(top) = ops.pop() {
                    if top == OpTok::LBracket {
                        closed = true;
                        break;
                    }
                    if top == OpTok::LParen {
                        return Err(CompileError::new(
                            ERR_MISSING_CLOSING_PAREN,
                            open_offset,
                            "unclosed '(' inside (?[...])",
                        ));
                    }
                    push_op(&mut out, top);
                }
                if !closed {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        open_offset,
                        "unmatched ]) in extended character class",
                    ));
                }
                if ops.is_empty() {
                    if out.is_empty() {
                        return Err(CompileError::new(
                            ERR_SYNTAX,
                            open_offset,
                            "empty extended character class (?[])",
                        ));
                    }
                    return Ok(out);
                }
                expect_operand = false;
                continue;
            }

            if expect_operand {
                match b {
                    b'!' => {
                        self.pos += 1;
                        ops.push(OpTok::Not);
                    }
                    b'(' => {
                        if self.peek_at(1) == Some(b'?') && self.peek_at(2) == Some(b'[') {
                            self.pos += 3;
                            ops.push(OpTok::LBracket);
                        } else {
                            self.pos += 1;
                            ops.push(OpTok::LParen);
                        }
                    }
                    b'[' => {
                        if let Some((posix_kind, posix_neg, next_pos)) =
                            try_parse_posix_class(self.pattern, self.pos)?
                        {
                            self.pos = next_pos;
                            out.push(ExtClassAstOp::Atom(CharClass {
                                negated: false,
                                caseless: self.flags.caseless,
                                ucp: self.flags.ucp,
                                utf: self.utf,
                                restrict: self.flags.caseless_restrict,
                                turkish: self.flags.turkish_casing,
                                items: vec![ClassItem::Posix {
                                    kind: posix_kind,
                                    negated: posix_neg,
                                }],
                            }));
                        } else {
                            let saved_ext_more = self.flags.extended_more;
                            self.flags.extended_more = true;
                            let cls_res = self.parse_char_class();
                            self.flags.extended_more = saved_ext_more;
                            let cls = cls_res?;
                            out.push(ExtClassAstOp::Atom(cls));
                        }
                        expect_operand = false;
                    }
                    b'\\' => {
                        let esc_offset = self.pos;
                        self.pos += 1;
                        let Some(eb) = self.peek() else {
                            return Err(CompileError::new(
                                ERR_END_BACKSLASH,
                                esc_offset,
                                "\\ at end of pattern",
                            ));
                        };
                        let item = match eb {
                            b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'h' | b'H' | b'v' | b'V' => {
                                self.pos += 1;
                                let (kind, neg) = shorthand_from_byte(eb);
                                ClassItem::Shorthand { kind, negated: neg }
                            }
                            b'p' | b'P' => {
                                let p_neg = eb == b'P';
                                self.pos += 1;
                                let (prop, caret_inv) = self.parse_unicode_property(esc_offset)?;
                                ClassItem::Property {
                                    prop,
                                    negated: p_neg ^ caret_inv,
                                }
                            }
                            _ => {
                                let cp = self.parse_char_escape(esc_offset, true)?;
                                ClassItem::Single(cp)
                            }
                        };
                        out.push(ExtClassAstOp::Atom(CharClass {
                            negated: false,
                            caseless: self.flags.caseless,
                            ucp: self.flags.ucp,
                            utf: self.utf,
                            restrict: self.flags.caseless_restrict,
                            turkish: self.flags.turkish_casing,
                            items: vec![item],
                        }));
                        expect_operand = false;
                    }
                    _ => {
                        return Err(CompileError::new(
                            ERR_SYNTAX,
                            self.pos,
                            "unexpected token in extended character class (?[...])",
                        ));
                    }
                }
            } else {
                match b {
                    b')' => {
                        self.pos += 1;
                        let mut matched = false;
                        while let Some(top) = ops.pop() {
                            if top == OpTok::LParen {
                                matched = true;
                                break;
                            }
                            if top == OpTok::LBracket {
                                return Err(CompileError::new(
                                    ERR_UNMATCHED_CLOSING_PAREN,
                                    self.pos - 1,
                                    "unmatched ')' inside (?[...])",
                                ));
                            }
                            push_op(&mut out, top);
                        }
                        if !matched {
                            return Err(CompileError::new(
                                ERR_UNMATCHED_CLOSING_PAREN,
                                self.pos - 1,
                                "unmatched ')' inside (?[...])",
                            ));
                        }
                    }
                    b'&' | b'+' | b'|' | b'-' | b'^' => {
                        let cur_op = match b {
                            b'&' => OpTok::And,
                            b'+' | b'|' => OpTok::Or,
                            b'-' => OpTok::Sub,
                            b'^' => OpTok::Xor,
                            _ => unreachable!(),
                        };
                        self.pos += 1;
                        while let Some(&top) = ops.last() {
                            if top == OpTok::LParen || top == OpTok::LBracket {
                                break;
                            }
                            if prec(top) >= prec(cur_op) {
                                push_op(&mut out, ops.pop().expect("non-empty"));
                            } else {
                                break;
                            }
                        }
                        ops.push(cur_op);
                        expect_operand = true;
                    }
                    _ => {
                        return Err(CompileError::new(
                            ERR_SYNTAX,
                            self.pos,
                            "expected operator or ]) in extended character class (?[...])",
                        ));
                    }
                }
            }
        }

        Err(CompileError::new(
            ERR_MISSING_CLOSING_PAREN,
            open_offset,
            "unterminated extended character class (?[...])",
        ))
    }

    fn parse_inline_flags(&mut self, open_offset: usize) -> Result<(), CompileError> {
        let saved = self.flags;
        let mut new_flags = self.flags;
        let mut setting = true;
        let mut saw_caret = false;

        if self.peek() == Some(b'^') {
            self.pos += 1;
            saw_caret = true;
            new_flags.caseless = false;
            new_flags.multiline = false;
            new_flags.no_auto_capture = false;
            new_flags.dotall = false;
            new_flags.extended = false;
            new_flags.extended_more = false;
            new_flags.caseless_restrict = false;
        }

        while let Some(b) = self.peek() {
            match b {
                b')' => {
                    self.pos += 1;
                    self.flags = new_flags;
                    return Ok(());
                }
                b':' => {
                    self.pos += 1;
                    // Push a NonCapture group whose `saved_flags` restores `saved` on close.
                    if self.frames.len() > PARENS_NEST_LIMIT {
                        return Err(CompileError::new(
                            ERR_PARENS_NEST_LIMIT,
                            open_offset,
                            "parentheses are too deeply nested (stack check)",
                        ));
                    }
                    self.frames.push(ParseFrame {
                        kind: FrameKind::Group(GroupKind::NonCapture),
                        open_offset,
                        saved_flags: saved,
                        alts: Vec::new(),
                        current: Vec::new(),
                        branch_reset: None,
                    });
                    self.flags = new_flags;
                    return Ok(());
                }
                b'-' => {
                    if saw_caret || !setting {
                        return Err(CompileError::new(
                            ERR_SYNTAX,
                            self.pos,
                            "unexpected '-' in inline option setting",
                        ));
                    }
                    setting = false;
                    self.pos += 1;
                }
                b'i' => {
                    new_flags.caseless = setting;
                    self.pos += 1;
                }
                b'J' => {
                    new_flags.dupnames = setting;
                    self.pos += 1;
                }
                b'm' => {
                    new_flags.multiline = setting;
                    self.pos += 1;
                }
                b'n' => {
                    new_flags.no_auto_capture = setting;
                    self.pos += 1;
                }
                b's' => {
                    new_flags.dotall = setting;
                    self.pos += 1;
                }
                b'U' => {
                    new_flags.ungreedy = setting;
                    self.pos += 1;
                }
                b'r' => {
                    new_flags.caseless_restrict = setting;
                    self.pos += 1;
                }
                b'x' => {
                    let mut x_count = 0usize;
                    while self.peek() == Some(b'x') {
                        self.pos += 1;
                        x_count += 1;
                    }
                    if setting {
                        new_flags.extended = true;
                        new_flags.extended_more = x_count >= 2;
                    } else {
                        new_flags.extended = false;
                        new_flags.extended_more = false;
                    }
                }
                _ => {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        self.pos,
                        "unrecognized option letter in (?...)",
                    ));
                }
            }
        }
        Err(CompileError::new(
            ERR_MISSING_CLOSING_PAREN,
            open_offset,
            "unterminated (?...) option setting",
        ))
    }

    fn parse_conditional_open(&mut self, open_offset: usize) -> Result<(), CompileError> {
        self.pos += 1; // consume inner '('

        // Check for assertion condition `(?(?=...)...)` / `(?(?!...)...)` / `(?(?*...)...)` /
        // `(?(?<=...)...)` / `(?(?<!...)...)` / `(?(?<*...)...)`.
        if self.peek() == Some(b'?') {
            let assert_offset = self.pos - 1;
            self.pos += 1;
            let assert_kind = match self.peek() {
                Some(b'=') => {
                    self.pos += 1;
                    GroupKind::Lookahead {
                        positive: true,
                        atomic: true,
                    }
                }
                Some(b'!') => {
                    self.pos += 1;
                    GroupKind::Lookahead {
                        positive: false,
                        atomic: true,
                    }
                }
                Some(b'*') => {
                    self.pos += 1;
                    GroupKind::Lookahead {
                        positive: true,
                        atomic: false,
                    }
                }
                Some(b'<') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'=') => {
                            self.pos += 1;
                            GroupKind::Lookbehind {
                                positive: true,
                                atomic: true,
                            }
                        }
                        Some(b'!') => {
                            self.pos += 1;
                            GroupKind::Lookbehind {
                                positive: false,
                                atomic: true,
                            }
                        }
                        Some(b'*') => {
                            self.pos += 1;
                            GroupKind::Lookbehind {
                                positive: true,
                                atomic: false,
                            }
                        }
                        _ => {
                            return Err(CompileError::new(
                                ERR_SYNTAX,
                                assert_offset,
                                "invalid assertion in conditional",
                            ));
                        }
                    }
                }
                _ => {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        assert_offset,
                        "invalid assertion in conditional",
                    ));
                }
            };
            self.push_frame(FrameKind::Conditional { cond: None }, open_offset, None)?;
            self.push_frame(
                FrameKind::CondAssertion { kind: assert_kind },
                assert_offset,
                None,
            )?;
            return Ok(());
        }

        // Verb-form assertion conditions: `(?(*pla:...)...)`, `(?(*plb:...)...)`, etc.
        if self.peek() == Some(b'*') {
            let assert_offset = self.pos - 1;
            self.pos += 1;
            let name_start = self.pos;
            while let Some(b) = self.peek() {
                if b.is_ascii_alphanumeric() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            let name = std::str::from_utf8(&self.pattern[name_start..self.pos]).unwrap_or("");
            if self.peek() != Some(b':') {
                return Err(CompileError::new(
                    ERR_SYNTAX,
                    assert_offset,
                    "invalid assertion in conditional",
                ));
            }
            self.pos += 1; // consume ':'
            let assert_kind = match name {
                "pla" | "positive_lookahead" => GroupKind::Lookahead {
                    positive: true,
                    atomic: true,
                },
                "nla" | "negative_lookahead" => GroupKind::Lookahead {
                    positive: false,
                    atomic: true,
                },
                "plb" | "positive_lookbehind" => GroupKind::Lookbehind {
                    positive: true,
                    atomic: true,
                },
                "nlb" | "negative_lookbehind" => GroupKind::Lookbehind {
                    positive: false,
                    atomic: true,
                },
                "napla" | "non_atomic_positive_lookahead" => GroupKind::Lookahead {
                    positive: true,
                    atomic: false,
                },
                "naplb" | "non_atomic_positive_lookbehind" => GroupKind::Lookbehind {
                    positive: true,
                    atomic: false,
                },
                _ => {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        assert_offset,
                        "invalid assertion in conditional",
                    ));
                }
            };
            self.push_frame(FrameKind::Conditional { cond: None }, open_offset, None)?;
            self.push_frame(
                FrameKind::CondAssertion { kind: assert_kind },
                assert_offset,
                None,
            )?;
            return Ok(());
        }

        // Read condition text up to ')'.
        let cond_start = self.pos;
        let Some(rel_end) = self.pattern[self.pos..].iter().position(|&c| c == b')') else {
            return Err(CompileError::new(
                ERR_MISSING_CLOSING_PAREN,
                open_offset,
                "unterminated conditional header",
            ));
        };
        let cond_bytes = &self.pattern[cond_start..cond_start + rel_end];
        self.pos = cond_start + rel_end + 1;

        let cond_str = std::str::from_utf8(cond_bytes)
            .map_err(|_| CompileError::new(ERR_SYNTAX, cond_start, "invalid conditional header"))?;

        if cond_str == "DEFINE" {
            self.push_frame(FrameKind::Group(GroupKind::Define), open_offset, None)?;
            return Ok(());
        }

        let cond = if cond_str == "R" {
            CondKind::InRecursion(0)
        } else if let Some(rest) = cond_str.strip_prefix("R&") {
            validate_name(rest, cond_start)?;
            CondKind::InRecursionNamed {
                name: rest.to_owned(),
                offset: cond_start,
            }
        } else if let Some(rest) = cond_str.strip_prefix('R')
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            let num = parse_positive_u32(rest, cond_start)?;
            CondKind::InRecursion(num)
        } else if let Some(rest) = cond_str.strip_prefix("VERSION") {
            CondKind::Always(parse_version_condition(rest, cond_start)?)
        } else if let Some(inner) = cond_str
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .or_else(|| {
                cond_str
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
        {
            validate_name(inner, cond_start)?;
            CondKind::NamedGroupSet {
                name: inner.to_owned(),
                offset: cond_start,
            }
        } else if let Some(rest) = cond_str.strip_prefix('+') {
            let delta = parse_positive_u32(rest, cond_start)?;
            if delta == 0 {
                return Err(CompileError::new(
                    ERR_NONEXISTENT_SUBPATTERN,
                    cond_start + 1 + rest.len(),
                    "a relative value of zero is not allowed",
                ));
            }
            let target = self
                .next_group
                .checked_add(delta)
                .ok_or_else(|| CompileError::new(ERR_SYNTAX, cond_start, "group overflow"))?;
            CondKind::GroupSet(target)
        } else if let Some(rest) = cond_str.strip_prefix('-') {
            let delta = parse_positive_u32(rest, cond_start)?;
            if delta == 0 || delta > self.next_group {
                return Err(CompileError::new(
                    ERR_NONEXISTENT_SUBPATTERN,
                    cond_start,
                    "relative group reference out of range",
                ));
            }
            CondKind::GroupSet(self.next_group + 1 - delta)
        } else if !cond_str.is_empty() && cond_str.bytes().all(|b| b.is_ascii_digit()) {
            let num = parse_positive_u32(cond_str, cond_start)?;
            if num == 0 {
                return Err(CompileError::new(
                    ERR_NONEXISTENT_SUBPATTERN,
                    cond_start,
                    "group 0 is not valid in conditional",
                ));
            }
            CondKind::GroupSet(num)
        } else {
            validate_name(cond_str, cond_start)?;
            CondKind::NamedGroupSet {
                name: cond_str.to_owned(),
                offset: cond_start,
            }
        };

        self.push_frame(
            FrameKind::Conditional { cond: Some(cond) },
            open_offset,
            None,
        )?;
        Ok(())
    }

    fn parse_group_name(&mut self, terminator: u8, offset: usize) -> Result<String, CompileError> {
        let start = self.pos;
        let Some(rel) = self.pattern[self.pos..]
            .iter()
            .position(|&c| c == terminator)
        else {
            return Err(CompileError::new(
                ERR_BAD_NAME,
                offset,
                "unterminated subpattern name",
            ));
        };
        let bytes = &self.pattern[start..start + rel];
        self.pos = start + rel + 1;
        let s = std::str::from_utf8(bytes)
            .map_err(|_| CompileError::new(ERR_BAD_NAME, start, "invalid UTF-8 in group name"))?;
        validate_name(s, start)?;
        Ok(s.to_owned())
    }

    fn parse_alternation(&mut self) -> Result<(), CompileError> {
        let alt_offset = self.pos;
        self.pos += 1;
        let frame = self.frames.last_mut().expect("frame present");
        if matches!(frame.kind, FrameKind::Group(GroupKind::Define)) {
            return Err(CompileError::new(
                ERR_COND_TOO_MANY_BRANCHES,
                alt_offset,
                "DEFINE group contains more than one branch",
            ));
        }
        if matches!(frame.kind, FrameKind::Conditional { .. }) && !frame.alts.is_empty() {
            return Err(CompileError::new(
                ERR_COND_TOO_MANY_BRANCHES,
                alt_offset,
                "conditional group contains more than two branches",
            ));
        }
        let seq = std::mem::take(&mut frame.current);
        frame.alts.push(seq);
        if let Some((base, ref mut max_so_far)) = frame.branch_reset {
            if self.next_group > *max_so_far {
                *max_so_far = self.next_group;
            }
            self.next_group = base;
        }
        Ok(())
    }

    fn parse_close_paren(&mut self) -> Result<(), CompileError> {
        let close_offset = self.pos;
        self.pos += 1;
        if self.frames.len() <= 1 {
            return Err(CompileError::new(
                ERR_UNMATCHED_CLOSING_PAREN,
                close_offset + 1,
                "unmatched closing parenthesis",
            ));
        }
        let frame = self.frames.pop().expect("frame present");
        self.flags = frame.saved_flags;
        if let Some((_, max_so_far)) = frame.branch_reset {
            if max_so_far > self.next_group {
                self.next_group = max_so_far;
            }
            if self.next_group > self.max_group {
                self.max_group = self.next_group;
            }
        }

        match frame.kind {
            FrameKind::Root => unreachable!(),
            FrameKind::Group(kind) => {
                let body = self.finish_branches(frame.alts, frame.current);
                let node_id = self.arena.push(HirNode::Group {
                    kind,
                    body,
                    lookbehind_bounds: None,
                });
                self.push_item(node_id);
            }
            FrameKind::CondAssertion { kind } => {
                let body = self.finish_branches(frame.alts, frame.current);
                let assert_id = self.arena.push(HirNode::Group {
                    kind,
                    body,
                    lookbehind_bounds: None,
                });
                let parent = self.frames.last_mut().expect("enclosing conditional frame");
                if let FrameKind::Conditional { cond } = &mut parent.kind {
                    *cond = Some(CondKind::Assertion(assert_id));
                } else {
                    unreachable!("CondAssertion must be inside Conditional");
                }
            }
            FrameKind::Conditional { cond } => {
                let cond = cond.ok_or_else(|| {
                    CompileError::new(ERR_SYNTAX, frame.open_offset, "missing conditional header")
                })?;
                let (yes_branch, no_branch) = if frame.alts.is_empty() {
                    (self.make_concat(frame.current), None)
                } else {
                    let mut alts = frame.alts;
                    let yes = self.make_concat(alts.remove(0));
                    let no = self.make_concat(frame.current);
                    (yes, Some(no))
                };
                let node_id = self.arena.push(HirNode::Conditional {
                    cond,
                    yes_branch,
                    no_branch,
                });
                self.push_item(node_id);
            }
        }
        Ok(())
    }

    fn parse_simple_quantifier(&mut self) -> Result<(), CompileError> {
        let q_offset = self.pos;
        let ch = self.pattern[self.pos];
        self.pos += 1;
        let (min, max) = match ch {
            b'*' => (0, None),
            b'+' => (1, None),
            b'?' => (0, Some(1)),
            _ => unreachable!(),
        };
        let mode = self.parse_quantifier_mode();
        self.apply_quantifier(min, max, mode, q_offset)
    }

    fn parse_brace_or_literal(&mut self) -> Result<(), CompileError> {
        let brace_offset = self.pos;
        if let Some((min, max, end_pos)) = try_parse_brace_quantifier(self.pattern, self.pos)? {
            if let Some(m) = max
                && min > m
            {
                return Err(CompileError::new(
                    ERR_BAD_QUANTIFIER,
                    brace_offset,
                    "numbers out of order in {} quantifier",
                ));
            }
            self.pos = end_pos;
            let mode = self.parse_quantifier_mode();
            self.apply_quantifier(min, max, mode, brace_offset)
        } else {
            self.pos += 1;
            let id = self.arena.push(HirNode::Char {
                cp: b'{' as u32,
                caseless: false,
                restrict: false,
                turkish: false,
            });
            self.push_item(id);
            Ok(())
        }
    }

    fn parse_quantifier_mode(&mut self) -> RepeatMode {
        self.skip_extended_trivia();
        match self.peek() {
            Some(b'?') => {
                self.pos += 1;
                if self.flags.ungreedy {
                    RepeatMode::Greedy
                } else {
                    RepeatMode::Lazy
                }
            }
            Some(b'+') => {
                self.pos += 1;
                RepeatMode::Possessive
            }
            _ => {
                if self.flags.ungreedy {
                    RepeatMode::Lazy
                } else {
                    RepeatMode::Greedy
                }
            }
        }
    }

    fn apply_quantifier(
        &mut self,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
        offset: usize,
    ) -> Result<(), CompileError> {
        let frame = self.frames.last_mut().expect("frame present");
        let Some(child) = frame.current.pop() else {
            return Err(CompileError::new(
                ERR_NOTHING_TO_REPEAT,
                offset,
                "quantifier does not follow a repeatable item",
            ));
        };
        if matches!(
            self.arena.get(child),
            HirNode::Anchor(_) | HirNode::KeepStart | HirNode::Repeat { .. } | HirNode::Verb { .. }
        ) {
            return Err(CompileError::new(
                ERR_NOTHING_TO_REPEAT,
                offset,
                "quantifier does not follow a repeatable item",
            ));
        }
        let rep_id = self.arena.push(HirNode::Repeat {
            child,
            min,
            max,
            mode,
        });
        self.push_item(rep_id);
        Ok(())
    }

    fn parse_escape_outside_class(&mut self) -> Result<(), CompileError> {
        let esc_offset = self.pos;
        self.pos += 1; // consume '\'
        let Some(b) = self.peek() else {
            return Err(CompileError::new(
                ERR_END_BACKSLASH,
                esc_offset,
                "\\ at end of pattern",
            ));
        };

        match b {
            b'Q' => {
                self.pos += 1;
                while self.pos < self.pattern.len() {
                    if self.pattern[self.pos..].starts_with(b"\\E") {
                        self.pos += 2;
                        break;
                    }
                    let cp = self.next_char().ok_or_else(|| {
                        CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 in \\Q")
                    })?;
                    let id = self.arena.push(HirNode::Char {
                        cp,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                }
            }
            b'E' => {
                // Stray \E outside \Q is silently ignored in PCRE2.
                self.pos += 1;
            }
            b'A' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::Anchor(AnchorKind::StartOfSubject));
                self.push_item(id);
            }
            b'z' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::Anchor(AnchorKind::EndOfSubject));
                self.push_item(id);
            }
            b'Z' => {
                self.pos += 1;
                let id = self
                    .arena
                    .push(HirNode::Anchor(AnchorKind::EndOfSubjectBeforeNewline));
                self.push_item(id);
            }
            b'G' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::Anchor(AnchorKind::StartOfMatch));
                self.push_item(id);
            }
            b'b' | b'B' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::Anchor(AnchorKind::WordBoundary {
                    negated: b == b'B',
                    ucp: self.flags.ucp,
                }));
                self.push_item(id);
            }
            b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'h' | b'H' | b'v' | b'V' => {
                self.pos += 1;
                let (kind, negated) = shorthand_from_byte(b);
                let id = self.arena.push(HirNode::Class(CharClass {
                    negated: false,
                    caseless: self.flags.caseless,
                    ucp: self.flags.ucp,
                    utf: self.utf,
                    restrict: self.flags.caseless_restrict,
                    turkish: self.flags.turkish_casing,
                    items: vec![ClassItem::Shorthand { kind, negated }],
                }));
                self.push_item(id);
            }
            b'p' | b'P' => {
                let negated = b == b'P';
                self.pos += 1;
                let (prop, caret_inv) = self.parse_unicode_property(esc_offset)?;
                let id = self.arena.push(HirNode::Class(CharClass {
                    negated: false,
                    caseless: self.flags.caseless,
                    ucp: self.flags.ucp,
                    utf: self.utf,
                    restrict: self.flags.caseless_restrict,
                    turkish: self.flags.turkish_casing,
                    items: vec![ClassItem::Property {
                        prop,
                        negated: negated ^ caret_inv,
                    }],
                }));
                self.push_item(id);
            }
            b'R' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::AnyNewline);
                self.push_item(id);
            }
            b'N' => {
                self.pos += 1;
                if self.peek() == Some(b'{') && !matches!(self.peek_at(1), Some(b'0'..=b'9' | b','))
                {
                    return Err(CompileError::new(
                        ERR_UNSUPPORTED_ESCAPE,
                        esc_offset,
                        "PCRE2 does not support \\F, \\L, \\l, \\N{name}, \\U, or \\u",
                    ));
                }
                let id = self.arena.push(HirNode::NotNewline);
                self.push_item(id);
            }
            b'C' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::AnyByte);
                self.push_item(id);
            }
            b'K' => {
                self.pos += 1;
                let in_lookaround = self.frames.iter().any(|f| {
                    matches!(
                        f.kind,
                        FrameKind::Group(
                            GroupKind::Lookahead { .. } | GroupKind::Lookbehind { .. }
                        ) | FrameKind::CondAssertion { .. }
                    )
                });
                if in_lookaround {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        self.pos,
                        "\\K is not allowed in lookarounds (but see PCRE2_EXTRA_ALLOW_LOOKAROUND_BSK)",
                    ));
                }
                let id = self.arena.push(HirNode::KeepStart);
                self.push_item(id);
            }
            b'X' => {
                self.pos += 1;
                let id = self.arena.push(HirNode::ExtGrapheme);
                self.push_item(id);
            }
            b'F' | b'L' | b'l' | b'U' | b'u' => {
                return Err(CompileError::new(
                    ERR_UNSUPPORTED_ESCAPE,
                    esc_offset,
                    "PCRE2 does not support \\F, \\L, \\l, \\N{name}, \\U, or \\u",
                ));
            }
            b'g' => {
                self.pos += 1;
                self.parse_g_backref(esc_offset)?;
            }
            b'k' => {
                self.pos += 1;
                self.parse_k_backref(esc_offset)?;
            }
            b'1'..=b'9' => {
                self.parse_decimal_escape(esc_offset)?;
            }
            _ => {
                let cp = self.parse_char_escape(esc_offset, false)?;
                let id = self.arena.push(HirNode::Char {
                    cp,
                    caseless: self.flags.caseless,
                    restrict: self.flags.caseless_restrict,
                    turkish: self.flags.turkish_casing,
                });
                self.push_item(id);
            }
        }
        Ok(())
    }

    fn parse_g_backref(&mut self, esc_offset: usize) -> Result<(), CompileError> {
        match self.peek() {
            Some(delim @ (b'<' | b'\'')) => {
                let term = if delim == b'<' { b'>' } else { b'\'' };
                self.pos += 1;
                let target = match self.peek() {
                    Some(b'+' | b'-' | b'0'..=b'9') => {
                        self.parse_numeric_subroutine_target(term, esc_offset)?
                    }
                    _ => {
                        let name = self.parse_group_name(term, esc_offset)?;
                        RecurseTarget::Named(name)
                    }
                };
                let id = self.arena.push(HirNode::Recurse {
                    target,
                    offset: esc_offset,
                });
                self.push_item(id);
            }
            Some(b'{') => {
                self.pos += 1;
                let start = self.pos;
                let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b'}') else {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        esc_offset,
                        "unterminated \\g{...}",
                    ));
                };
                let raw_inner =
                    std::str::from_utf8(&self.pattern[start..start + rel]).map_err(|_| {
                        CompileError::new(ERR_SYNTAX, start, "invalid UTF-8 in \\g{...}")
                    })?;
                self.pos = start + rel + 1;
                let inner = raw_inner.trim_matches(|c| matches!(c, ' ' | '\t'));
                if let Some(rest) = inner.strip_prefix('-') {
                    let delta = parse_positive_u32(rest, start)?;
                    if delta == 0 || delta > self.next_group {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            esc_offset,
                            "relative backreference out of range",
                        ));
                    }
                    let target = self.next_group + 1 - delta;
                    let id = self.arena.push(HirNode::BackrefNum {
                        group: target,
                        offset: esc_offset,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                } else if let Some(rest) = inner.strip_prefix('+') {
                    let delta = parse_positive_u32(rest, start)?;
                    if delta == 0 {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            esc_offset + 2,
                            "a relative value of zero is not allowed",
                        ));
                    }
                    let target = self.next_group.checked_add(delta).ok_or_else(|| {
                        CompileError::new(ERR_SYNTAX, esc_offset, "group overflow")
                    })?;
                    let id = self.arena.push(HirNode::BackrefNum {
                        group: target,
                        offset: esc_offset,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                } else if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                    let num = parse_positive_u32(inner, start)?;
                    if num == 0 {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            self.pos,
                            "reference to non-existent subpattern",
                        ));
                    }
                    let id = self.arena.push(HirNode::BackrefNum {
                        group: num,
                        offset: esc_offset,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                } else {
                    validate_name(inner, start)?;
                    let id = self.arena.push(HirNode::BackrefName {
                        name: inner.to_owned(),
                        offset: esc_offset,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                }
            }
            Some(b'-') | Some(b'0'..=b'9') => {
                let neg = if self.peek() == Some(b'-') {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                let start = self.pos;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
                let digits =
                    std::str::from_utf8(&self.pattern[start..self.pos]).expect("ascii digits");
                let num = parse_positive_u32(digits, start)?;
                let target = if neg {
                    if num == 0 || num > self.next_group {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            esc_offset,
                            "relative backreference out of range",
                        ));
                    }
                    self.next_group + 1 - num
                } else {
                    if num == 0 {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            self.pos,
                            "reference to non-existent subpattern",
                        ));
                    }
                    num
                };
                let id = self.arena.push(HirNode::BackrefNum {
                    group: target,
                    offset: esc_offset,
                    caseless: self.flags.caseless,
                    restrict: self.flags.caseless_restrict,
                    turkish: self.flags.turkish_casing,
                });
                self.push_item(id);
            }
            _ => {
                return Err(CompileError::new(
                    ERR_SYNTAX,
                    esc_offset,
                    "\\g is not followed by a braced, angle-bracketed, or quoted name/number or a plain number",
                ));
            }
        }
        Ok(())
    }

    fn parse_k_backref(&mut self, esc_offset: usize) -> Result<(), CompileError> {
        let term = match self.peek() {
            Some(b'<') => b'>',
            Some(b'\'') => b'\'',
            Some(b'{') => b'}',
            _ => {
                return Err(CompileError::new(
                    ERR_SYNTAX,
                    esc_offset,
                    "\\k is not followed by a braced, angle-bracketed, or quoted name",
                ));
            }
        };
        self.pos += 1;
        let name = if term == b'}' {
            let start = self.pos;
            let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b'}') else {
                return Err(CompileError::new(
                    ERR_BAD_NAME,
                    esc_offset,
                    "unterminated subpattern name",
                ));
            };
            let raw = std::str::from_utf8(&self.pattern[start..start + rel]).map_err(|_| {
                CompileError::new(ERR_BAD_NAME, start, "invalid UTF-8 in group name")
            })?;
            self.pos = start + rel + 1;
            let trimmed = raw.trim_matches(|c| matches!(c, ' ' | '\t'));
            validate_name(trimmed, start)?;
            trimmed.to_owned()
        } else {
            self.parse_group_name(term, esc_offset)?
        };
        let id = self.arena.push(HirNode::BackrefName {
            name,
            offset: esc_offset,
            caseless: self.flags.caseless,
            restrict: self.flags.caseless_restrict,
            turkish: self.flags.turkish_casing,
        });
        self.push_item(id);
        Ok(())
    }

    fn parse_decimal_escape(&mut self, esc_offset: usize) -> Result<(), CompileError> {
        let start = self.pos;
        let first = self.pattern[start];
        // Consume all consecutive ASCII digits to read the full decimal number.
        let mut end = start;
        let mut val: u32 = 0;
        while end < self.pattern.len() && self.pattern[end].is_ascii_digit() {
            val = val
                .saturating_mul(10)
                .saturating_add((self.pattern[end] - b'0') as u32);
            end += 1;
        }
        let digit_len = end - start;
        if digit_len == 1 {
            self.pos = end;
            let id = self.arena.push(HirNode::BackrefNum {
                group: val,
                offset: esc_offset,
                caseless: self.flags.caseless,
                restrict: self.flags.caseless_restrict,
                turkish: self.flags.turkish_casing,
            });
            self.push_item(id);
            return Ok(());
        }

        // Multi-digit escape `\10`..: in PCRE2, if `val <= total_captures`, it's a backreference;
        // otherwise if it starts with `1..7`, up to 3 octal digits are consumed as a byte.
        // We compute the octal interpretation when all consumed digits (up to 3) are octal,
        // and finalize after the full pattern's capture count is known.
        let octal_val = if (b'1'..=b'7').contains(&first) {
            let mut oct_end = start;
            let mut oct: u32 = 0;
            while oct_end < self.pattern.len()
                && oct_end - start < 3
                && (b'0'..=b'7').contains(&self.pattern[oct_end])
            {
                oct = (oct << 3) | ((self.pattern[oct_end] - b'0') as u32);
                oct_end += 1;
            }
            // If all digits belong to the octal sequence (e.g. `\101` or `\12`), we can defer cleanly.
            if oct_end == end {
                Some((oct & 0xFF) as u8)
            } else {
                // Extra non-octal or 4th digit follows: consume octal prefix if val > next_group
                // and unlikely backref, otherwise consume all digits as backref.
                if val > self.next_group && oct_end < end {
                    self.pos = oct_end;
                    let id = self.arena.push(HirNode::Char {
                        cp: oct & 0xFF,
                        caseless: self.flags.caseless,
                        restrict: self.flags.caseless_restrict,
                        turkish: self.flags.turkish_casing,
                    });
                    self.push_item(id);
                    return Ok(());
                }
                None
            }
        } else {
            None
        };

        self.pos = end;
        let placeholder = self.arena.push(HirNode::BackrefNum {
            group: val,
            offset: esc_offset,
            caseless: self.flags.caseless,
            restrict: self.flags.caseless_restrict,
            turkish: self.flags.turkish_casing,
        });
        self.pending_decimals.push(PendingDecimalEscape {
            node_id: placeholder,
            decimal_val: val,
            groups_so_far: self.max_group,
            octal_val,
            offset: esc_offset,
            caseless: self.flags.caseless,
            restrict: self.flags.caseless_restrict,
            turkish: self.flags.turkish_casing,
        });
        self.push_item(placeholder);
        Ok(())
    }

    fn parse_unicode_property(
        &mut self,
        esc_offset: usize,
    ) -> Result<(ucd::UnicodeProperty, bool), CompileError> {
        if self.peek() == Some(b'{') {
            self.pos += 1;
            let start = self.pos;
            let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b'}') else {
                return Err(CompileError::new(
                    ERR_UNKNOWN_PROPERTY,
                    esc_offset,
                    "missing } after \\p{ or \\P{",
                ));
            };
            let spec = std::str::from_utf8(&self.pattern[start..start + rel]).map_err(|_| {
                CompileError::new(
                    ERR_UNKNOWN_PROPERTY,
                    start,
                    "invalid UTF-8 in property name",
                )
            })?;
            self.pos = start + rel + 1;
            ucd::parse_property(spec).ok_or_else(|| {
                CompileError::new(
                    ERR_UNKNOWN_PROPERTY,
                    start,
                    format!("unknown property `{spec}` after \\P or \\p"),
                )
            })
        } else if let Some(ch) = self.peek() {
            if !ch.is_ascii_alphabetic() {
                return Err(CompileError::new(
                    ERR_UNKNOWN_PROPERTY,
                    self.pos + 1,
                    "malformed \\P or \\p sequence",
                ));
            }
            self.pos += 1;
            let buf = [ch];
            let s = std::str::from_utf8(&buf).expect("ascii");
            ucd::parse_property(s).ok_or_else(|| {
                CompileError::new(
                    ERR_UNKNOWN_PROPERTY,
                    esc_offset,
                    format!("unknown property `{s}` after \\P or \\p"),
                )
            })
        } else {
            Err(CompileError::new(
                ERR_UNKNOWN_PROPERTY,
                esc_offset,
                "\\p or \\P at end of pattern",
            ))
        }
    }

    fn parse_char_escape(
        &mut self,
        esc_offset: usize,
        in_class: bool,
    ) -> Result<u32, CompileError> {
        let Some(b) = self.peek() else {
            return Err(CompileError::new(
                ERR_END_BACKSLASH,
                esc_offset,
                "\\ at end of pattern",
            ));
        };
        match b {
            b'a' => {
                self.pos += 1;
                Ok(0x07)
            }
            b'b' if in_class => {
                self.pos += 1;
                Ok(0x08)
            }
            b'e' => {
                self.pos += 1;
                Ok(0x1B)
            }
            b'f' => {
                self.pos += 1;
                Ok(0x0C)
            }
            b'n' => {
                self.pos += 1;
                Ok(0x0A)
            }
            b'r' => {
                self.pos += 1;
                Ok(0x0D)
            }
            b't' => {
                self.pos += 1;
                Ok(0x09)
            }
            b'c' => {
                self.pos += 1;
                let Some(ctrl) = self.peek() else {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        esc_offset,
                        "\\c at end of pattern",
                    ));
                };
                if !(0x20..=0x7E).contains(&ctrl) {
                    return Err(CompileError::new(
                        ERR_SYNTAX,
                        self.pos,
                        "\\c must be followed by a printable ASCII character",
                    ));
                }
                self.pos += 1;
                Ok((ctrl.to_ascii_uppercase() ^ 0x40) as u32)
            }
            b'x' => {
                self.pos += 1;
                if self.peek() == Some(b'{') {
                    self.pos += 1;
                    let val = self.parse_braced_radix(16, esc_offset)?;
                    self.validate_escaped_cp(val, esc_offset)
                } else {
                    let mut val = 0u32;
                    for _ in 0..2 {
                        if let Some(d) = self.peek().and_then(hex_digit) {
                            val = (val << 4) | d;
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    Ok(val)
                }
            }
            b'o' => {
                self.pos += 1;
                if self.peek() != Some(b'{') {
                    return Err(CompileError::new(
                        ERR_BAD_HEX_OR_OCTAL,
                        esc_offset,
                        "missing opening brace after \\o",
                    ));
                }
                self.pos += 1;
                let val = self.parse_braced_radix(8, esc_offset)?;
                self.validate_escaped_cp(val, esc_offset)
            }
            b'0'..=b'7' => {
                let mut val = 0u32;
                for _ in 0..3 {
                    if let Some(d) = self.peek()
                        && (b'0'..=b'7').contains(&d)
                    {
                        val = (val << 3) | ((d - b'0') as u32);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(val & 0xFF)
            }
            _ => {
                // Any other escaped character is treated as itself.
                self.next_char().ok_or_else(|| {
                    CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 after \\")
                })
            }
        }
    }

    fn parse_braced_radix(&mut self, radix: u32, esc_offset: usize) -> Result<u32, CompileError> {
        let start = self.pos;
        let Some(rel) = self.pattern[self.pos..].iter().position(|&c| c == b'}') else {
            return Err(CompileError::new(
                ERR_BAD_HEX_OR_OCTAL,
                esc_offset,
                "missing closing } in character escape",
            ));
        };
        let s = std::str::from_utf8(&self.pattern[start..start + rel]).map_err(|_| {
            CompileError::new(ERR_BAD_HEX_OR_OCTAL, start, "invalid digits in escape")
        })?;
        self.pos = start + rel + 1;
        if s.is_empty() {
            return Err(CompileError::new(
                ERR_BAD_HEX_OR_OCTAL,
                start,
                "empty braced character escape",
            ));
        }
        u32::from_str_radix(s, radix).map_err(|_| {
            CompileError::new(
                ERR_BAD_HEX_OR_OCTAL,
                start,
                "invalid or out-of-range character escape",
            )
        })
    }

    fn validate_escaped_cp(&self, val: u32, offset: usize) -> Result<u32, CompileError> {
        if !self.utf {
            if val > 0xFF {
                return Err(CompileError::new(
                    ERR_BAD_HEX_OR_OCTAL,
                    offset,
                    "character value in \\x{...} or \\o{...} is too large for non-UTF mode",
                ));
            }
            return Ok(val);
        }
        if val > 0x10_FFFF || (0xD800..=0xDFFF).contains(&val) {
            return Err(CompileError::new(
                ERR_BAD_HEX_OR_OCTAL,
                offset,
                "character value in \\x{...} or \\o{...} is not a valid Unicode scalar value",
            ));
        }
        Ok(val)
    }

    fn parse_char_class(&mut self) -> Result<CharClass, CompileError> {
        let open_offset = self.pos;
        self.pos += 1; // consume '['
        if self.flags.extended_more {
            while matches!(self.peek(), Some(b' ' | b'\t')) {
                self.pos += 1;
            }
        }
        let negated = if self.peek() == Some(b'^') {
            self.pos += 1;
            true
        } else {
            false
        };

        let mut items: Vec<ClassItem> = Vec::new();
        let mut first_item = true;
        let mut in_quote = false;

        // Helper buffer: track the last single literal emitted so `-` can form a range,
        // and whether the previous atom was a shorthand/property/POSIX set (which cannot
        // start a range unless `-` is immediately before `]`).
        let mut pending_single: Option<u32> = None;
        let mut prev_was_set = false;

        while self.pos < self.pattern.len() {
            if in_quote {
                if self.pattern[self.pos..].starts_with(b"\\E") {
                    self.pos += 2;
                    in_quote = false;
                    continue;
                }
                let cp = self.next_char().ok_or_else(|| {
                    CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 in \\Q")
                })?;
                if let Some(prev) = pending_single.take() {
                    items.push(ClassItem::Single(prev));
                }
                pending_single = Some(cp);
                prev_was_set = false;
                first_item = false;
                continue;
            }

            let b = self.pattern[self.pos];

            // `\Q` / `\E` are zero-width quote toggles: they do not flush `pending_single`
            // or count as a character item (so `[a\E-c]` and `[\Qa\E-\Qz\E]` form ranges).
            if b == b'\\' {
                if self.peek_at(1) == Some(b'Q') {
                    self.pos += 2;
                    in_quote = true;
                    continue;
                }
                if self.peek_at(1) == Some(b'E') {
                    self.pos += 2;
                    continue;
                }
            }

            if self.flags.extended_more && matches!(b, b' ' | b'\t') {
                self.pos += 1;
                continue;
            }

            if b == b']' && !first_item {
                self.pos += 1;
                if let Some(prev) = pending_single.take() {
                    items.push(ClassItem::Single(prev));
                }
                return Ok(CharClass {
                    negated,
                    caseless: self.flags.caseless,
                    ucp: self.flags.ucp,
                    utf: self.utf,
                    restrict: self.flags.caseless_restrict,
                    turkish: self.flags.turkish_casing,
                    items,
                });
            }

            first_item = false;

            // Check for POSIX class `[:name:]` or `[:^name:]`.
            // Otherwise `[` is a literal character inside `[...]` (PCRE2 rule).
            if b == b'['
                && self.peek_at(1) == Some(b':')
                && let Some((posix, posix_neg, end_pos)) =
                    try_parse_posix_class(self.pattern, self.pos)?
            {
                if let Some(prev) = pending_single.take() {
                    items.push(ClassItem::Single(prev));
                }
                self.pos = end_pos;
                items.push(ClassItem::Posix {
                    kind: posix,
                    negated: posix_neg,
                });
                prev_was_set = true;
                continue;
            }

            // Check for range `prev - next` when `pending_single` or `prev_was_set` is active.
            if b == b'-' && (pending_single.is_some() || prev_was_set) {
                // Peek past `-` (skipping space/tab in extended_more, and empty \Q\E pairs).
                let dash_pos = self.pos;
                let mut look = self.pos + 1;
                loop {
                    if self.flags.extended_more {
                        while look < self.pattern.len()
                            && matches!(self.pattern[look], b' ' | b'\t')
                        {
                            look += 1;
                        }
                    }
                    if self.pattern[look..].starts_with(b"\\Q\\E") {
                        look += 4;
                        continue;
                    }
                    if self.pattern[look..].starts_with(b"\\E") {
                        look += 2;
                        continue;
                    }
                    break;
                }
                if look < self.pattern.len() && self.pattern[look] != b']' {
                    if prev_was_set {
                        return Err(CompileError::new(
                            ERR_RANGE_OUT_OF_ORDER,
                            dash_pos,
                            "invalid range in character class",
                        ));
                    }
                    self.pos = look;
                    // Check if the right-hand side of `-` is a single char or a class/escape.
                    if let Some(rhs_cp) = self.try_parse_class_single_atom(&mut in_quote)? {
                        let start_cp = pending_single.take().expect("checked");
                        if start_cp > rhs_cp {
                            return Err(CompileError::new(
                                ERR_RANGE_OUT_OF_ORDER,
                                dash_pos,
                                "range out of order in character class",
                            ));
                        }
                        items.push(ClassItem::Range(start_cp, rhs_cp));
                        prev_was_set = false;
                        continue;
                    } else {
                        return Err(CompileError::new(
                            ERR_RANGE_OUT_OF_ORDER,
                            dash_pos,
                            "invalid range in character class",
                        ));
                    }
                }
            }

            // Flush any pending single before parsing the next atom.
            if let Some(prev) = pending_single.take() {
                items.push(ClassItem::Single(prev));
            }
            prev_was_set = false;

            if b == b'\\' {
                let esc_offset = self.pos;
                self.pos += 1;
                let Some(eb) = self.peek() else {
                    return Err(CompileError::new(
                        ERR_END_BACKSLASH,
                        esc_offset,
                        "\\ at end of pattern",
                    ));
                };
                match eb {
                    b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'h' | b'H' | b'v' | b'V' => {
                        self.pos += 1;
                        let (kind, sh_neg) = shorthand_from_byte(eb);
                        items.push(ClassItem::Shorthand {
                            kind,
                            negated: sh_neg,
                        });
                        prev_was_set = true;
                    }
                    b'p' | b'P' => {
                        let p_neg = eb == b'P';
                        self.pos += 1;
                        let (prop, caret_inv) = self.parse_unicode_property(esc_offset)?;
                        items.push(ClassItem::Property {
                            prop,
                            negated: p_neg ^ caret_inv,
                        });
                        prev_was_set = true;
                    }
                    b'F' | b'L' | b'l' | b'U' | b'u' => {
                        return Err(CompileError::new(
                            ERR_UNSUPPORTED_ESCAPE,
                            esc_offset,
                            "PCRE2 does not support \\F, \\L, \\l, \\N{name}, \\U, or \\u",
                        ));
                    }
                    b'N' if self.peek_at(1) == Some(b'{') => {
                        return Err(CompileError::new(
                            ERR_UNSUPPORTED_ESCAPE,
                            esc_offset,
                            "PCRE2 does not support \\N{name}",
                        ));
                    }
                    _ => {
                        let cp = self.parse_char_escape(esc_offset, true)?;
                        pending_single = Some(cp);
                    }
                }
            } else {
                let cp = self.next_char().ok_or_else(|| {
                    CompileError::new(
                        ERR_INVALID_UTF,
                        self.pos,
                        "invalid UTF-8 in character class",
                    )
                })?;
                pending_single = Some(cp);
            }
        }

        Err(CompileError::new(
            ERR_MISSING_CLOSING_BRACKET,
            open_offset,
            "missing terminating ] for character class",
        ))
    }

    /// Parse the right-hand endpoint of a `a-b` range inside `[...]`.
    /// Returns `Ok(Some(cp))` if a single character was parsed, or `Ok(None)` if the next
    /// token is a multi-char shorthand/property/POSIX class (leaving `self.pos` unchanged).
    fn try_parse_class_single_atom(
        &mut self,
        in_quote: &mut bool,
    ) -> Result<Option<u32>, CompileError> {
        loop {
            if self.pattern[self.pos..].starts_with(b"\\E") {
                self.pos += 2;
                continue;
            }
            if self.pattern[self.pos..].starts_with(b"\\Q") {
                self.pos += 2;
                *in_quote = true;
                if self.pattern[self.pos..].starts_with(b"\\E") {
                    self.pos += 2;
                    *in_quote = false;
                    continue;
                }
                let cp = self.next_char().ok_or_else(|| {
                    CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 in \\Q")
                })?;
                return Ok(Some(cp));
            }
            break;
        }

        let b = self.pattern[self.pos];
        if b == b'['
            && self.peek_at(1) == Some(b':')
            && try_parse_posix_class(self.pattern, self.pos)?.is_some()
        {
            return Ok(None);
        }
        if b == b'\\' {
            let esc_offset = self.pos;
            let Some(eb) = self.peek_at(1) else {
                return Err(CompileError::new(
                    ERR_END_BACKSLASH,
                    esc_offset,
                    "\\ at end of pattern",
                ));
            };
            if matches!(
                eb,
                b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'h' | b'H' | b'v' | b'V' | b'p' | b'P'
            ) {
                return Ok(None);
            }
            self.pos += 1;
            let cp = self.parse_char_escape(esc_offset, true)?;
            return Ok(Some(cp));
        }
        let cp = self.next_char().ok_or_else(|| {
            CompileError::new(ERR_INVALID_UTF, self.pos, "invalid UTF-8 in range")
        })?;
        Ok(Some(cp))
    }

    fn resolve_references(&mut self) -> Result<(), CompileError> {
        let total = self.max_group;
        for pending in &self.pending_decimals {
            // In PCRE2, `\1`..`\9` are always backreferences (even forward), while `\10`+
            // is a backreference only if at least that many capturing groups have already
            // opened to its left; otherwise it is parsed as an octal escape.
            let is_backref = if pending.decimal_val < 10 {
                pending.decimal_val <= total
            } else {
                pending.decimal_val <= pending.groups_so_far
            };
            if is_backref {
                continue;
            }
            if let Some(oct) = pending.octal_val {
                self.arena.nodes[pending.node_id.0 as usize] = HirNode::Char {
                    cp: oct as u32,
                    caseless: pending.caseless,
                    restrict: pending.restrict,
                    turkish: pending.turkish,
                };
            } else if pending.decimal_val <= total {
                continue;
            } else {
                return Err(CompileError::new(
                    ERR_NONEXISTENT_SUBPATTERN,
                    pending.offset,
                    format!(
                        "reference to non-existent subpattern \\{}",
                        pending.decimal_val
                    ),
                ));
            }
        }

        for node in &self.arena.nodes {
            match node {
                HirNode::BackrefNum { group, offset, .. } => {
                    if *group == 0 || *group > total {
                        return Err(CompileError::new(
                            ERR_NONEXISTENT_SUBPATTERN,
                            *offset,
                            format!("reference to non-existent subpattern \\{group}"),
                        ));
                    }
                }
                HirNode::Conditional {
                    cond: CondKind::GroupSet(group),
                    ..
                } if *group == 0 || *group > total => {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        0,
                        format!("conditional reference to non-existent subpattern {group}"),
                    ));
                }
                HirNode::Conditional {
                    cond: CondKind::InRecursion(group),
                    ..
                } if *group > total => {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        0,
                        format!(
                            "conditional recursion check references non-existent group {group}"
                        ),
                    ));
                }
                HirNode::Recurse {
                    target: RecurseTarget::Group(group),
                    offset,
                } if *group == 0 || *group > total => {
                    return Err(CompileError::new(
                        ERR_NONEXISTENT_SUBPATTERN,
                        *offset,
                        format!("subroutine call to non-existent subpattern {group}"),
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn shorthand_from_byte(b: u8) -> (Shorthand, bool) {
    match b {
        b'd' => (Shorthand::Digit, false),
        b'D' => (Shorthand::Digit, true),
        b'w' => (Shorthand::Word, false),
        b'W' => (Shorthand::Word, true),
        b's' => (Shorthand::Space, false),
        b'S' => (Shorthand::Space, true),
        b'h' => (Shorthand::HorizSpace, false),
        b'H' => (Shorthand::HorizSpace, true),
        b'v' => (Shorthand::VertSpace, false),
        b'V' => (Shorthand::VertSpace, true),
        _ => unreachable!(),
    }
}

fn hex_digit(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}

fn validate_name(name: &str, offset: usize) -> Result<(), CompileError> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(CompileError::new(
            ERR_BAD_NAME,
            offset,
            "invalid subpattern name length",
        ));
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return Err(CompileError::new(
            ERR_BAD_NAME,
            offset,
            "subpattern name must start with a non-digit",
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(CompileError::new(
            ERR_BAD_NAME,
            offset,
            "invalid character in subpattern name",
        ));
    }
    Ok(())
}

fn parse_positive_u32(s: &str, offset: usize) -> Result<u32, CompileError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CompileError::new(ERR_SYNTAX, offset, "expected integer"));
    }
    s.parse::<u32>()
        .map_err(|_| CompileError::new(ERR_SYNTAX, offset, "integer out of range"))
}

/// Evaluate `(?(VERSION>=M.m)...)` or `(?(VERSION=M.m)...)` against PCRE2 10.47.
fn parse_version_condition(rest: &str, offset: usize) -> Result<bool, CompileError> {
    const CURRENT_MAJOR: u32 = 10;
    const CURRENT_MINOR: u32 = 47;

    let (ge, ver_str) = if let Some(s) = rest.strip_prefix(">=") {
        (true, s)
    } else if let Some(s) = rest.strip_prefix('=') {
        (false, s)
    } else {
        return Err(CompileError::new(
            ERR_SYNTAX,
            offset,
            "invalid VERSION condition (expected = or >=)",
        ));
    };

    let (maj_s, min_s) = match ver_str.split_once('.') {
        Some((a, b)) => (a, b),
        None => (ver_str, "0"),
    };
    let major = parse_positive_u32(maj_s, offset)?;
    let minor = parse_positive_u32(min_s, offset)?;
    if ge {
        Ok((CURRENT_MAJOR, CURRENT_MINOR) >= (major, minor))
    } else {
        Ok((CURRENT_MAJOR, CURRENT_MINOR) == (major, minor))
    }
}

/// Try to parse `{m}`, `{m,}`, `{,n}`, or `{m,n}` starting at `pattern[pos] == b'{'`.
/// Returns `Ok(Some((min, max, next_pos)))` on valid brace syntax, `Ok(None)` if `{`
/// should be literal, or `Err` if a valid brace quantifier exceeds [`MAX_REPEAT_COUNT`].
fn try_parse_brace_quantifier(
    pattern: &[u8],
    pos: usize,
) -> Result<Option<(u32, Option<u32>, usize)>, CompileError> {
    let parse_repeat_bound = |digits: &[u8], end_off: usize| -> Result<u32, CompileError> {
        let s = std::str::from_utf8(digits)
            .map_err(|_| CompileError::new(ERR_BAD_QUANTIFIER, end_off, "invalid quantifier"))?;
        match s.parse::<u32>() {
            Ok(v) if v <= MAX_REPEAT_COUNT => Ok(v),
            _ => Err(CompileError::new(
                ERR_BAD_QUANTIFIER,
                end_off,
                "number too big in {} quantifier",
            )),
        }
    };

    let mut i = pos + 1;
    while i < pattern.len() && matches!(pattern[i], b' ' | b'\t') {
        i += 1;
    }
    let min_start = i;
    while i < pattern.len() && pattern[i].is_ascii_digit() {
        i += 1;
    }
    let min_end = i;
    let min_digits = &pattern[min_start..min_end];
    while i < pattern.len() && matches!(pattern[i], b' ' | b'\t') {
        i += 1;
    }

    if i >= pattern.len() {
        return Ok(None);
    }

    if pattern[i] == b'}' {
        if min_digits.is_empty() {
            return Ok(None);
        }
        let m = parse_repeat_bound(min_digits, min_end)?;
        return Ok(Some((m, Some(m), i + 1)));
    }

    if pattern[i] != b',' {
        return Ok(None);
    }
    i += 1;
    while i < pattern.len() && matches!(pattern[i], b' ' | b'\t') {
        i += 1;
    }

    let max_start = i;
    while i < pattern.len() && pattern[i].is_ascii_digit() {
        i += 1;
    }
    let max_end = i;
    let max_digits = &pattern[max_start..max_end];
    while i < pattern.len() && matches!(pattern[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= pattern.len() || pattern[i] != b'}' {
        return Ok(None);
    }
    if min_digits.is_empty() && max_digits.is_empty() {
        return Ok(None);
    }

    let min = if min_digits.is_empty() {
        0
    } else {
        parse_repeat_bound(min_digits, min_end)?
    };
    let max = if max_digits.is_empty() {
        None
    } else {
        Some(parse_repeat_bound(max_digits, max_end)?)
    };
    Ok(Some((min, max, i + 1)))
}

/// Try to parse a POSIX character class `[:name:]` or `[:^name:]` at `pattern[pos]`.
/// Returns `Ok(Some((class, negated, end_pos)))`, `Ok(None)` if no closing `:]` is found
/// (meaning `[` is literal), or `Err` if `[:unknown:]` has valid syntax with an unknown name.
fn try_parse_posix_class(
    pattern: &[u8],
    pos: usize,
) -> Result<Option<(PosixClass, bool, usize)>, CompileError> {
    // Expect `[:` at `pos`.
    let mut i = pos + 2;
    let negated = if pattern.get(i) == Some(&b'^') {
        i += 1;
        true
    } else {
        false
    };
    let name_start = i;
    while i < pattern.len() && pattern[i].is_ascii_alphabetic() {
        i += 1;
    }
    if pattern.get(i) != Some(&b':') || pattern.get(i + 1) != Some(&b']') {
        return Ok(None);
    }
    let name = std::str::from_utf8(&pattern[name_start..i]).expect("ascii");
    let class = match name {
        "alnum" => PosixClass::Alnum,
        "alpha" => PosixClass::Alpha,
        "ascii" => PosixClass::Ascii,
        "blank" => PosixClass::Blank,
        "cntrl" => PosixClass::Cntrl,
        "digit" => PosixClass::Digit,
        "graph" => PosixClass::Graph,
        "lower" => PosixClass::Lower,
        "print" => PosixClass::Print,
        "punct" => PosixClass::Punct,
        "space" => PosixClass::Space,
        "upper" => PosixClass::Upper,
        "word" => PosixClass::Word,
        "xdigit" => PosixClass::Xdigit,
        _ => {
            return Err(CompileError::new(
                ERR_UNKNOWN_POSIX,
                pos,
                format!("unknown POSIX class name `:{name}:`"),
            ));
        }
    };
    Ok(Some((class, negated, i + 2)))
}

/// Iteratively compute `(min_chars, max_chars)` bounds for every node in `arena`,
/// validating all lookbehinds (fixed-length branches up to [`MAX_FIXLOOKBEHIND`],
/// variable-length lookbehinds capped at [`MAX_VARLOOKBEHIND`]) and returning
/// `(max_lookbehind, per_node_u16_bounds)` for compiler reuse.
fn validate_lookbehinds(
    arena: &mut HirArena,
    root: HirId,
) -> Result<(u32, Vec<crate::ast::CharBounds>), CompileError> {
    let n = arena.nodes.len();
    let mut order: Vec<HirId> = Vec::with_capacity(n);
    let mut stack: Vec<(HirId, bool)> = vec![(root, false)];
    let mut group_body: HashMap<u32, HirId> = HashMap::new();
    group_body.insert(0, root);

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
                    if let GroupKind::Capture(g) = *kind {
                        group_body.entry(g).or_insert(*body);
                    }
                    stack.push((*body, false));
                }
                HirNode::Repeat { child, .. } => {
                    stack.push((*child, false));
                }
                HirNode::Conditional {
                    cond,
                    yes_branch,
                    no_branch,
                } => {
                    if let CondKind::Assertion(a) = cond {
                        stack.push((*a, false));
                    }
                    stack.push((*yes_branch, false));
                    if let Some(nb) = no_branch {
                        stack.push((*nb, false));
                    }
                }
                _ => {}
            }
            continue;
        }
        order.push(id);
    }

    // Bounded fixed-point evaluation so non-recursive subroutine calls like
    // `(a)(?<=b(?1))` resolve their exact character bounds while recursive
    // calls remain unbounded (`None`).
    let mut bounds: Vec<Option<(u32, u32)>> = vec![None; n];
    for _ in 0..16 {
        let mut changed = false;
        for &id in &order {
            let idx = id.0 as usize;
            let computed: Option<(u32, u32)> = match arena.get(id) {
                HirNode::Empty | HirNode::Anchor(_) | HirNode::KeepStart | HirNode::Verb { .. } => {
                    Some((0, 0))
                }
                HirNode::Char { .. }
                | HirNode::Dot { .. }
                | HirNode::NotNewline
                | HirNode::AnyByte
                | HirNode::Class(_)
                | HirNode::ExtClass(_) => Some((1, 1)),
                HirNode::AnyNewline => Some((1, 2)),
                HirNode::ExtGrapheme
                | HirNode::BackrefNum { .. }
                | HirNode::BackrefName { .. }
                | HirNode::BackrefNameId { .. } => None,
                HirNode::Recurse { target, .. } => {
                    let g = match target {
                        RecurseTarget::Whole => 0,
                        RecurseTarget::Group(g) => *g,
                        RecurseTarget::Named(_) => u32::MAX,
                    };
                    group_body.get(&g).and_then(|&b| bounds[b.0 as usize])
                }
                HirNode::Concat(items) => {
                    let mut mn = 0u32;
                    let mut mx = 0u32;
                    let mut ok = true;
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
                        if let Some((cmn, cmx)) = bounds[c.0 as usize] {
                            mn = mn.saturating_add(cmn);
                            mx = mx.saturating_add(cmx);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok.then_some((mn, mx))
                }
                HirNode::Alt(items) => {
                    let mut mn = u32::MAX;
                    let mut mx = 0u32;
                    let mut ok = !items.is_empty();
                    for &c in items {
                        if let Some((cmn, cmx)) = bounds[c.0 as usize] {
                            mn = mn.min(cmn);
                            mx = mx.max(cmx);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok.then_some((mn, mx))
                }
                HirNode::Group { kind, body, .. } => match kind {
                    GroupKind::Lookahead { .. }
                    | GroupKind::Lookbehind { .. }
                    | GroupKind::Define
                    | GroupKind::ScanSubstring { .. } => Some((0, 0)),
                    GroupKind::Capture(_)
                    | GroupKind::NonCapture
                    | GroupKind::Atomic
                    | GroupKind::BranchReset
                    | GroupKind::ScriptRun { .. } => bounds[body.0 as usize],
                },
                HirNode::Repeat {
                    child, min, max, ..
                } => {
                    if let (Some(max_rep), Some((cmn, cmx))) = (*max, bounds[child.0 as usize]) {
                        Some((cmn.saturating_mul(*min), cmx.saturating_mul(max_rep)))
                    } else {
                        None
                    }
                }
                HirNode::Conditional {
                    yes_branch,
                    no_branch,
                    ..
                } => match (
                    bounds[yes_branch.0 as usize],
                    no_branch.map_or(Some((0, 0)), |nb| bounds[nb.0 as usize]),
                ) {
                    (Some((y0, y1)), Some((n0, n1))) => Some((y0.min(n0), y1.max(n1))),
                    _ => None,
                },
            };
            if bounds[idx] != computed {
                bounds[idx] = computed;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut max_lb = 0u32;
    for &id in &order {
        let idx = id.0 as usize;
        let body = match arena.get(id) {
            HirNode::Group {
                kind: GroupKind::Lookbehind { .. },
                body,
                ..
            } => *body,
            _ => continue,
        };
        let branches: Vec<HirId> = match arena.get(body) {
            HirNode::Alt(items) if !items.is_empty() => items.clone(),
            _ => vec![body],
        };
        let mut branch_bounds: Vec<(u32, u32)> = Vec::with_capacity(branches.len());
        let mut overall_min = u32::MAX;
        let mut overall_max = 0u32;
        for b_id in branches {
            let Some((mn, mx)) = bounds[b_id.0 as usize] else {
                return Err(CompileError::new(
                    ERR_LOOKBEHIND_UNBOUNDED,
                    0,
                    "lookbehind assertion is not fixed or bounded length",
                ));
            };
            overall_min = overall_min.min(mn);
            overall_max = overall_max.max(mx);
            branch_bounds.push((mn, mx));
        }
        let is_variable = branch_bounds.iter().any(|&(mn, mx)| mn != mx);
        if is_variable {
            if overall_max > MAX_VARLOOKBEHIND {
                return Err(CompileError::new(
                    ERR_LOOKBEHIND_TOO_LONG,
                    0,
                    "branch too long in variable-length lookbehind assertion",
                ));
            }
        } else if overall_max > MAX_FIXLOOKBEHIND {
            return Err(CompileError::new(
                ERR_LOOKBEHIND_TOO_LONG,
                0,
                "lookbehind assertion is too long",
            ));
        }
        max_lb = max_lb.max(overall_max);
        if let HirNode::Group {
            lookbehind_bounds, ..
        } = &mut arena.nodes[idx]
        {
            *lookbehind_bounds = Some((overall_min as u16, overall_max as u16));
        }
    }

    let char_bounds: Vec<Option<(u16, u16)>> = bounds
        .into_iter()
        .map(|opt| {
            opt.and_then(|(mn, mx)| (mx <= u16::MAX as u32).then_some((mn as u16, mx as u16)))
        })
        .collect();

    Ok((max_lb, char_bounds))
}
