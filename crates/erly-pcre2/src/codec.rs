//! Safe, bounds-checked, structurally validated binary IR codec (`ERLYRE01`).
//!
//! Serializes an immutable compiled [`Code`] via [`Code::to_bytes`] and
//! deserializes it via [`Code::from_bytes`], rejecting any truncated,
//! corrupted, out-of-bounds, or structurally invalid byte stream without
//! panicking or allocating unbounded memory.

use crate::ast::{AnchorKind, RepeatMode};
use crate::ir::{
    BitSet, Code, ExtClass, ExtClassOp, Insn, MAX_COMPILED_INSNS, StudyInfo, VerbOp, XClass,
};
use crate::options::{Bsr, CompileOptions, DecodeError, Newline};
use crate::ucd::UnicodeProperty;

const MAGIC: &[u8; 8] = b"ERLYRE01";

/// Hard structural cap on count fields to prevent memory bombs on untrusted inputs.
const MAX_SECTION_ELEMS: usize = MAX_COMPILED_INSNS;

impl Code {
    /// Serialize this compiled pattern into the `ERLYRE01` binary IR format.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer(Vec::with_capacity(self.byte_size()));
        w.write_bytes(MAGIC);

        // Header
        w.write_u32(self.options.bits());
        w.write_u8(encode_newline(self.newline));
        w.write_u8(encode_bsr(self.bsr));
        let bool_flags = u8::from(self.default_notempty)
            | (u8::from(self.default_notempty_atstart) << 1)
            | (u8::from(self.has_cr_or_lf) << 2);
        w.write_u8(bool_flags);
        w.write_u32(self.capture_count);
        w.write_u32(self.progress_slot_count);
        w.write_u32(self.counter_slot_count);
        w.write_u32(self.max_lookbehind);
        w.write_opt_u32(self.limit_match);
        w.write_opt_u32(self.limit_depth);
        w.write_opt_u32(self.limit_heap);

        // StudyInfo
        let study_flags = u8::from(self.study.anchored)
            | (u8::from(self.study.startline) << 1)
            | (u8::from(self.study.start_bitmap.is_some()) << 2)
            | (u8::from(self.study.first_byte.is_some()) << 3)
            | (u8::from(self.study.dotstar_startline) << 4)
            | (u8::from(self.study.req_byte.is_some()) << 5);
        w.write_u8(study_flags);
        if let Some(bm) = self.study.start_bitmap {
            w.write_bitset(bm);
        }
        if let Some(fb) = self.study.first_byte {
            w.write_u8(fb);
        }
        if let Some(rb) = self.study.req_byte {
            w.write_u8(rb);
        }
        w.write_u32(self.study.min_len_bytes as u32);

        // Literals
        w.write_u32(self.literals.len() as u32);
        w.write_bytes(&self.literals);

        // Bitsets
        w.write_u32(self.bitsets.len() as u32);
        for &bs in &self.bitsets {
            w.write_bitset(bs);
        }

        // XClasses
        w.write_u32(self.xclasses.len() as u32);
        for xc in &self.xclasses {
            let xf = u8::from(xc.negated)
                | (u8::from(xc.caseless) << 1)
                | (u8::from(xc.restrict) << 2)
                | (u8::from(xc.turkish) << 3)
                | (u8::from(xc.utf) << 4);
            w.write_u8(xf);
            w.write_bitset(xc.low_bitmap);
            w.write_u32(xc.ranges.len() as u32);
            for &(lo, hi) in &xc.ranges {
                w.write_u32(lo);
                w.write_u32(hi);
            }
            w.write_u32(xc.props.len() as u32);
            for &(prop, neg) in &xc.props {
                encode_uprop(&mut w, prop);
                w.write_u8(u8::from(neg));
            }
        }

        // ExtClasses
        w.write_u32(self.ext_classes.len() as u32);
        for ec in &self.ext_classes {
            w.write_u32(ec.ops.len() as u32);
            for &op in &ec.ops {
                match op {
                    ExtClassOp::AtomXClass(idx) => {
                        w.write_u8(0);
                        w.write_u32(idx);
                    }
                    ExtClassOp::Not => w.write_u8(1),
                    ExtClassOp::And => w.write_u8(2),
                    ExtClassOp::Or => w.write_u8(3),
                    ExtClassOp::Sub => w.write_u8(4),
                    ExtClassOp::Xor => w.write_u8(5),
                }
            }
        }

        // Marks
        w.write_u32(self.marks.len() as u32);
        for m in &self.marks {
            w.write_u32(m.len() as u32);
            w.write_bytes(m);
        }

        // Names
        w.write_u32(self.names.len() as u32);
        for (name, num) in &self.names {
            w.write_u32(name.len() as u32);
            w.write_bytes(name.as_bytes());
            w.write_u32(*num);
        }

        // Named groups
        w.write_u32(self.named_groups.len() as u32);
        for groups in &self.named_groups {
            w.write_u32(groups.len() as u32);
            for &g in groups {
                w.write_u32(g);
            }
        }

        // Group entry PCs
        w.write_u32(self.group_entry_pcs.len() as u32);
        for &pc in &self.group_entry_pcs {
            w.write_u32(pc);
        }

        // Scan lists
        w.write_u32(self.scan_lists.len() as u32);
        for list in &self.scan_lists {
            w.write_u32(list.len() as u32);
            for &g in list {
                w.write_u32(g);
            }
        }

        // Instructions
        w.write_u32(self.insns.len() as u32);
        for &insn in &self.insns {
            encode_insn(&mut w, insn);
        }

        w.0
    }

    /// Deserialize and structurally validate a [`Code`] from `ERLYRE01` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the magic header, version, tags, lengths, or
    /// any instruction target or table index is invalid or out of bounds.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(bytes);
        let magic = r.read_bytes(8)?;
        if magic != MAGIC {
            return Err(DecodeError::new("bad magic header (expected ERLYRE01)"));
        }

        let raw_opts = r.read_u32()?;
        let options = CompileOptions::from_bits_truncate(raw_opts);
        if options.bits() != raw_opts {
            return Err(DecodeError::new("unknown compile option bits"));
        }
        let newline = decode_newline(r.read_u8()?)?;
        let bsr = decode_bsr(r.read_u8()?)?;
        let bool_flags = r.read_u8()?;
        if (bool_flags & !0b111) != 0 {
            return Err(DecodeError::new("unknown header bool flags"));
        }
        let default_notempty = (bool_flags & 1) != 0;
        let default_notempty_atstart = (bool_flags & 2) != 0;
        let has_cr_or_lf = (bool_flags & 4) != 0;

        let capture_count = r.read_u32()?;
        let progress_slot_count = r.read_u32()?;
        let counter_slot_count = r.read_u32()?;
        let max_lookbehind = r.read_u32()?;
        let limit_match = r.read_opt_u32()?;
        let limit_depth = r.read_opt_u32()?;
        let limit_heap = r.read_opt_u32()?;

        // StudyInfo
        let study_flags = r.read_u8()?;
        if (study_flags & !0b11_1111) != 0 {
            return Err(DecodeError::new("unknown study flags"));
        }
        let anchored = (study_flags & 1) != 0;
        let startline = (study_flags & 2) != 0;
        let start_bitmap = if (study_flags & 4) != 0 {
            Some(r.read_bitset()?)
        } else {
            None
        };
        let first_byte = if (study_flags & 8) != 0 {
            Some(r.read_u8()?)
        } else {
            None
        };
        let dotstar_startline = (study_flags & 16) != 0;
        let req_byte = if (study_flags & 32) != 0 {
            Some(r.read_u8()?)
        } else {
            None
        };
        let min_len_bytes = r.read_u32()? as usize;
        let study = StudyInfo {
            anchored,
            startline,
            dotstar_startline,
            start_bitmap,
            first_byte,
            req_byte,
            min_len_bytes,
        };

        // Literals
        let lit_len = r.read_count(1)?;
        let literals = r.read_bytes(lit_len)?.to_vec();

        // Bitsets
        let bs_len = r.read_count(32)?;
        let mut bitsets = Vec::with_capacity(bs_len);
        for _ in 0..bs_len {
            bitsets.push(r.read_bitset()?);
        }

        // XClasses
        let xc_len = r.read_count(41)?;
        let mut xclasses = Vec::with_capacity(xc_len);
        for _ in 0..xc_len {
            let xf = r.read_u8()?;
            if (xf & !0b1_1111) != 0 {
                return Err(DecodeError::new("unknown XClass flags"));
            }
            let low_bitmap = r.read_bitset()?;
            let r_len = r.read_count(8)?;
            let mut ranges = Vec::with_capacity(r_len);
            for _ in 0..r_len {
                let lo = r.read_u32()?;
                let hi = r.read_u32()?;
                if lo > hi || hi > 0x10_FFFF {
                    return Err(DecodeError::new("invalid XClass codepoint range"));
                }
                ranges.push((lo, hi));
            }
            let p_len = r.read_count(2)?;
            let mut props = Vec::with_capacity(p_len);
            for _ in 0..p_len {
                let prop = decode_uprop(&mut r)?;
                let neg = r.read_bool()?;
                props.push((prop, neg));
            }
            xclasses.push(XClass {
                negated: (xf & 1) != 0,
                caseless: (xf & 2) != 0,
                restrict: (xf & 4) != 0,
                turkish: (xf & 8) != 0,
                utf: (xf & 16) != 0,
                low_bitmap,
                ranges,
                props,
            });
        }

        // ExtClasses
        let ec_len = r.read_count(4)?;
        let mut ext_classes = Vec::with_capacity(ec_len);
        for _ in 0..ec_len {
            let op_len = r.read_count(1)?;
            if op_len == 0 {
                return Err(DecodeError::new("empty ExtClass ops"));
            }
            let mut ops = Vec::with_capacity(op_len);
            let mut stack_depth: usize = 0;
            for _ in 0..op_len {
                let op = match r.read_u8()? {
                    0 => {
                        let idx = r.read_u32()?;
                        if (idx as usize) >= xclasses.len() {
                            return Err(DecodeError::new("ExtClass XClass index out of bounds"));
                        }
                        stack_depth += 1;
                        ExtClassOp::AtomXClass(idx)
                    }
                    1 => {
                        if stack_depth < 1 {
                            return Err(DecodeError::new("ExtClass Not stack underflow"));
                        }
                        ExtClassOp::Not
                    }
                    tag @ 2..=5 => {
                        if stack_depth < 2 {
                            return Err(DecodeError::new("ExtClass binary op stack underflow"));
                        }
                        stack_depth -= 1;
                        match tag {
                            2 => ExtClassOp::And,
                            3 => ExtClassOp::Or,
                            4 => ExtClassOp::Sub,
                            5 => ExtClassOp::Xor,
                            _ => unreachable!(),
                        }
                    }
                    _ => return Err(DecodeError::new("unknown ExtClassOp tag")),
                };
                ops.push(op);
            }
            if stack_depth != 1 {
                return Err(DecodeError::new("malformed ExtClass RPN stack depth"));
            }
            ext_classes.push(ExtClass { ops });
        }

        // Marks
        let marks_len = r.read_count(4)?;
        let mut marks = Vec::with_capacity(marks_len);
        for _ in 0..marks_len {
            let mlen = r.read_count(1)?;
            marks.push(r.read_bytes(mlen)?.to_vec());
        }

        // Names
        let names_len = r.read_count(8)?;
        let mut names = Vec::with_capacity(names_len);
        for _ in 0..names_len {
            let slen = r.read_count(1)?;
            let s = std::str::from_utf8(r.read_bytes(slen)?)
                .map_err(|_| DecodeError::new("invalid UTF-8 in group name"))?
                .to_owned();
            let num = r.read_u32()?;
            if num == 0 || num > capture_count {
                return Err(DecodeError::new("name table group number out of bounds"));
            }
            names.push((s, num));
        }

        // Named groups
        let ng_len = r.read_count(4)?;
        let mut named_groups = Vec::with_capacity(ng_len);
        for _ in 0..ng_len {
            let glen = r.read_count(4)?;
            let mut groups = Vec::with_capacity(glen);
            for _ in 0..glen {
                let g = r.read_u32()?;
                if g == 0 || g > capture_count {
                    return Err(DecodeError::new("named_groups entry out of bounds"));
                }
                groups.push(g);
            }
            named_groups.push(groups);
        }

        // Group entry PCs
        let ge_len = r.read_count(4)?;
        if ge_len != (capture_count as usize).saturating_add(1) {
            return Err(DecodeError::new(
                "group_entry_pcs length mismatch with capture_count",
            ));
        }
        let mut group_entry_pcs = Vec::with_capacity(ge_len);
        for _ in 0..ge_len {
            group_entry_pcs.push(r.read_u32()?);
        }

        // Scan lists
        let sl_len = r.read_count(4)?;
        let mut scan_lists = Vec::with_capacity(sl_len);
        for _ in 0..sl_len {
            let llen = r.read_count(4)?;
            let mut list = Vec::with_capacity(llen);
            for _ in 0..llen {
                let g = r.read_u32()?;
                if g == 0 || g > capture_count {
                    return Err(DecodeError::new("scan_lists group number out of bounds"));
                }
                list.push(g);
            }
            scan_lists.push(list);
        }

        // Instructions
        let insn_len = r.read_count(1)?;
        if insn_len == 0 {
            return Err(DecodeError::new("empty instruction stream"));
        }
        let mut insns = Vec::with_capacity(insn_len);
        for _ in 0..insn_len {
            insns.push(decode_insn(&mut r)?);
        }

        if !r.is_empty() {
            return Err(DecodeError::new("trailing bytes after ERLYRE01 payload"));
        }

        // Structural validation of all PCs and table indices.
        for &pc in &group_entry_pcs {
            if (pc as usize) >= insns.len() {
                return Err(DecodeError::new("group_entry_pcs target out of bounds"));
            }
        }
        if (progress_slot_count as usize) > MAX_SECTION_ELEMS
            || (counter_slot_count as usize) > MAX_SECTION_ELEMS
        {
            return Err(DecodeError::new("slot count exceeds safety limit"));
        }

        let num_insns = insns.len() as u32;
        let check_pc = |pc: u32| -> Result<(), DecodeError> {
            if pc < num_insns {
                Ok(())
            } else {
                Err(DecodeError::new("instruction jump target out of bounds"))
            }
        };

        for (i, &insn) in insns.iter().enumerate() {
            let is_last = i + 1 == insns.len();
            let needs_fallthrough = !matches!(
                insn,
                Insn::Match
                    | Insn::Jump(_)
                    | Insn::Split { .. }
                    | Insn::AltSplit { .. }
                    | Insn::CondGroup { .. }
                    | Insn::CondNamed { .. }
                    | Insn::CondInRecursion { .. }
                    | Insn::CondInRecursionNamed { .. }
                    | Insn::CounterOptSplit { .. }
            );
            if is_last && needs_fallthrough {
                return Err(DecodeError::new(
                    "final instruction can fall through past end of bytecode",
                ));
            }
            match insn {
                Insn::Match
                | Insn::Dot { .. }
                | Insn::NotNewline
                | Insn::AnyByte
                | Insn::AnyNewline
                | Insn::ExtGrapheme
                | Insn::Anchor(_)
                | Insn::KeepStart
                | Insn::AtomicStart
                | Insn::AtomicEnd
                | Insn::AltEnd
                | Insn::LookaroundEnd
                | Insn::ScanSubEnd => {}
                Insn::StepBack {
                    min_chars,
                    max_chars,
                } => {
                    if min_chars > max_chars {
                        return Err(DecodeError::new("StepBack min_chars > max_chars"));
                    }
                }
                Insn::Jump(t) => check_pc(t)?,
                Insn::Split { first, second } | Insn::AltSplit { first, second } => {
                    check_pc(first)?;
                    check_pc(second)?;
                }
                Insn::LiteralBytes { offset, len } => {
                    let end = (offset as usize)
                        .checked_add(len as usize)
                        .ok_or_else(|| DecodeError::new("LiteralBytes overflow"))?;
                    if end > literals.len() {
                        return Err(DecodeError::new("LiteralBytes range out of bounds"));
                    }
                }
                Insn::LiteralChar { cp, .. } => {
                    if cp > 0x10_FFFF {
                        return Err(DecodeError::new("LiteralChar codepoint out of bounds"));
                    }
                }
                Insn::Bitset { idx } => {
                    if (idx as usize) >= bitsets.len() {
                        return Err(DecodeError::new("Bitset index out of bounds"));
                    }
                }
                Insn::XClass { idx } => {
                    if (idx as usize) >= xclasses.len() {
                        return Err(DecodeError::new("XClass index out of bounds"));
                    }
                }
                Insn::ExtClass { idx } => {
                    if (idx as usize) >= ext_classes.len() {
                        return Err(DecodeError::new("ExtClass index out of bounds"));
                    }
                }
                Insn::SaveStart(g)
                | Insn::SaveEnd(g)
                | Insn::GroupReturn(g)
                | Insn::Backref { group: g, .. } => {
                    if g == 0 || g > capture_count {
                        return Err(DecodeError::new("capture group index out of bounds"));
                    }
                }
                Insn::Call { group } => {
                    if group > capture_count {
                        return Err(DecodeError::new("Call group index out of bounds"));
                    }
                }
                Insn::BackrefNamed { name_id, .. } => {
                    if (name_id as usize) >= named_groups.len() {
                        return Err(DecodeError::new("BackrefNamed name_id out of bounds"));
                    }
                }
                Insn::LookaroundStart { after, .. } => check_pc(after)?,
                Insn::CondGroup {
                    group,
                    yes_pc,
                    no_pc,
                } => {
                    if group == 0 || group > capture_count {
                        return Err(DecodeError::new("CondGroup group out of bounds"));
                    }
                    check_pc(yes_pc)?;
                    check_pc(no_pc)?;
                }
                Insn::CondNamed {
                    name_id,
                    yes_pc,
                    no_pc,
                }
                | Insn::CondInRecursionNamed {
                    name_id,
                    yes_pc,
                    no_pc,
                } => {
                    if (name_id as usize) >= named_groups.len() {
                        return Err(DecodeError::new("conditional name_id out of bounds"));
                    }
                    check_pc(yes_pc)?;
                    check_pc(no_pc)?;
                }
                Insn::CondInRecursion {
                    group,
                    yes_pc,
                    no_pc,
                } => {
                    if group > capture_count {
                        return Err(DecodeError::new("CondInRecursion group out of bounds"));
                    }
                    check_pc(yes_pc)?;
                    check_pc(no_pc)?;
                }
                Insn::CondAssertStart { yes_pc, no_pc, .. } => {
                    check_pc(yes_pc)?;
                    check_pc(no_pc)?;
                }
                Insn::Verb { op, mark } => {
                    if let Some(mid) = mark
                        && (mid as usize) >= marks.len()
                    {
                        return Err(DecodeError::new("Verb mark_id out of bounds"));
                    }
                    if let VerbOp::Mark(mid) | VerbOp::SkipMark(mid) = op
                        && (mid as usize) >= marks.len()
                    {
                        return Err(DecodeError::new("VerbOp mark_id out of bounds"));
                    }
                }
                Insn::CheckScriptRun { start_slot } | Insn::SaveProgress { slot: start_slot } => {
                    if start_slot >= progress_slot_count {
                        return Err(DecodeError::new("progress slot out of bounds"));
                    }
                }
                Insn::CheckProgressOrExit { slot, exit_pc } => {
                    if slot >= progress_slot_count {
                        return Err(DecodeError::new("progress slot out of bounds"));
                    }
                    check_pc(exit_pc)?;
                }
                Insn::ScanSubStart { list_id, after } => {
                    if (list_id as usize) >= scan_lists.len() {
                        return Err(DecodeError::new("ScanSubStart list_id out of bounds"));
                    }
                    check_pc(after)?;
                }
                Insn::CounterInit { slot } => {
                    if slot >= counter_slot_count {
                        return Err(DecodeError::new("counter slot out of bounds"));
                    }
                }
                Insn::CounterLoopTail {
                    slot,
                    min,
                    max,
                    body_pc,
                    progress_slot,
                    ..
                } => {
                    if slot >= counter_slot_count {
                        return Err(DecodeError::new("counter slot out of bounds"));
                    }
                    if min == 0 {
                        return Err(DecodeError::new("CounterLoopTail min must be >= 1"));
                    }
                    if let Some(m) = max
                        && min > m
                    {
                        return Err(DecodeError::new("CounterLoopTail min > max"));
                    }
                    if let Some(ps) = progress_slot
                        && ps >= progress_slot_count
                    {
                        return Err(DecodeError::new(
                            "CounterLoopTail progress slot out of bounds",
                        ));
                    }
                    check_pc(body_pc)?;
                }
                Insn::CounterOptSplit {
                    slot,
                    body_pc,
                    after_pc,
                    ..
                } => {
                    if slot >= counter_slot_count {
                        return Err(DecodeError::new("counter slot out of bounds"));
                    }
                    check_pc(body_pc)?;
                    check_pc(after_pc)?;
                }
                Insn::RepeatByte { min, max, .. } => {
                    if let Some(m) = max
                        && min > m
                    {
                        return Err(DecodeError::new("RepeatByte min > max"));
                    }
                }
                Insn::RepeatBitset { idx, min, max, .. } => {
                    if (idx as usize) >= bitsets.len() {
                        return Err(DecodeError::new("RepeatBitset index out of bounds"));
                    }
                    if let Some(m) = max
                        && min > m
                    {
                        return Err(DecodeError::new("RepeatBitset min > max"));
                    }
                }
                Insn::RepeatBackRef {
                    group,
                    min,
                    max,
                    mode,
                } => {
                    if group == 0 || group > capture_count {
                        return Err(DecodeError::new("RepeatBackRef group out of bounds"));
                    }
                    if mode == RepeatMode::Lazy {
                        return Err(DecodeError::new("RepeatBackRef does not support Lazy mode"));
                    }
                    if let Some(m) = max
                        && min > m
                    {
                        return Err(DecodeError::new("RepeatBackRef min > max"));
                    }
                }
            }
        }

        Ok(Self {
            insns,
            literals,
            bitsets,
            xclasses,
            ext_classes,
            marks,
            group_entry_pcs,
            scan_lists,
            capture_count,
            progress_slot_count,
            counter_slot_count,
            options,
            newline,
            bsr,
            default_notempty,
            default_notempty_atstart,
            has_cr_or_lf,
            limit_match,
            limit_depth,
            limit_heap,
            names,
            named_groups,
            max_lookbehind,
            study,
        })
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn write_u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn write_u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn write_u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn write_u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn write_bytes(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }
    fn write_opt_u32(&mut self, opt: Option<u32>) {
        match opt {
            Some(v) => {
                self.write_u8(1);
                self.write_u32(v);
            }
            None => self.write_u8(0),
        }
    }
    fn write_bitset(&mut self, bs: BitSet) {
        for w in bs.words {
            self.write_u64(w);
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| DecodeError::new("offset overflow"))?;
        if end > self.data.len() {
            return Err(DecodeError::new("unexpected EOF"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.read_bytes(1)?[0])
    }
    fn read_bool(&mut self) -> Result<bool, DecodeError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::new("invalid boolean byte")),
        }
    }
    fn read_u16(&mut self) -> Result<u16, DecodeError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn read_u64(&mut self) -> Result<u64, DecodeError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn read_opt_u32(&mut self) -> Result<Option<u32>, DecodeError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u32()?)),
            _ => Err(DecodeError::new("invalid option tag")),
        }
    }
    fn read_bitset(&mut self) -> Result<BitSet, DecodeError> {
        Ok(BitSet {
            words: [
                self.read_u64()?,
                self.read_u64()?,
                self.read_u64()?,
                self.read_u64()?,
            ],
        })
    }
    /// Read a `u32` element count and verify `count * min_elem_bytes <= remaining()`.
    fn read_count(&mut self, min_elem_bytes: usize) -> Result<usize, DecodeError> {
        let n = self.read_u32()? as usize;
        if n > MAX_SECTION_ELEMS {
            return Err(DecodeError::new("section count exceeds safety limit"));
        }
        let needed = n
            .checked_mul(min_elem_bytes)
            .ok_or_else(|| DecodeError::new("section byte size overflow"))?;
        if needed > self.remaining() {
            return Err(DecodeError::new("truncated section"));
        }
        Ok(n)
    }
}

fn encode_newline(nl: Newline) -> u8 {
    match nl {
        Newline::Cr => 0,
        Newline::Lf => 1,
        Newline::CrLf => 2,
        Newline::Any => 3,
        Newline::AnyCrLf => 4,
        Newline::Nul => 5,
    }
}

fn decode_newline(b: u8) -> Result<Newline, DecodeError> {
    match b {
        0 => Ok(Newline::Cr),
        1 => Ok(Newline::Lf),
        2 => Ok(Newline::CrLf),
        3 => Ok(Newline::Any),
        4 => Ok(Newline::AnyCrLf),
        5 => Ok(Newline::Nul),
        _ => Err(DecodeError::new("unknown Newline tag")),
    }
}

fn encode_bsr(bsr: Bsr) -> u8 {
    match bsr {
        Bsr::Unicode => 0,
        Bsr::AnyCrLf => 1,
    }
}

fn decode_bsr(b: u8) -> Result<Bsr, DecodeError> {
    match b {
        0 => Ok(Bsr::Unicode),
        1 => Ok(Bsr::AnyCrLf),
        _ => Err(DecodeError::new("unknown Bsr tag")),
    }
}

fn encode_uprop(w: &mut Writer, prop: UnicodeProperty) {
    match prop {
        UnicodeProperty::GeneralCategory(v) => {
            w.write_u8(0);
            w.write_u8(v);
        }
        UnicodeProperty::MajorCategory(v) => {
            w.write_u8(1);
            w.write_u8(v);
        }
        UnicodeProperty::CasedLetter => w.write_u8(2),
        UnicodeProperty::Script(v) => {
            w.write_u8(3);
            w.write_u8(v);
        }
        UnicodeProperty::ScriptExt(v) => {
            w.write_u8(4);
            w.write_u8(v);
        }
        UnicodeProperty::BidiClass(v) => {
            w.write_u8(5);
            w.write_u8(v);
        }
        UnicodeProperty::Binary(mask) => {
            w.write_u8(6);
            w.write_u64(mask);
        }
        UnicodeProperty::Any => w.write_u8(7),
        UnicodeProperty::Assigned => w.write_u8(8),
        UnicodeProperty::Ascii => w.write_u8(9),
        UnicodeProperty::Xan => w.write_u8(10),
        UnicodeProperty::Xps => w.write_u8(11),
        UnicodeProperty::Xsp => w.write_u8(12),
        UnicodeProperty::Xuc => w.write_u8(13),
        UnicodeProperty::Xwd => w.write_u8(14),
        UnicodeProperty::Incb => w.write_u8(15),
        UnicodeProperty::DigitUcp => w.write_u8(16),
        UnicodeProperty::WordUcp => w.write_u8(17),
        UnicodeProperty::SpaceUcp => w.write_u8(18),
        UnicodeProperty::HorizSpace => w.write_u8(19),
        UnicodeProperty::VertSpace => w.write_u8(20),
        UnicodeProperty::PosixAlnumUcp => w.write_u8(21),
        UnicodeProperty::PosixAlphaUcp => w.write_u8(22),
        UnicodeProperty::PosixBlankUcp => w.write_u8(23),
        UnicodeProperty::PosixCntrlUcp => w.write_u8(24),
        UnicodeProperty::PosixDigitUcp => w.write_u8(25),
        UnicodeProperty::PosixGraphUcp => w.write_u8(26),
        UnicodeProperty::PosixLowerUcp => w.write_u8(27),
        UnicodeProperty::PosixPrintUcp => w.write_u8(28),
        UnicodeProperty::PosixPunctUcp => w.write_u8(29),
        UnicodeProperty::PosixSpaceUcp => w.write_u8(30),
        UnicodeProperty::PosixUpperUcp => w.write_u8(31),
        UnicodeProperty::PosixWordUcp => w.write_u8(32),
        UnicodeProperty::PosixXdigitUcp => w.write_u8(33),
    }
}

fn decode_uprop(r: &mut Reader<'_>) -> Result<UnicodeProperty, DecodeError> {
    match r.read_u8()? {
        0 => {
            let v = r.read_u8()?;
            if v >= 30 {
                return Err(DecodeError::new("GeneralCategory out of range"));
            }
            Ok(UnicodeProperty::GeneralCategory(v))
        }
        1 => {
            let v = r.read_u8()?;
            if v >= 7 {
                return Err(DecodeError::new("MajorCategory out of range"));
            }
            Ok(UnicodeProperty::MajorCategory(v))
        }
        2 => Ok(UnicodeProperty::CasedLetter),
        3 => Ok(UnicodeProperty::Script(r.read_u8()?)),
        4 => Ok(UnicodeProperty::ScriptExt(r.read_u8()?)),
        5 => {
            let v = r.read_u8()?;
            if v >= 23 {
                return Err(DecodeError::new("BidiClass out of range"));
            }
            Ok(UnicodeProperty::BidiClass(v))
        }
        6 => Ok(UnicodeProperty::Binary(r.read_u64()?)),
        7 => Ok(UnicodeProperty::Any),
        8 => Ok(UnicodeProperty::Assigned),
        9 => Ok(UnicodeProperty::Ascii),
        10 => Ok(UnicodeProperty::Xan),
        11 => Ok(UnicodeProperty::Xps),
        12 => Ok(UnicodeProperty::Xsp),
        13 => Ok(UnicodeProperty::Xuc),
        14 => Ok(UnicodeProperty::Xwd),
        15 => Ok(UnicodeProperty::Incb),
        16 => Ok(UnicodeProperty::DigitUcp),
        17 => Ok(UnicodeProperty::WordUcp),
        18 => Ok(UnicodeProperty::SpaceUcp),
        19 => Ok(UnicodeProperty::HorizSpace),
        20 => Ok(UnicodeProperty::VertSpace),
        21 => Ok(UnicodeProperty::PosixAlnumUcp),
        22 => Ok(UnicodeProperty::PosixAlphaUcp),
        23 => Ok(UnicodeProperty::PosixBlankUcp),
        24 => Ok(UnicodeProperty::PosixCntrlUcp),
        25 => Ok(UnicodeProperty::PosixDigitUcp),
        26 => Ok(UnicodeProperty::PosixGraphUcp),
        27 => Ok(UnicodeProperty::PosixLowerUcp),
        28 => Ok(UnicodeProperty::PosixPrintUcp),
        29 => Ok(UnicodeProperty::PosixPunctUcp),
        30 => Ok(UnicodeProperty::PosixSpaceUcp),
        31 => Ok(UnicodeProperty::PosixUpperUcp),
        32 => Ok(UnicodeProperty::PosixWordUcp),
        33 => Ok(UnicodeProperty::PosixXdigitUcp),
        _ => Err(DecodeError::new("unknown UnicodeProperty tag")),
    }
}

fn encode_anchor(w: &mut Writer, a: AnchorKind) {
    match a {
        AnchorKind::StartOfSubject => w.write_u8(0),
        AnchorKind::EndOfSubject => w.write_u8(1),
        AnchorKind::EndOfSubjectBeforeNewline => w.write_u8(2),
        AnchorKind::StartOfMatch => w.write_u8(3),
        AnchorKind::Bol { multiline } => {
            w.write_u8(4);
            w.write_u8(u8::from(multiline));
        }
        AnchorKind::Eol {
            multiline,
            dollar_endonly,
        } => {
            w.write_u8(5);
            w.write_u8(u8::from(multiline) | (u8::from(dollar_endonly) << 1));
        }
        AnchorKind::WordBoundary { negated, ucp } => {
            w.write_u8(6);
            w.write_u8(u8::from(negated) | (u8::from(ucp) << 1));
        }
    }
}

fn decode_anchor(r: &mut Reader<'_>) -> Result<AnchorKind, DecodeError> {
    match r.read_u8()? {
        0 => Ok(AnchorKind::StartOfSubject),
        1 => Ok(AnchorKind::EndOfSubject),
        2 => Ok(AnchorKind::EndOfSubjectBeforeNewline),
        3 => Ok(AnchorKind::StartOfMatch),
        4 => Ok(AnchorKind::Bol {
            multiline: r.read_bool()?,
        }),
        5 => {
            let b = r.read_u8()?;
            if (b & !0b11) != 0 {
                return Err(DecodeError::new("invalid Eol flags"));
            }
            Ok(AnchorKind::Eol {
                multiline: (b & 1) != 0,
                dollar_endonly: (b & 2) != 0,
            })
        }
        6 => {
            let b = r.read_u8()?;
            if (b & !0b11) != 0 {
                return Err(DecodeError::new("invalid WordBoundary flags"));
            }
            Ok(AnchorKind::WordBoundary {
                negated: (b & 1) != 0,
                ucp: (b & 2) != 0,
            })
        }
        _ => Err(DecodeError::new("unknown AnchorKind tag")),
    }
}

fn encode_insn(w: &mut Writer, insn: Insn) {
    match insn {
        Insn::Match => w.write_u8(0),
        Insn::Jump(t) => {
            w.write_u8(1);
            w.write_u32(t);
        }
        Insn::Split { first, second } => {
            w.write_u8(2);
            w.write_u32(first);
            w.write_u32(second);
        }
        Insn::AltSplit { first, second } => {
            w.write_u8(3);
            w.write_u32(first);
            w.write_u32(second);
        }
        Insn::LiteralBytes { offset, len } => {
            w.write_u8(4);
            w.write_u32(offset);
            w.write_u32(len);
        }
        Insn::LiteralChar {
            cp,
            caseless,
            restrict,
            turkish,
        } => {
            w.write_u8(5);
            w.write_u32(cp);
            w.write_u8(u8::from(caseless) | (u8::from(restrict) << 1) | (u8::from(turkish) << 2));
        }
        Insn::Dot { dotall } => {
            w.write_u8(6);
            w.write_u8(u8::from(dotall));
        }
        Insn::NotNewline => w.write_u8(7),
        Insn::AnyByte => w.write_u8(8),
        Insn::AnyNewline => w.write_u8(9),
        Insn::ExtGrapheme => w.write_u8(10),
        Insn::Bitset { idx } => {
            w.write_u8(11);
            w.write_u32(idx);
        }
        Insn::XClass { idx } => {
            w.write_u8(12);
            w.write_u32(idx);
        }
        Insn::ExtClass { idx } => {
            w.write_u8(13);
            w.write_u32(idx);
        }
        Insn::Anchor(a) => {
            w.write_u8(14);
            encode_anchor(w, a);
        }
        Insn::KeepStart => w.write_u8(15),
        Insn::SaveStart(g) => {
            w.write_u8(16);
            w.write_u32(g);
        }
        Insn::SaveEnd(g) => {
            w.write_u8(17);
            w.write_u32(g);
        }
        Insn::GroupReturn(g) => {
            w.write_u8(18);
            w.write_u32(g);
        }
        Insn::Call { group } => {
            w.write_u8(19);
            w.write_u32(group);
        }
        Insn::Backref {
            group,
            caseless,
            restrict,
            turkish,
        } => {
            w.write_u8(20);
            w.write_u32(group);
            w.write_u8(u8::from(caseless) | (u8::from(restrict) << 1) | (u8::from(turkish) << 2));
        }
        Insn::BackrefNamed {
            name_id,
            caseless,
            restrict,
            turkish,
        } => {
            w.write_u8(21);
            w.write_u32(name_id);
            w.write_u8(u8::from(caseless) | (u8::from(restrict) << 1) | (u8::from(turkish) << 2));
        }
        Insn::AtomicStart => w.write_u8(22),
        Insn::AtomicEnd => w.write_u8(23),
        Insn::LookaroundStart {
            positive,
            behind,
            atomic,
            after,
        } => {
            w.write_u8(24);
            w.write_u8(u8::from(positive) | (u8::from(behind) << 1) | (u8::from(atomic) << 2));
            w.write_u32(after);
        }
        Insn::StepBack {
            min_chars,
            max_chars,
        } => {
            w.write_u8(25);
            w.write_u16(min_chars);
            w.write_u16(max_chars);
        }
        Insn::LookaroundEnd => w.write_u8(26),
        Insn::CondGroup {
            group,
            yes_pc,
            no_pc,
        } => {
            w.write_u8(27);
            w.write_u32(group);
            w.write_u32(yes_pc);
            w.write_u32(no_pc);
        }
        Insn::CondNamed {
            name_id,
            yes_pc,
            no_pc,
        } => {
            w.write_u8(28);
            w.write_u32(name_id);
            w.write_u32(yes_pc);
            w.write_u32(no_pc);
        }
        Insn::CondInRecursion {
            group,
            yes_pc,
            no_pc,
        } => {
            w.write_u8(29);
            w.write_u32(group);
            w.write_u32(yes_pc);
            w.write_u32(no_pc);
        }
        Insn::CondInRecursionNamed {
            name_id,
            yes_pc,
            no_pc,
        } => {
            w.write_u8(30);
            w.write_u32(name_id);
            w.write_u32(yes_pc);
            w.write_u32(no_pc);
        }
        Insn::CondAssertStart {
            positive,
            behind,
            atomic,
            yes_pc,
            no_pc,
        } => {
            w.write_u8(31);
            w.write_u8(u8::from(positive) | (u8::from(behind) << 1) | (u8::from(atomic) << 2));
            w.write_u32(yes_pc);
            w.write_u32(no_pc);
        }
        Insn::Verb { op, mark } => {
            w.write_u8(32);
            match op {
                VerbOp::Accept => w.write_u8(0),
                VerbOp::Fail => w.write_u8(1),
                VerbOp::Mark(id) => {
                    w.write_u8(2);
                    w.write_u32(id);
                }
                VerbOp::Prune => w.write_u8(3),
                VerbOp::Skip => w.write_u8(4),
                VerbOp::SkipMark(id) => {
                    w.write_u8(5);
                    w.write_u32(id);
                }
                VerbOp::Then => w.write_u8(6),
                VerbOp::Commit => w.write_u8(7),
            }
            w.write_opt_u32(mark);
        }
        Insn::CheckScriptRun { start_slot } => {
            w.write_u8(33);
            w.write_u32(start_slot);
        }
        Insn::ScanSubStart { list_id, after } => {
            w.write_u8(34);
            w.write_u32(list_id);
            w.write_u32(after);
        }
        Insn::ScanSubEnd => w.write_u8(35),
        Insn::SaveProgress { slot } => {
            w.write_u8(36);
            w.write_u32(slot);
        }
        Insn::CheckProgressOrExit { slot, exit_pc } => {
            w.write_u8(37);
            w.write_u32(slot);
            w.write_u32(exit_pc);
        }
        Insn::CounterInit { slot } => {
            w.write_u8(38);
            w.write_u32(slot);
        }
        Insn::CounterLoopTail {
            slot,
            min,
            max,
            body_pc,
            greedy,
            progress_slot,
        } => {
            w.write_u8(39);
            w.write_u32(slot);
            w.write_u32(min);
            w.write_opt_u32(max);
            w.write_u32(body_pc);
            w.write_u8(u8::from(greedy));
            w.write_opt_u32(progress_slot);
        }
        Insn::CounterOptSplit {
            slot,
            max_extra,
            body_pc,
            after_pc,
            greedy,
        } => {
            w.write_u8(40);
            w.write_u32(slot);
            w.write_u32(max_extra);
            w.write_u32(body_pc);
            w.write_u32(after_pc);
            w.write_u8(u8::from(greedy));
        }
        Insn::RepeatByte {
            byte,
            min,
            max,
            mode,
        } => {
            w.write_u8(41);
            w.write_u8(byte);
            w.write_u32(min);
            w.write_opt_u32(max);
            w.write_u8(encode_repeat_mode(mode));
        }
        Insn::RepeatBitset {
            idx,
            min,
            max,
            mode,
        } => {
            w.write_u8(42);
            w.write_u32(idx);
            w.write_u32(min);
            w.write_opt_u32(max);
            w.write_u8(encode_repeat_mode(mode));
        }
        Insn::RepeatBackRef {
            group,
            min,
            max,
            mode,
        } => {
            w.write_u8(43);
            w.write_u32(group);
            w.write_u32(min);
            w.write_opt_u32(max);
            w.write_u8(encode_repeat_mode(mode));
        }
        Insn::AltEnd => w.write_u8(44),
    }
}

fn encode_repeat_mode(mode: RepeatMode) -> u8 {
    match mode {
        RepeatMode::Greedy => 0,
        RepeatMode::Lazy => 1,
        RepeatMode::Possessive => 2,
    }
}

fn decode_repeat_mode(b: u8) -> Result<RepeatMode, DecodeError> {
    match b {
        0 => Ok(RepeatMode::Greedy),
        1 => Ok(RepeatMode::Lazy),
        2 => Ok(RepeatMode::Possessive),
        _ => Err(DecodeError::new("unknown RepeatMode tag")),
    }
}

fn decode_insn(r: &mut Reader<'_>) -> Result<Insn, DecodeError> {
    match r.read_u8()? {
        0 => Ok(Insn::Match),
        1 => Ok(Insn::Jump(r.read_u32()?)),
        2 => Ok(Insn::Split {
            first: r.read_u32()?,
            second: r.read_u32()?,
        }),
        3 => Ok(Insn::AltSplit {
            first: r.read_u32()?,
            second: r.read_u32()?,
        }),
        4 => Ok(Insn::LiteralBytes {
            offset: r.read_u32()?,
            len: r.read_u32()?,
        }),
        5 => {
            let cp = r.read_u32()?;
            let f = r.read_u8()?;
            if (f & !0b111) != 0 {
                return Err(DecodeError::new("invalid LiteralChar flags"));
            }
            Ok(Insn::LiteralChar {
                cp,
                caseless: (f & 1) != 0,
                restrict: (f & 2) != 0,
                turkish: (f & 4) != 0,
            })
        }
        6 => Ok(Insn::Dot {
            dotall: r.read_bool()?,
        }),
        7 => Ok(Insn::NotNewline),
        8 => Ok(Insn::AnyByte),
        9 => Ok(Insn::AnyNewline),
        10 => Ok(Insn::ExtGrapheme),
        11 => Ok(Insn::Bitset { idx: r.read_u32()? }),
        12 => Ok(Insn::XClass { idx: r.read_u32()? }),
        13 => Ok(Insn::ExtClass { idx: r.read_u32()? }),
        14 => Ok(Insn::Anchor(decode_anchor(r)?)),
        15 => Ok(Insn::KeepStart),
        16 => Ok(Insn::SaveStart(r.read_u32()?)),
        17 => Ok(Insn::SaveEnd(r.read_u32()?)),
        18 => Ok(Insn::GroupReturn(r.read_u32()?)),
        19 => Ok(Insn::Call {
            group: r.read_u32()?,
        }),
        20 => {
            let group = r.read_u32()?;
            let f = r.read_u8()?;
            if (f & !0b111) != 0 {
                return Err(DecodeError::new("invalid Backref flags"));
            }
            Ok(Insn::Backref {
                group,
                caseless: (f & 1) != 0,
                restrict: (f & 2) != 0,
                turkish: (f & 4) != 0,
            })
        }
        21 => {
            let name_id = r.read_u32()?;
            let f = r.read_u8()?;
            if (f & !0b111) != 0 {
                return Err(DecodeError::new("invalid BackrefNamed flags"));
            }
            Ok(Insn::BackrefNamed {
                name_id,
                caseless: (f & 1) != 0,
                restrict: (f & 2) != 0,
                turkish: (f & 4) != 0,
            })
        }
        22 => Ok(Insn::AtomicStart),
        23 => Ok(Insn::AtomicEnd),
        24 => {
            let f = r.read_u8()?;
            if (f & !0b111) != 0 {
                return Err(DecodeError::new("invalid LookaroundStart flags"));
            }
            Ok(Insn::LookaroundStart {
                positive: (f & 1) != 0,
                behind: (f & 2) != 0,
                atomic: (f & 4) != 0,
                after: r.read_u32()?,
            })
        }
        25 => {
            let min_chars = r.read_u16()?;
            let max_chars = r.read_u16()?;
            if min_chars > max_chars {
                return Err(DecodeError::new("StepBack min_chars > max_chars"));
            }
            Ok(Insn::StepBack {
                min_chars,
                max_chars,
            })
        }
        26 => Ok(Insn::LookaroundEnd),
        27 => Ok(Insn::CondGroup {
            group: r.read_u32()?,
            yes_pc: r.read_u32()?,
            no_pc: r.read_u32()?,
        }),
        28 => Ok(Insn::CondNamed {
            name_id: r.read_u32()?,
            yes_pc: r.read_u32()?,
            no_pc: r.read_u32()?,
        }),
        29 => Ok(Insn::CondInRecursion {
            group: r.read_u32()?,
            yes_pc: r.read_u32()?,
            no_pc: r.read_u32()?,
        }),
        30 => Ok(Insn::CondInRecursionNamed {
            name_id: r.read_u32()?,
            yes_pc: r.read_u32()?,
            no_pc: r.read_u32()?,
        }),
        31 => {
            let f = r.read_u8()?;
            if (f & !0b111) != 0 {
                return Err(DecodeError::new("invalid CondAssertStart flags"));
            }
            Ok(Insn::CondAssertStart {
                positive: (f & 1) != 0,
                behind: (f & 2) != 0,
                atomic: (f & 4) != 0,
                yes_pc: r.read_u32()?,
                no_pc: r.read_u32()?,
            })
        }
        32 => {
            let op = match r.read_u8()? {
                0 => VerbOp::Accept,
                1 => VerbOp::Fail,
                2 => VerbOp::Mark(r.read_u32()?),
                3 => VerbOp::Prune,
                4 => VerbOp::Skip,
                5 => VerbOp::SkipMark(r.read_u32()?),
                6 => VerbOp::Then,
                7 => VerbOp::Commit,
                _ => return Err(DecodeError::new("unknown VerbOp tag")),
            };
            let mark = r.read_opt_u32()?;
            Ok(Insn::Verb { op, mark })
        }
        33 => Ok(Insn::CheckScriptRun {
            start_slot: r.read_u32()?,
        }),
        34 => Ok(Insn::ScanSubStart {
            list_id: r.read_u32()?,
            after: r.read_u32()?,
        }),
        35 => Ok(Insn::ScanSubEnd),
        36 => Ok(Insn::SaveProgress {
            slot: r.read_u32()?,
        }),
        37 => Ok(Insn::CheckProgressOrExit {
            slot: r.read_u32()?,
            exit_pc: r.read_u32()?,
        }),
        38 => Ok(Insn::CounterInit {
            slot: r.read_u32()?,
        }),
        39 => Ok(Insn::CounterLoopTail {
            slot: r.read_u32()?,
            min: r.read_u32()?,
            max: r.read_opt_u32()?,
            body_pc: r.read_u32()?,
            greedy: r.read_bool()?,
            progress_slot: r.read_opt_u32()?,
        }),
        40 => Ok(Insn::CounterOptSplit {
            slot: r.read_u32()?,
            max_extra: r.read_u32()?,
            body_pc: r.read_u32()?,
            after_pc: r.read_u32()?,
            greedy: r.read_bool()?,
        }),
        41 => Ok(Insn::RepeatByte {
            byte: r.read_u8()?,
            min: r.read_u32()?,
            max: r.read_opt_u32()?,
            mode: decode_repeat_mode(r.read_u8()?)?,
        }),
        42 => Ok(Insn::RepeatBitset {
            idx: r.read_u32()?,
            min: r.read_u32()?,
            max: r.read_opt_u32()?,
            mode: decode_repeat_mode(r.read_u8()?)?,
        }),
        43 => Ok(Insn::RepeatBackRef {
            group: r.read_u32()?,
            min: r.read_u32()?,
            max: r.read_opt_u32()?,
            mode: decode_repeat_mode(r.read_u8()?)?,
        }),
        44 => Ok(Insn::AltEnd),
        _ => Err(DecodeError::new("unknown Insn opcode")),
    }
}
