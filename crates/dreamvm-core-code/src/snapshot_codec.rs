#![forbid(unsafe_code)]

//! Binary metadata codec for pre-lowered [`CodeModule`]s and boot snapshots.
//!
//! Generated boot images can borrow instruction and literal words from `.rodata`.
//! Disk images supply shared backing for those words. Both paths decode and
//! allocate side tables and inline caches from metadata.

use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dreamvm_core_heap::cold_resources::{ColdHandleId, ColdRef};
use dreamvm_core_heap::ets_full::DetachedRow;
use dreamvm_core_heap::literal_pool::{LiteralPool, LiteralWordsSource};
use dreamvm_core_heap::persistent_term::PersistentSnapshotEntry;
use dreamvm_core_word::{FunIdentity, RawWord};

use crate::{
    BifIC, BifSiteDesc, BsBinaryDesc, BsCreateBinDesc, BsCreateSegOp, BsGeneralDesc, BsGeneralOp,
    BsTailDesc, CodeModule, CodeSlice, DebugLineSite, DisasmFunDesc, ExportIC, ExportRedirect,
    ExtCallDesc, ExtCallInlineKind, FunLabelDesc, FuncJitSlot, FunctionDesc, ImportDesc,
    InlineBifKind, Insn, InsnTypeHints, JumpTableDesc, LambdaDesc, LineSpanEntry, MakeFunDesc,
    MapKeyIC, MapOpDesc, NativeRecordOp, Op16, RecordDefDesc, RecvMarkerTable, Reg16, RegTypeHint,
    TaggedTupleDesc, TupleBuildDesc, UpdateRecordDesc, alloc_code_slice, alloc_code_vec_with,
    into_code_box,
};

const SNAP_MOD_MAGIC: &[u8; 8] = b"DRMCMOD4";

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    #[inline]
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    fn bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn len(&mut self, n: usize) {
        self.u32(u32::try_from(n).expect("module descriptor table length fits in u32"));
    }

    #[inline]
    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.buf.extend_from_slice(b);
    }

    #[inline]
    fn opt_u32(&mut self, v: Option<u32>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u32(x);
            }
            None => self.u8(0),
        }
    }

    #[inline]
    fn opt_op16(&mut self, v: Option<Op16>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u16(x.0);
            }
            None => self.u8(0),
        }
    }

    #[inline]
    fn opt_reg16(&mut self, v: Option<Reg16>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u16(x.0);
            }
            None => self.u8(0),
        }
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "module snapshot overflow".to_owned())?;
        let s = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| "truncated module snapshot".to_owned())?;
        self.pos = end;
        Ok(s)
    }

    /// Reads a fixed-width byte array. Only a truncated snapshot can fail;
    /// `take` already guarantees the requested length.
    #[inline]
    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        self.take(N)?
            .try_into()
            .map_err(|_| "truncated module snapshot".to_owned())
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    fn bool(&mut self) -> Result<bool, String> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!("invalid bool tag {other} in module snapshot")),
        }
    }

    #[inline]
    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn i64(&mut self) -> Result<i64, String> {
        Ok(self.u64()? as i64)
    }

    #[inline]
    const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    fn len_elems(&mut self, min_elem_bytes: usize) -> Result<usize, String> {
        let n = self.u32()? as usize;
        let needed = n
            .checked_mul(min_elem_bytes.max(1))
            .ok_or_else(|| "module snapshot table length overflow".to_owned())?;
        if needed > self.remaining() {
            return Err(format!(
                "module snapshot table length {n} (min {needed} bytes) exceeds remaining {} bytes",
                self.remaining()
            ));
        }
        Ok(n)
    }

    #[inline]
    fn len(&mut self) -> Result<usize, String> {
        self.len_elems(1)
    }

    #[inline]
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.len()?;
        self.take(n)
    }

    #[inline]
    fn opt_u32(&mut self) -> Result<Option<u32>, String> {
        if self.bool()? {
            Ok(Some(self.u32()?))
        } else {
            Ok(None)
        }
    }

    #[inline]
    fn opt_op16(&mut self) -> Result<Option<Op16>, String> {
        if self.bool()? {
            Ok(Some(Op16(self.u16()?)))
        } else {
            Ok(None)
        }
    }

    #[inline]
    fn opt_reg16(&mut self) -> Result<Option<Reg16>, String> {
        if self.bool()? {
            Ok(Some(Reg16(self.u16()?)))
        } else {
            Ok(None)
        }
    }
}

fn u8_to_ext_inline(b: u8) -> Result<ExtCallInlineKind, String> {
    match b {
        n if n == ExtCallInlineKind::None as u8 => Ok(ExtCallInlineKind::None),
        n if n == ExtCallInlineKind::ErlangListAppend2 as u8 => {
            Ok(ExtCallInlineKind::ErlangListAppend2)
        }
        n if n == ExtCallInlineKind::ListsReverse2 as u8 => Ok(ExtCallInlineKind::ListsReverse2),
        _ => Err(format!("invalid ExtCallInlineKind {b}")),
    }
}

fn u8_to_inline_bif(b: u8) -> Result<InlineBifKind, String> {
    match b {
        n if n == InlineBifKind::None as u8 => Ok(InlineBifKind::None),
        n if n == InlineBifKind::Self0 as u8 => Ok(InlineBifKind::Self0),
        n if n == InlineBifKind::Node0 as u8 => Ok(InlineBifKind::Node0),
        n if n == InlineBifKind::Hd1 as u8 => Ok(InlineBifKind::Hd1),
        n if n == InlineBifKind::Tl1 as u8 => Ok(InlineBifKind::Tl1),
        n if n == InlineBifKind::TupleSize1 as u8 => Ok(InlineBifKind::TupleSize1),
        n if n == InlineBifKind::MapSize1 as u8 => Ok(InlineBifKind::MapSize1),
        n if n == InlineBifKind::ByteSize1 as u8 => Ok(InlineBifKind::ByteSize1),
        n if n == InlineBifKind::BitSize1 as u8 => Ok(InlineBifKind::BitSize1),
        n if n == InlineBifKind::Element2 as u8 => Ok(InlineBifKind::Element2),
        _ => Err(format!("invalid InlineBifKind {b}")),
    }
}

/// Encodes module metadata and immutable side-table data. The boot image
/// carries instruction and literal backing separately and recreates mutable
/// inline caches on restore.
///
/// # Panics
///
/// Table lengths, the literal block base, map-key atom indices and the
/// inline-cache count must fit in the snapshot's `u32` fields.
#[must_use]
pub fn encode_module_meta(m: &CodeModule) -> Vec<u8> {
    let mut w = Writer::with_capacity(256 + m.functions.len() * 20);
    w.buf.extend_from_slice(SNAP_MOD_MAGIC);
    w.u32(m.name_atom);
    w.u8(m.flags.load(Ordering::Acquire));
    w.opt_u32(m.on_load_entry_pc);
    w.opt_u32(
        m.literal_block
            .map(|base| u32::try_from(base).expect("literal block base fits in u32")),
    );

    w.len(m.root_literals.len());
    for &rw in &m.root_literals {
        w.u64(rw.0);
    }

    w.len(m.jump_tables.len());
    for jt in &m.jump_tables {
        match jt {
            JumpTableDesc::DenseInt {
                min_val,
                targets,
                fail_pc,
            } => {
                w.u8(0);
                w.i64(*min_val);
                w.u32(*fail_pc);
                w.len(targets.len());
                for &t in targets {
                    w.u32(t);
                }
            }
            JumpTableDesc::SortedWord {
                keys,
                targets,
                fail_pc,
            } => {
                w.u8(1);
                w.u32(*fail_pc);
                w.len(keys.len());
                for &k in keys {
                    w.u64(k.0);
                }
                w.len(targets.len());
                for &t in targets {
                    w.u32(t);
                }
            }
            JumpTableDesc::TupleArity {
                arities,
                targets,
                fail_pc,
            } => {
                w.u8(2);
                w.u32(*fail_pc);
                w.len(arities.len());
                for &a in arities {
                    w.u32(a);
                }
                w.len(targets.len());
                for &t in targets {
                    w.u32(t);
                }
            }
            JumpTableDesc::LinearLiteral {
                keys,
                targets,
                fail_pc,
            } => {
                w.u8(3);
                w.u32(*fail_pc);
                w.len(keys.len());
                for &k in keys {
                    w.u16(k.0);
                }
                w.len(targets.len());
                for &t in targets {
                    w.u32(t);
                }
            }
        }
    }

    w.len(m.recv_markers.slots.len());
    for &s in &m.recv_markers.slots {
        w.u32(s);
    }

    w.len(m.export_ics.len());
    w.len(m.map_key_ics.len());
    for ic in &m.map_key_ics {
        w.u32(u32::try_from(ic.atom_idx).expect("map-key atom index fits in u32"));
    }
    w.len(m.bif_ics.len());
    for bic in &m.bif_ics {
        w.u64(bic.arity_and_name);
    }

    w.len(m.functions.len());
    for f in &m.functions {
        w.u32(f.fun_atom);
        w.u8(f.arity);
        w.bool(f.is_exported);
        w.u32(f.func_info_pc);
        w.u32(f.entry_pc);
    }

    let mut exports_sorted: Vec<((u32, u8), u32)> =
        m.exports.iter().map(|(&k, &v)| (k, v)).collect();
    exports_sorted.sort_unstable_by_key(|&(k, _)| k);
    w.len(exports_sorted.len());
    for ((fa, ar), pc) in exports_sorted {
        w.u32(fa);
        w.u8(ar);
        w.u32(pc);
    }

    w.len(m.ext_calls.len());
    for ec in &m.ext_calls {
        w.u32(ec.mod_atom);
        w.u32(ec.fun_atom);
        w.u8(ec.arity);
        w.u32(ec.export_ic_idx);
        w.u32(ec.bif_ic_idx);
    }

    w.len(m.ext_call_inline_kinds.len());
    for &k in &m.ext_call_inline_kinds {
        w.u8(k as u8);
    }

    w.len(m.insn_type_hints.len());
    for th in &m.insn_type_hints {
        w.u8(th.a.0);
        w.u8(th.b.0);
    }

    w.len(m.bif_sites.len());
    for bs in &m.bif_sites {
        w.u32(bs.mod_atom);
        w.u32(bs.fun_atom);
        w.u8(bs.arity);
        w.u8(bs.live);
        w.u16(bs.dst.0);
        w.u32(bs.fail_pc);
        w.u16(bs.args[0].0);
        w.u16(bs.args[1].0);
        w.u16(bs.args[2].0);
        w.u32(bs.bif_ic_idx);
    }

    w.len(m.bif_inline_kinds.len());
    for &bk in &m.bif_inline_kinds {
        w.u8(bk as u8);
    }

    w.len(m.tagged_tuples.len());
    for tt in &m.tagged_tuples {
        w.u32(tt.fail_pc);
        w.u32(tt.arity);
        w.u32(tt.tag_atom);
    }

    w.len(m.tuple_builds.len());
    for tb in &m.tuple_builds {
        w.len(tb.elems.len());
        for &e in &tb.elems {
            w.u16(e.0);
        }
    }

    w.len(m.update_records.len());
    for ur in &m.update_records {
        w.u32(ur.size);
        w.u16(ur.src.0);
        w.len(ur.updates.len());
        for &(pos, op) in &ur.updates {
            w.u32(pos);
            w.u16(op.0);
        }
    }

    w.len(m.lambdas.len());
    for l in &m.lambdas {
        w.u32(l.fun_atom);
        w.u8(l.arity);
        w.u16(l.num_free);
        w.u32(l.entry_pc);
        w.u32(l.index);
        w.u32(l.old_index);
        w.u32(l.old_uniq);
    }

    w.len(m.make_funs.len());
    for mf in &m.make_funs {
        w.u32(mf.lambda_idx);
        w.len(mf.env.len());
        for &e in &mf.env {
            w.u16(e.0);
        }
    }

    w.len(m.map_ops.len());
    for mo in &m.map_ops {
        w.u32(mo.fail_pc);
        w.u16(mo.src.0);
        match mo.literal_key_tuple {
            Some(kt) => {
                w.u8(1);
                w.u64(kt.0);
            }
            None => w.u8(0),
        }
        w.len(mo.entries.len());
        for &(k, vd, ic) in &mo.entries {
            w.u16(k.0);
            w.u16(vd);
            w.u32(ic);
        }
    }

    w.len(m.bs_binaries.len());
    for bb in &m.bs_binaries {
        w.u32(bb.fail_pc);
        w.u16(bb.ctx.0);
        w.u16(bb.size.0);
        w.u8(bb.unit);
        w.bool(bb.size_all);
        w.bool(bb.preserve_pos);
        w.u16(bb.dst.0);
    }

    w.len(m.bs_tails.len());
    for bt in &m.bs_tails {
        w.u32(bt.fail_pc);
        w.u16(bt.ctx.0);
        w.u64(bt.bits);
        w.u32(bt.unit);
        w.bool(bt.exact);
    }

    w.len(m.bs_generals.len());
    for bg in &m.bs_generals {
        w.u32(bg.fail_pc);
        match &bg.op {
            BsGeneralOp::Int {
                ctx,
                size_units,
                unit,
                signed,
                little,
                dst,
            } => {
                w.u8(0);
                w.u16(ctx.0);
                w.u16(size_units.0);
                w.u8(*unit);
                w.bool(*signed);
                w.bool(*little);
                w.u16(dst.0);
            }
            BsGeneralOp::Float {
                ctx,
                size_units,
                unit,
                little,
                dst,
            } => {
                w.u8(1);
                w.u16(ctx.0);
                w.u16(size_units.0);
                w.u8(*unit);
                w.bool(*little);
                w.u16(dst.0);
            }
            BsGeneralOp::Utf8 { ctx, dst } => {
                w.u8(2);
                w.u16(ctx.0);
                w.opt_reg16(*dst);
            }
            BsGeneralOp::Utf16 { ctx, little, dst } => {
                w.u8(3);
                w.u16(ctx.0);
                w.bool(*little);
                w.opt_reg16(*dst);
            }
            BsGeneralOp::Utf32 { ctx, little, dst } => {
                w.u8(4);
                w.u16(ctx.0);
                w.bool(*little);
                w.opt_reg16(*dst);
            }
            BsGeneralOp::Skip {
                ctx,
                size_units,
                unit,
            } => {
                w.u8(5);
                w.u16(ctx.0);
                w.u16(size_units.0);
                w.u32(*unit);
            }
            BsGeneralOp::EqBits { ctx, bits, value } => {
                w.u8(6);
                w.u16(ctx.0);
                w.u64(*bits);
                w.i64(*value);
            }
            BsGeneralOp::MatchString { ctx, bits, bytes } => {
                w.u8(7);
                w.u16(ctx.0);
                w.u32(*bits);
                w.bytes(bytes);
            }
            BsGeneralOp::NeverMatches => w.u8(8),
        }
    }

    w.len(m.bs_creates.len());
    for bc in &m.bs_creates {
        w.u32(bc.fail_pc);
        w.u16(bc.dst.0);
        w.u32(bc.alloc_words);
        w.len(bc.segs.len());
        for seg in &bc.segs {
            match seg {
                BsCreateSegOp::Integer {
                    seg,
                    flags,
                    unit,
                    size,
                    value,
                } => {
                    w.u8(0);
                    w.u32(*seg);
                    w.u8(*flags);
                    w.u16(*unit);
                    w.u16(size.0);
                    w.u16(value.0);
                }
                BsCreateSegOp::Float {
                    seg,
                    flags,
                    unit,
                    size,
                    value,
                } => {
                    w.u8(1);
                    w.u32(*seg);
                    w.u8(*flags);
                    w.u16(*unit);
                    w.u16(size.0);
                    w.u16(value.0);
                }
                BsCreateSegOp::Utf8 { seg, value } => {
                    w.u8(2);
                    w.u32(*seg);
                    w.u16(value.0);
                }
                BsCreateSegOp::Utf16 { seg, flags, value } => {
                    w.u8(3);
                    w.u32(*seg);
                    w.u8(*flags);
                    w.u16(value.0);
                }
                BsCreateSegOp::Utf32 { seg, flags, value } => {
                    w.u8(4);
                    w.u32(*seg);
                    w.u8(*flags);
                    w.u16(value.0);
                }
                BsCreateSegOp::Binary {
                    seg,
                    unit,
                    size,
                    value,
                } => {
                    w.u8(5);
                    w.u32(*seg);
                    w.u16(*unit);
                    w.opt_op16(*size);
                    w.u16(value.0);
                }
                BsCreateSegOp::String { seg, bytes } => {
                    w.u8(6);
                    w.u32(*seg);
                    w.bytes(bytes);
                }
                BsCreateSegOp::Append {
                    seg,
                    unit,
                    private,
                    value,
                } => {
                    w.u8(7);
                    w.u32(*seg);
                    w.u16(*unit);
                    w.bool(*private);
                    w.u16(value.0);
                }
            }
        }
    }

    w.len(m.record_defs.len());
    for rd in &m.record_defs {
        w.u32(rd.name_atom);
        w.bool(rd.is_exported);
        w.u64(rd.keys_lit_word.0);
        w.len(rd.fields.len());
        for &(fa, def) in &rd.fields {
            w.u32(fa);
            w.opt_op16(def);
        }
    }

    w.len(m.native_record_ops.len());
    for nro in &m.native_record_ops {
        match nro {
            NativeRecordOp::Put {
                fail_pc,
                id,
                src,
                dst,
                updates,
            } => {
                w.u8(0);
                w.u32(*fail_pc);
                w.u16(id.0);
                w.u16(src.0);
                w.u16(dst.0);
                w.len(updates.len());
                for &(fa, op) in updates {
                    w.u32(fa);
                    w.u16(op.0);
                }
            }
            NativeRecordOp::GetElements {
                fail_pc,
                src,
                elems,
            } => {
                w.u8(1);
                w.u32(*fail_pc);
                w.u16(src.0);
                w.len(elems.len());
                for &(fa, reg) in elems {
                    w.u32(fa);
                    w.u16(reg.0);
                }
            }
            NativeRecordOp::GetField {
                fail_pc,
                src,
                id,
                field_atom,
                dst,
            } => {
                w.u8(2);
                w.u32(*fail_pc);
                w.u16(src.0);
                w.u16(id.0);
                w.u32(*field_atom);
                w.u16(dst.0);
            }
            NativeRecordOp::IsNativeRecord {
                fail_pc,
                src,
                target,
            } => {
                w.u8(3);
                w.u32(*fail_pc);
                w.u16(src.0);
                match target {
                    Some((ma, na)) => {
                        w.u8(1);
                        w.u32(*ma);
                        w.u32(*na);
                    }
                    None => w.u8(0),
                }
            }
            NativeRecordOp::IsAccessible {
                fail_pc,
                src,
                external_only,
            } => {
                w.u8(4);
                w.u32(*fail_pc);
                w.u16(src.0);
                w.bool(*external_only);
            }
        }
    }

    w.len(m.nif_stub_entries.len());
    for entry in &m.nif_stub_entries {
        w.u32(entry.pc);
        w.u32(entry.fun_atom);
        w.u8(entry.arity);
        w.u64(entry.original.0);
    }

    w.buf.extend_from_slice(&m.md5);
    w.u32(m.fun_entry_id);
    w.buf.extend_from_slice(&m.raw_sha256);
    w.u64(m.attributes_lit.0);
    w.u64(m.compile_info_lit.0);
    w.bool(m.has_debug_table);
    w.bool(m.line_breakpoints_instrumented);

    w.len(m.debug_line_sites.len());
    for dl in &m.debug_line_sites {
        w.u32(dl.pc);
        w.u32(dl.line);
    }
    w.u64(m.debug_info_lit.0);

    w.len(m.lit_table_roots.len());
    for &lr in &m.lit_table_roots {
        w.u64(lr.0);
    }

    w.len(m.imports_table.len());
    for imp in &m.imports_table {
        w.u32(imp.mod_atom);
        w.u32(imp.fun_atom);
        w.u32(imp.arity);
    }

    w.len(m.exports_table.len());
    for exp in &m.exports_table {
        w.u32(exp.fun_atom);
        w.u32(exp.arity);
        w.u32(exp.label);
        w.u32(exp.entry_pc);
    }

    w.len(m.locals_table.len());
    for loc in &m.locals_table {
        w.u32(loc.fun_atom);
        w.u32(loc.arity);
        w.u32(loc.label);
        w.u32(loc.entry_pc);
    }

    w.len(m.disasm_functions.len());
    for df in &m.disasm_functions {
        w.u32(df.fun_atom);
        w.u32(df.arity);
        w.u32(df.entry_label);
        w.u32(df.raw_insn_count);
    }

    w.len(m.line_files.len());
    for lf in &m.line_files {
        w.bytes(lf);
    }

    w.len(m.line_spans.len());
    for ls in &m.line_spans {
        w.u32(ls.pc);
        w.u16(ls.file_idx);
        w.u32(ls.line);
    }

    w.len(m.func_jit_slots.len());
    w.u32(u32::try_from(m.ic_count).expect("inline-cache count fits in u32"));
    w.u32(m.x_regs_needed);
    encode_type_table(&mut w, &m.type_table);
    w.buf
}

fn encode_param_summary(w: &mut Writer, p: &crate::type_table::ParamTypeSummary) {
    w.u16(p.tags.0);
    w.u8(p.source.0);
    w.bool(p.exact_tuple_arity);
    w.u16(p.min_tuple_arity);
    w.u16(p.struct_shape_idx);
    w.u32(p.adt_tag_atom);
    w.u8(p.bounds.flags);
    w.i64(p.bounds.low);
    w.i64(p.bounds.high);
}

fn decode_param_summary(r: &mut Reader<'_>) -> Result<crate::type_table::ParamTypeSummary, String> {
    Ok(crate::type_table::ParamTypeSummary {
        tags: crate::type_table::TypeTagBits(r.u16()?),
        source: crate::type_table::TypeSourceFlags(r.u8()?),
        exact_tuple_arity: r.bool()?,
        min_tuple_arity: r.u16()?,
        struct_shape_idx: r.u16()?,
        adt_tag_atom: r.u32()?,
        bounds: crate::type_table::IntBounds {
            flags: r.u8()?,
            low: r.i64()?,
            high: r.i64()?,
        },
    })
}

fn encode_type_table(w: &mut Writer, lazy_tt: &crate::type_table::LazyTypeTable) {
    let tt: &crate::type_table::ModuleTypeTable = lazy_tt;
    w.bytes(&tt.module_name);

    w.len(tt.functions.len());
    for f in &tt.functions {
        w.u32(f.fun_atom);
        w.u8(f.arity);
        w.bool(f.is_exported);
        w.u8(f.source.0);
        w.u32(f.param_offset);
        encode_param_summary(w, &f.ret);
        w.u64(f.sig_fingerprint);
        w.u32(f.spec_text_idx);
        w.u32(f.fun_name_idx);
    }

    w.len(tt.param_types.len());
    for p in &tt.param_types {
        encode_param_summary(w, p);
    }

    w.len(tt.spec_texts.len());
    for st in &tt.spec_texts {
        w.bytes(&st.full_spec);
        w.bytes(&st.compact_sig);
        w.len(st.arg_types.len());
        for a in &st.arg_types {
            w.bytes(a);
        }
        w.bytes(&st.ret_type);
    }

    w.len(tt.struct_shapes.len());
    for ss in &tt.struct_shapes {
        w.u32(ss.name_atom);
        w.len(ss.sorted_key_atoms.len());
        for &ka in &ss.sorted_key_atoms {
            w.u32(ka);
        }
        w.u32(ss.root_lit_idx);
    }

    w.len(tt.adt_variants.len());
    for av in &tt.adt_variants {
        w.u32(av.type_name_atom);
        w.u32(av.tag_atom);
        w.u16(av.field_arity);
        w.u32(av.field_offset);
    }

    w.len(tt.adt_field_types.len());
    for af in &tt.adt_field_types {
        encode_param_summary(w, af);
    }

    w.len(tt.typed_imports.len());
    for ti in &tt.typed_imports {
        w.u32(ti.mod_atom);
        w.u32(ti.fun_atom);
        w.u8(ti.arity);
        w.u32(ti.caller_fun_atom);
        w.u8(ti.caller_arity);
        w.u64(ti.sig_fingerprint);
        w.bytes(&ti.mod_name);
        w.bytes(&ti.fun_name);
        w.bytes(&ti.caller_fun_name);
        w.bytes(&ti.expected_sig);
    }

    w.len(tt.declared_behaviours.len());
    for (ba, bn) in &tt.declared_behaviours {
        w.u32(*ba);
        w.bytes(bn);
    }

    w.len(tt.behaviour_exports.len());
    for &(ni, ar) in &tt.behaviour_exports {
        w.u32(ni);
        w.u32(ar);
    }

    w.len(tt.callbacks.len());
    for cb in &tt.callbacks {
        w.u32(cb.fun_atom);
        w.u8(cb.arity);
        w.bool(cb.is_optional);
        w.u16(cb.ret_tags.0);
        w.u32(cb.fun_name_idx);
    }

    w.len(tt.strings.len());
    for s in &tt.strings {
        w.bytes(s);
    }

    w.u8(match lazy_tt.module_spec_verified {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
}

/// Decodes the optional type-table suffix. An absent suffix (no remaining
/// bytes) decodes as an empty table; the current writer always emits one.
fn decode_type_table(r: &mut Reader<'_>) -> Result<crate::type_table::LazyTypeTable, String> {
    if r.remaining() == 0 {
        return Ok(crate::type_table::LazyTypeTable::empty());
    }
    let module_name = alloc_code_slice(r.bytes()?);

    let fn_len = r.len_elems(56)?;
    let mut functions = Vec::with_capacity(fn_len);
    for _ in 0..fn_len {
        functions.push(crate::type_table::FuncTypeSummary {
            fun_atom: r.u32()?,
            arity: r.u8()?,
            is_exported: r.bool()?,
            source: crate::type_table::TypeSourceFlags(r.u8()?),
            param_offset: r.u32()?,
            ret: decode_param_summary(r)?,
            sig_fingerprint: r.u64()?,
            spec_text_idx: r.u32()?,
            fun_name_idx: r.u32()?,
        });
    }

    let pt_len = r.len_elems(29)?;
    let mut param_types = Vec::with_capacity(pt_len);
    for _ in 0..pt_len {
        param_types.push(decode_param_summary(r)?);
    }

    let st_len = r.len()?;
    let mut spec_texts = Vec::with_capacity(st_len);
    for _ in 0..st_len {
        let full_spec = alloc_code_slice(r.bytes()?);
        let compact_sig = alloc_code_slice(r.bytes()?);
        let na = r.len()?;
        let mut args = Vec::with_capacity_in(na, dreamvm_core_heap::OriginAlloc::new());
        for _ in 0..na {
            args.push(alloc_code_slice(r.bytes()?));
        }
        let ret_type = alloc_code_slice(r.bytes()?);
        spec_texts.push(crate::type_table::SpecTextEntry {
            full_spec,
            compact_sig,
            arg_types: args.into_boxed_slice(),
            ret_type,
        });
    }

    let ss_len = r.len()?;
    let mut struct_shapes = Vec::with_capacity(ss_len);
    for _ in 0..ss_len {
        let name_atom = r.u32()?;
        let nk = r.len_elems(4)?;
        let mut keys = Vec::with_capacity(nk);
        for _ in 0..nk {
            keys.push(r.u32()?);
        }
        let root_lit_idx = r.u32()?;
        struct_shapes.push(crate::type_table::StructShapeHint {
            name_atom,
            sorted_key_atoms: alloc_code_slice(&keys),
            root_lit_idx,
        });
    }

    let av_len = r.len_elems(14)?;
    let mut adt_variants = Vec::with_capacity(av_len);
    for _ in 0..av_len {
        adt_variants.push(crate::type_table::AdtVariantHint {
            type_name_atom: r.u32()?,
            tag_atom: r.u32()?,
            field_arity: r.u16()?,
            field_offset: r.u32()?,
        });
    }

    let aft_len = r.len_elems(29)?;
    let mut adt_field_types = Vec::with_capacity(aft_len);
    for _ in 0..aft_len {
        adt_field_types.push(decode_param_summary(r)?);
    }

    let ti_len = r.len()?;
    let mut typed_imports = Vec::with_capacity(ti_len);
    for _ in 0..ti_len {
        typed_imports.push(crate::type_table::TypedImportContract {
            mod_atom: r.u32()?,
            fun_atom: r.u32()?,
            arity: r.u8()?,
            caller_fun_atom: r.u32()?,
            caller_arity: r.u8()?,
            sig_fingerprint: r.u64()?,
            mod_name: alloc_code_slice(r.bytes()?),
            fun_name: alloc_code_slice(r.bytes()?),
            caller_fun_name: alloc_code_slice(r.bytes()?),
            expected_sig: alloc_code_slice(r.bytes()?),
        });
    }

    let db_len = r.len()?;
    let mut declared_behaviours = Vec::with_capacity(db_len);
    for _ in 0..db_len {
        let ba = r.u32()?;
        let bn = alloc_code_slice(r.bytes()?);
        declared_behaviours.push((ba, bn));
    }

    let be_len = r.len_elems(8)?;
    let mut behaviour_exports = Vec::with_capacity(be_len);
    for _ in 0..be_len {
        behaviour_exports.push((r.u32()?, r.u32()?));
    }

    let cb_len = r.len_elems(12)?;
    let mut callbacks = Vec::with_capacity(cb_len);
    for _ in 0..cb_len {
        callbacks.push(crate::type_table::CallbackEntry {
            fun_atom: r.u32()?,
            arity: r.u8()?,
            is_optional: r.bool()?,
            ret_tags: crate::type_table::TypeTagBits(r.u16()?),
            fun_name_idx: r.u32()?,
        });
    }

    let str_len = r.len()?;
    let mut strings = Vec::with_capacity(str_len);
    for _ in 0..str_len {
        strings.push(alloc_code_slice(r.bytes()?));
    }

    let module_spec_verified = if r.remaining() == 0 {
        None
    } else {
        match r.u8()? {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            other => return Err(format!("invalid module_spec_verified tag {other}")),
        }
    };

    let mut lazy = crate::type_table::LazyTypeTable::ready(crate::type_table::ModuleTypeTable {
        module_name,
        functions: alloc_code_slice(&functions),
        param_types: alloc_code_slice(&param_types),
        spec_texts: into_code_box(spec_texts),
        struct_shapes: into_code_box(struct_shapes),
        adt_variants: alloc_code_slice(&adt_variants),
        adt_field_types: alloc_code_slice(&adt_field_types),
        typed_imports: into_code_box(typed_imports),
        declared_behaviours: into_code_box(declared_behaviours),
        behaviour_exports: alloc_code_slice(&behaviour_exports),
        callbacks: alloc_code_slice(&callbacks),
        strings: into_code_box(strings),
    });
    lazy.module_spec_verified = module_spec_verified;
    Ok(lazy)
}

/// Decodes metadata and attaches its pre-lowered instruction and literal backing.
///
/// Supply all three inputs from the same boot image. Metadata refers to PCs
/// in `insns` and to VM-relative coordinates in `literal_pool`. The caller
/// supplies this association.
///
/// The decoder checks framing and the per-function JIT slot count (rejected
/// above the function-table length, one synthetic slot on restore); cross
/// table references (PCs, literal indices, atom ids) and `x_regs_needed`
/// are trusted from that same image.
pub fn decode_module_meta(
    insns: CodeSlice<Insn>,
    meta_bytes: &[u8],
    literal_pool: dreamvm_core_heap::literal_pool::LiteralSnapshot,
) -> Result<CodeModule, String> {
    let mut r = Reader::new(meta_bytes);
    if r.take(8)? != SNAP_MOD_MAGIC {
        return Err("invalid CodeModule snapshot magic".to_owned());
    }
    let name_atom = r.u32()?;
    let flags_val = r.u8()?;
    let on_load_entry_pc = r.opt_u32()?;
    let literal_block = r.opt_u32()?.map(|b| b as usize);

    let root_lits_len = r.len_elems(8)?;
    let mut root_lits = Vec::with_capacity(root_lits_len);
    for _ in 0..root_lits_len {
        root_lits.push(RawWord(r.u64()?));
    }

    let jt_len = r.len_elems(9)?;
    let mut jump_tables = Vec::with_capacity_in(
        jt_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..jt_len {
        let tag = r.u8()?;
        let jt = match tag {
            0 => {
                let min_val = r.i64()?;
                let fail_pc = r.u32()?;
                let n = r.len_elems(4)?;
                let mut targets = Vec::with_capacity(n);
                for _ in 0..n {
                    targets.push(r.u32()?);
                }
                JumpTableDesc::DenseInt {
                    min_val,
                    targets: alloc_code_slice(&targets),
                    fail_pc,
                }
            }
            1 => {
                let fail_pc = r.u32()?;
                let nk = r.len_elems(8)?;
                let mut keys = Vec::with_capacity(nk);
                for _ in 0..nk {
                    keys.push(RawWord(r.u64()?));
                }
                let nt = r.len_elems(4)?;
                let mut targets = Vec::with_capacity(nt);
                for _ in 0..nt {
                    targets.push(r.u32()?);
                }
                JumpTableDesc::SortedWord {
                    keys: alloc_code_slice(&keys),
                    targets: alloc_code_slice(&targets),
                    fail_pc,
                }
            }
            2 => {
                let fail_pc = r.u32()?;
                let na = r.len_elems(4)?;
                let mut arities = Vec::with_capacity(na);
                for _ in 0..na {
                    arities.push(r.u32()?);
                }
                let nt = r.len_elems(4)?;
                let mut targets = Vec::with_capacity(nt);
                for _ in 0..nt {
                    targets.push(r.u32()?);
                }
                JumpTableDesc::TupleArity {
                    arities: alloc_code_slice(&arities),
                    targets: alloc_code_slice(&targets),
                    fail_pc,
                }
            }
            3 => {
                let fail_pc = r.u32()?;
                let nk = r.len_elems(2)?;
                let mut keys = Vec::with_capacity(nk);
                for _ in 0..nk {
                    keys.push(Op16(r.u16()?));
                }
                let nt = r.len_elems(4)?;
                let mut targets = Vec::with_capacity(nt);
                for _ in 0..nt {
                    targets.push(r.u32()?);
                }
                JumpTableDesc::LinearLiteral {
                    keys: alloc_code_slice(&keys),
                    targets: alloc_code_slice(&targets),
                    fail_pc,
                }
            }
            _ => return Err(format!("invalid JumpTableDesc tag {tag}")),
        };
        jump_tables.push(jt);
    }

    let rm_len = r.len_elems(4)?;
    let mut rm_slots = Vec::with_capacity(rm_len);
    for _ in 0..rm_len {
        rm_slots.push(r.u32()?);
    }

    let export_ics_len = r.u32()? as usize;
    if export_ics_len > insns.len() {
        return Err(format!(
            "export_ics_len ({export_ics_len}) exceeds insns_len ({})",
            insns.len()
        ));
    }
    let map_key_ics_len = r.len_elems(4)?;
    let mut map_key_atoms = Vec::with_capacity(map_key_ics_len);
    for _ in 0..map_key_ics_len {
        map_key_atoms.push(r.u32()?);
    }
    let bif_ics_len = r.len_elems(8)?;
    let mut bif_ic_names = Vec::with_capacity(bif_ics_len);
    for _ in 0..bif_ics_len {
        bif_ic_names.push(r.u64()?);
    }

    let fn_len = r.len_elems(14)?;
    let mut functions = Vec::with_capacity(fn_len);
    for _ in 0..fn_len {
        functions.push(FunctionDesc {
            fun_atom: r.u32()?,
            arity: r.u8()?,
            is_exported: r.bool()?,
            func_info_pc: r.u32()?,
            entry_pc: r.u32()?,
        });
    }

    let exp_len = r.len_elems(9)?;
    let mut exports = HashMap::with_capacity(exp_len);
    for _ in 0..exp_len {
        let fa = r.u32()?;
        let ar = r.u8()?;
        let pc = r.u32()?;
        if exports.insert((fa, ar), pc).is_some() {
            return Err(format!(
                "duplicate export key ({fa}, {ar}) in module snapshot"
            ));
        }
    }

    let ec_len = r.len_elems(17)?;
    let mut ext_calls = Vec::with_capacity(ec_len);
    for _ in 0..ec_len {
        ext_calls.push(ExtCallDesc {
            mod_atom: r.u32()?,
            fun_atom: r.u32()?,
            arity: r.u8()?,
            export_ic_idx: r.u32()?,
            bif_ic_idx: r.u32()?,
        });
    }

    let eci_len = r.len()?;
    let mut ext_call_inline_kinds = Vec::with_capacity(eci_len);
    for _ in 0..eci_len {
        ext_call_inline_kinds.push(u8_to_ext_inline(r.u8()?)?);
    }

    let ith_len = r.len_elems(2)?;
    let mut insn_type_hints = Vec::with_capacity(ith_len);
    for _ in 0..ith_len {
        insn_type_hints.push(InsnTypeHints {
            a: RegTypeHint(r.u8()?),
            b: RegTypeHint(r.u8()?),
        });
    }

    let bs_len = r.len_elems(26)?;
    let mut bif_sites = Vec::with_capacity(bs_len);
    for _ in 0..bs_len {
        bif_sites.push(BifSiteDesc {
            mod_atom: r.u32()?,
            fun_atom: r.u32()?,
            arity: r.u8()?,
            live: r.u8()?,
            dst: Reg16(r.u16()?),
            fail_pc: r.u32()?,
            args: [Op16(r.u16()?), Op16(r.u16()?), Op16(r.u16()?)],
            bif_ic_idx: r.u32()?,
        });
    }

    let bik_len = r.len()?;
    let mut bif_inline_kinds = Vec::with_capacity(bik_len);
    for _ in 0..bik_len {
        bif_inline_kinds.push(u8_to_inline_bif(r.u8()?)?);
    }

    let tt_len = r.len()?;
    let mut tagged_tuples = Vec::with_capacity(tt_len);
    for _ in 0..tt_len {
        tagged_tuples.push(TaggedTupleDesc {
            fail_pc: r.u32()?,
            arity: r.u32()?,
            tag_atom: r.u32()?,
        });
    }

    let tb_len = r.len()?;
    let mut tuple_builds = Vec::with_capacity_in(
        tb_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..tb_len {
        let n = r.len()?;
        let mut elems = Vec::with_capacity(n);
        for _ in 0..n {
            elems.push(Op16(r.u16()?));
        }
        tuple_builds.push(TupleBuildDesc {
            elems: alloc_code_slice(&elems),
        });
    }

    let ur_len = r.len()?;
    let mut update_records = Vec::with_capacity_in(
        ur_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..ur_len {
        let size = r.u32()?;
        let src = Op16(r.u16()?);
        let n = r.len()?;
        let mut updates = Vec::with_capacity(n);
        for _ in 0..n {
            updates.push((r.u32()?, Op16(r.u16()?)));
        }
        update_records.push(UpdateRecordDesc {
            size,
            src,
            updates: alloc_code_slice(&updates),
        });
    }

    let lam_len = r.len()?;
    let mut lambdas = Vec::with_capacity(lam_len);
    for _ in 0..lam_len {
        lambdas.push(LambdaDesc {
            fun_atom: r.u32()?,
            arity: r.u8()?,
            num_free: r.u16()?,
            entry_pc: r.u32()?,
            index: r.u32()?,
            old_index: r.u32()?,
            old_uniq: r.u32()?,
        });
    }

    let mf_len = r.len()?;
    let mut make_funs = Vec::with_capacity_in(
        mf_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..mf_len {
        let lambda_idx = r.u32()?;
        let n = r.len()?;
        let mut env = Vec::with_capacity(n);
        for _ in 0..n {
            env.push(Op16(r.u16()?));
        }
        make_funs.push(MakeFunDesc {
            lambda_idx,
            env: alloc_code_slice(&env),
        });
    }

    let mo_len = r.len()?;
    let mut map_ops = Vec::with_capacity_in(
        mo_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..mo_len {
        let fail_pc = r.u32()?;
        let src = Op16(r.u16()?);
        let literal_key_tuple = if r.bool()? {
            Some(RawWord(r.u64()?))
        } else {
            None
        };
        let n = r.len()?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push((Op16(r.u16()?), r.u16()?, r.u32()?));
        }
        map_ops.push(MapOpDesc {
            fail_pc,
            src,
            literal_key_tuple,
            entries: alloc_code_slice(&entries),
        });
    }

    let bsb_len = r.len()?;
    let mut bs_binaries = Vec::with_capacity(bsb_len);
    for _ in 0..bsb_len {
        bs_binaries.push(BsBinaryDesc {
            fail_pc: r.u32()?,
            ctx: Op16(r.u16()?),
            size: Op16(r.u16()?),
            unit: r.u8()?,
            size_all: r.bool()?,
            preserve_pos: r.bool()?,
            dst: Reg16(r.u16()?),
        });
    }

    let bst_len = r.len()?;
    let mut bs_tails = Vec::with_capacity(bst_len);
    for _ in 0..bst_len {
        bs_tails.push(BsTailDesc {
            fail_pc: r.u32()?,
            ctx: Op16(r.u16()?),
            bits: r.u64()?,
            unit: r.u32()?,
            exact: r.bool()?,
        });
    }

    let bsg_len = r.len()?;
    let mut bsg_vec = Vec::with_capacity_in(
        bsg_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..bsg_len {
        let fail_pc = r.u32()?;
        let op = match r.u8()? {
            0 => BsGeneralOp::Int {
                ctx: Op16(r.u16()?),
                size_units: Op16(r.u16()?),
                unit: r.u8()?,
                signed: r.bool()?,
                little: r.bool()?,
                dst: Reg16(r.u16()?),
            },
            1 => BsGeneralOp::Float {
                ctx: Op16(r.u16()?),
                size_units: Op16(r.u16()?),
                unit: r.u8()?,
                little: r.bool()?,
                dst: Reg16(r.u16()?),
            },
            2 => BsGeneralOp::Utf8 {
                ctx: Op16(r.u16()?),
                dst: r.opt_reg16()?,
            },
            3 => BsGeneralOp::Utf16 {
                ctx: Op16(r.u16()?),
                little: r.bool()?,
                dst: r.opt_reg16()?,
            },
            4 => BsGeneralOp::Utf32 {
                ctx: Op16(r.u16()?),
                little: r.bool()?,
                dst: r.opt_reg16()?,
            },
            5 => BsGeneralOp::Skip {
                ctx: Op16(r.u16()?),
                size_units: Op16(r.u16()?),
                unit: r.u32()?,
            },
            6 => BsGeneralOp::EqBits {
                ctx: Op16(r.u16()?),
                bits: r.u64()?,
                value: r.i64()?,
            },
            7 => BsGeneralOp::MatchString {
                ctx: Op16(r.u16()?),
                bits: r.u32()?,
                bytes: alloc_code_slice(r.bytes()?),
            },
            8 => BsGeneralOp::NeverMatches,
            other => return Err(format!("invalid BsGeneralOp tag {other}")),
        };
        bsg_vec.push(BsGeneralDesc { fail_pc, op });
    }

    let bsc_len = r.len()?;
    let mut bsc_vec = Vec::with_capacity_in(
        bsc_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..bsc_len {
        let fail_pc = r.u32()?;
        let dst = Reg16(r.u16()?);
        let alloc_words = r.u32()?;
        let ns = r.len()?;
        let mut segs = Vec::with_capacity_in(
            ns,
            dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
        );
        for _ in 0..ns {
            let op = match r.u8()? {
                0 => BsCreateSegOp::Integer {
                    seg: r.u32()?,
                    flags: r.u8()?,
                    unit: r.u16()?,
                    size: Op16(r.u16()?),
                    value: Op16(r.u16()?),
                },
                1 => BsCreateSegOp::Float {
                    seg: r.u32()?,
                    flags: r.u8()?,
                    unit: r.u16()?,
                    size: Op16(r.u16()?),
                    value: Op16(r.u16()?),
                },
                2 => BsCreateSegOp::Utf8 {
                    seg: r.u32()?,
                    value: Op16(r.u16()?),
                },
                3 => BsCreateSegOp::Utf16 {
                    seg: r.u32()?,
                    flags: r.u8()?,
                    value: Op16(r.u16()?),
                },
                4 => BsCreateSegOp::Utf32 {
                    seg: r.u32()?,
                    flags: r.u8()?,
                    value: Op16(r.u16()?),
                },
                5 => BsCreateSegOp::Binary {
                    seg: r.u32()?,
                    unit: r.u16()?,
                    size: r.opt_op16()?,
                    value: Op16(r.u16()?),
                },
                6 => BsCreateSegOp::String {
                    seg: r.u32()?,
                    bytes: alloc_code_slice(r.bytes()?),
                },
                7 => BsCreateSegOp::Append {
                    seg: r.u32()?,
                    unit: r.u16()?,
                    private: r.bool()?,
                    value: Op16(r.u16()?),
                },
                other => return Err(format!("invalid BsCreateSegOp tag {other}")),
            };
            segs.push(op);
        }
        bsc_vec.push(BsCreateBinDesc {
            fail_pc,
            dst,
            alloc_words,
            segs: segs.into_boxed_slice(),
        });
    }

    let rd_len = r.len()?;
    let mut rd_vec = Vec::with_capacity_in(
        rd_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..rd_len {
        let rname = r.u32()?;
        let is_exp = r.bool()?;
        let keys_lit_word = RawWord(r.u64()?);
        let nf = r.len()?;
        let mut fields = Vec::with_capacity(nf);
        for _ in 0..nf {
            fields.push((r.u32()?, r.opt_op16()?));
        }
        rd_vec.push(RecordDefDesc {
            name_atom: rname,
            is_exported: is_exp,
            keys_lit_word,
            fields: alloc_code_slice(&fields),
        });
    }

    let nro_len = r.len()?;
    let mut nro_vec = Vec::with_capacity_in(
        nro_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..nro_len {
        let op = match r.u8()? {
            0 => {
                let fail_pc = r.u32()?;
                let id = Op16(r.u16()?);
                let src = Op16(r.u16()?);
                let dst = Reg16(r.u16()?);
                let nu = r.len()?;
                let mut updates = Vec::with_capacity(nu);
                for _ in 0..nu {
                    updates.push((r.u32()?, Op16(r.u16()?)));
                }
                NativeRecordOp::Put {
                    fail_pc,
                    id,
                    src,
                    dst,
                    updates: alloc_code_slice(&updates),
                }
            }
            1 => {
                let fail_pc = r.u32()?;
                let src = Op16(r.u16()?);
                let ne = r.len()?;
                let mut elems = Vec::with_capacity(ne);
                for _ in 0..ne {
                    elems.push((r.u32()?, Reg16(r.u16()?)));
                }
                NativeRecordOp::GetElements {
                    fail_pc,
                    src,
                    elems: alloc_code_slice(&elems),
                }
            }
            2 => NativeRecordOp::GetField {
                fail_pc: r.u32()?,
                src: Op16(r.u16()?),
                id: Op16(r.u16()?),
                field_atom: r.u32()?,
                dst: Reg16(r.u16()?),
            },
            3 => NativeRecordOp::IsNativeRecord {
                fail_pc: r.u32()?,
                src: Op16(r.u16()?),
                target: if r.bool()? {
                    Some((r.u32()?, r.u32()?))
                } else {
                    None
                },
            },
            4 => NativeRecordOp::IsAccessible {
                fail_pc: r.u32()?,
                src: Op16(r.u16()?),
                external_only: r.bool()?,
            },
            other => return Err(format!("invalid NativeRecordOp tag {other}")),
        };
        nro_vec.push(op);
    }

    let stub_len = r.len_elems(17)?;
    let mut nif_stub_entries = Vec::with_capacity(stub_len);
    for _ in 0..stub_len {
        nif_stub_entries.push(crate::NifStubEntry {
            pc: r.u32()?,
            fun_atom: r.u32()?,
            arity: r.u8()?,
            original: Insn(r.u64()?),
        });
    }

    let md5: [u8; 16] = r.array()?;
    let fun_entry_id = r.u32()?;
    let raw_sha256: [u8; 32] = r.array()?;
    let attributes_lit = RawWord(r.u64()?);
    let compile_info_lit = RawWord(r.u64()?);
    let has_debug_table = r.bool()?;
    let line_breakpoints_instrumented = r.bool()?;

    let dls_len = r.len()?;
    let mut dls = Vec::with_capacity(dls_len);
    for _ in 0..dls_len {
        dls.push(DebugLineSite {
            pc: r.u32()?,
            line: r.u32()?,
        });
    }
    let debug_info_lit = RawWord(r.u64()?);

    let ltr_len = r.len()?;
    let mut lit_table_roots = Vec::with_capacity(ltr_len);
    for _ in 0..ltr_len {
        lit_table_roots.push(RawWord(r.u64()?));
    }

    let imp_len = r.len()?;
    let mut imports_table = Vec::with_capacity(imp_len);
    for _ in 0..imp_len {
        imports_table.push(ImportDesc {
            mod_atom: r.u32()?,
            fun_atom: r.u32()?,
            arity: r.u32()?,
        });
    }

    let expt_len = r.len()?;
    let mut exports_table = Vec::with_capacity(expt_len);
    for _ in 0..expt_len {
        exports_table.push(FunLabelDesc {
            fun_atom: r.u32()?,
            arity: r.u32()?,
            label: r.u32()?,
            entry_pc: r.u32()?,
        });
    }

    let loct_len = r.len()?;
    let mut locals_table = Vec::with_capacity(loct_len);
    for _ in 0..loct_len {
        locals_table.push(FunLabelDesc {
            fun_atom: r.u32()?,
            arity: r.u32()?,
            label: r.u32()?,
            entry_pc: r.u32()?,
        });
    }

    let df_len = r.len()?;
    let mut disasm_functions = Vec::with_capacity(df_len);
    for _ in 0..df_len {
        disasm_functions.push(DisasmFunDesc {
            fun_atom: r.u32()?,
            arity: r.u32()?,
            entry_label: r.u32()?,
            raw_insn_count: r.u32()?,
        });
    }

    let lf_len = r.len()?;
    let mut line_files = Vec::with_capacity_in(
        lf_len,
        dreamvm_core_heap::OriginAlloc::<dreamvm_core_heap::Code>::new(),
    );
    for _ in 0..lf_len {
        line_files.push(alloc_code_slice(r.bytes()?));
    }

    let ls_len = r.len_elems(10)?;
    let mut line_spans = Vec::with_capacity(ls_len);
    for _ in 0..ls_len {
        line_spans.push(LineSpanEntry {
            pc: r.u32()?,
            file_idx: r.u16()?,
            line: r.u32()?,
        });
    }

    let raw_fjs_len = r.u32()? as usize;
    let max_fjs_len = functions.len().max(1);
    if raw_fjs_len > max_fjs_len {
        return Err(format!(
            "fjs_len ({raw_fjs_len}) exceeds funcs_len ({max_fjs_len})"
        ));
    }
    let fjs_len = raw_fjs_len.max(1);
    let ic_count = r.u32()? as usize;
    let x_regs_needed = r.u32()?;
    let type_table = decode_type_table(&mut r)?;
    if r.remaining() != 0 {
        return Err(format!(
            "{} trailing bytes after module snapshot metadata",
            r.remaining()
        ));
    }

    Ok(CodeModule {
        name_atom,
        flags: AtomicU8::new(flags_val),
        on_load_entry_pc,
        insns,
        literal_pool,
        literal_block,
        root_literals: alloc_code_slice(&root_lits),
        jump_tables,
        recv_markers: RecvMarkerTable::new(&rm_slots),
        export_ics: alloc_code_vec_with(export_ics_len, |_| ExportIC::new()),
        map_key_ics: alloc_code_vec_with(map_key_ics_len, |i| MapKeyIC::new(map_key_atoms[i])),
        bif_ics: alloc_code_vec_with(bif_ics_len, |i| BifIC::new(bif_ic_names[i])),
        functions: alloc_code_slice(&functions),
        exports,
        ext_calls: alloc_code_slice(&ext_calls),
        ext_call_inline_kinds: alloc_code_slice(&ext_call_inline_kinds),
        insn_type_hints: alloc_code_slice(&insn_type_hints),
        bif_sites: alloc_code_slice(&bif_sites),
        bif_inline_kinds: alloc_code_slice(&bif_inline_kinds),
        tagged_tuples: alloc_code_slice(&tagged_tuples),
        tuple_builds,
        update_records,
        lambdas: alloc_code_slice(&lambdas),
        make_funs,
        map_ops,
        bs_binaries: alloc_code_slice(&bs_binaries),
        bs_tails: alloc_code_slice(&bs_tails),
        bs_generals: bsg_vec.into_boxed_slice(),
        bs_creates: bsc_vec.into_boxed_slice(),
        record_defs: rd_vec.into_boxed_slice(),
        native_record_ops: nro_vec.into_boxed_slice(),
        nif_stub_entries: alloc_code_slice(&nif_stub_entries),
        md5,
        fun_entry_id,
        raw_sha256,
        attributes_lit,
        compile_info_lit,
        has_debug_table,
        line_breakpoints_instrumented,
        debug_line_sites: alloc_code_slice(&dls),
        cow_line_debug: false,
        cow_line_sites: alloc_code_slice(&[]),
        debug_info_lit,
        coverage: None,
        lit_table_roots: alloc_code_slice(&lit_table_roots),
        imports_table: alloc_code_slice(&imports_table),
        exports_table: alloc_code_slice(&exports_table),
        locals_table: alloc_code_slice(&locals_table),
        disasm_functions: alloc_code_slice(&disasm_functions),
        line_files: line_files.into_boxed_slice(),
        line_spans: alloc_code_slice(&line_spans),
        type_table,
        func_jit_slots: alloc_code_vec_with(fjs_len, |_| FuncJitSlot::new()),
        func_fast_rx_ptrs: alloc_code_vec_with(fjs_len, |_| AtomicU64::new(0)),
        func_jit_keepalives: alloc_code_vec_with(fjs_len, |_| std::sync::OnceLock::new()),
        pending_func_tierup: AtomicU32::new(u32::MAX),
        module_rx_entry_ptr: AtomicU64::new(0),
        jit_keepalive: std::sync::OnceLock::new(),
        whole_module_claim: core::sync::atomic::AtomicU8::new(crate::WHOLE_MODULE_IDLE),
        jit_state: std::sync::Mutex::default(),
        instance_id: crate::next_code_module_instance_id(),
        ic_count,
        x_regs_needed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_rejects_duplicate_export_keys() {
        let mut module = CodeModule::new(
            1,
            &[Insn::ret(0), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        );
        let fun = 42_u32;
        module.exports.insert((fun, 0), 0);
        module.exports.insert((fun, 1), 1);
        let mut meta = encode_module_meta(&module);
        let decoded =
            decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone()).unwrap();
        assert_eq!(decoded.exports, module.exports);

        // Change the second record's arity, leaving its function and PC unchanged.
        let record = [fun.to_le_bytes().as_slice(), &[1], &1_u32.to_le_bytes()].concat();
        let start = meta
            .windows(record.len())
            .position(|w| w == record)
            .unwrap();
        meta[start + 4] = 0;
        assert_eq!(
            decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone()).err(),
            Some("duplicate export key (42, 0) in module snapshot".to_owned())
        );
    }

    #[test]
    fn snapshot_round_trips_the_declared_size_of_a_record_update() {
        let mut module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        module.update_records.push(UpdateRecordDesc {
            size: 4,
            src: Op16::x_reg(1),
            updates: alloc_code_slice(&[(2, Op16::x_reg(0)), (4, Op16::small_imm14(9))]),
        });
        let meta = encode_module_meta(&module);
        let decoded =
            decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone()).unwrap();
        let [desc] = &decoded.update_records[..] else {
            panic!("one record update");
        };
        assert_eq!(desc.size, 4);
        assert_eq!(desc.src, Op16::x_reg(1));
        assert_eq!(
            &*desc.updates,
            [(2, Op16::x_reg(0)), (4, Op16::small_imm14(9))]
        );
    }

    #[test]
    fn snapshot_admits_fixed_records_only_when_their_minimum_fits() {
        let mut module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        module.ext_calls = alloc_code_slice(&[ExtCallDesc {
            mod_atom: 0x0BAD_C0DE,
            fun_atom: 0x0DEF_ACED,
            arity: 7,
            export_ic_idx: 0,
            bif_ic_idx: 0,
        }]);
        let mut meta = encode_module_meta(&module);
        // Locate the fixed 17-byte external-call record; the 4 bytes before it
        // are the table count.
        let record: Vec<u8> = [
            0x0BAD_C0DE_u32.to_le_bytes().as_slice(),
            0x0DEF_ACED_u32.to_le_bytes().as_slice(),
            &[7],
            &0_u32.to_le_bytes(),
            &0_u32.to_le_bytes(),
        ]
        .concat();
        let record_pos = meta
            .windows(record.len())
            .position(|w| w == record)
            .expect("encoded external-call record present");
        let count_pos = record_pos - 4;
        let remaining_after_count = meta.len() - record_pos;
        assert!(remaining_after_count >= 17, "test buffer too small");

        // A count that passes the one-byte-per-entry minimum but cannot fit
        // the record's own 17-byte minimum must be refused by the admission
        // check before reserving capacity, not discovered as a mid-table
        // truncation.
        meta[count_pos..count_pos + 4]
            .copy_from_slice(&(remaining_after_count as u32).to_le_bytes());
        let error = decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone())
            .err()
            .expect("count above the record minimum must refuse");
        assert!(
            error.contains("exceeds remaining"),
            "expected the table-length admission error, got: {error}"
        );
    }

    #[test]
    fn a_restored_nif_stub_entry_runs_its_erlang_body_when_its_native_function_is_missing() {
        let body = Insn::ret(0);
        let self_call = Insn::pack_ri32(crate::Opcode::BCallExtOnly, 0, 1, 0);
        let mut module = CodeModule::new(
            1,
            &[self_call, self_call],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        );
        module.nif_stub_entries = alloc_code_slice(&[
            crate::NifStubEntry {
                pc: 0,
                fun_atom: 10,
                arity: 1,
                original: body,
            },
            crate::NifStubEntry {
                pc: 1,
                fun_atom: 11,
                arity: 1,
                original: body,
            },
        ]);
        let meta = encode_module_meta(&module);
        let mut restored =
            decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone()).unwrap();
        assert_eq!(restored.nif_stub_entries, module.nif_stub_entries);

        restored.unpatch_unlinked_nif_stubs(|fun_atom, _| fun_atom == 11);
        assert_eq!(restored.insns.as_ref(), [body, self_call]);
        assert_eq!(restored.nif_stub_entries.len(), 1);
        assert_eq!(restored.nif_stub_entries[0].fun_atom, 11);
    }

    #[test]
    fn snapshot_rejects_trailing_metadata_bytes() {
        let module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        let mut meta = encode_module_meta(&module);
        decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone()).unwrap();

        meta.extend_from_slice(&[0xAB; 3]);
        let error = decode_module_meta(module.insns.clone(), &meta, module.literal_pool.clone())
            .err()
            .expect("trailing bytes after the type-table suffix must be refused");
        assert!(
            error.contains("trailing bytes"),
            "expected the trailing-bytes error, got: {error}"
        );
    }

    #[test]
    fn snapshot_writer_checks_scalar_widths() {
        if usize::BITS <= u32::BITS {
            return;
        }
        let mut module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        let too_wide = u32::MAX as u64 + 1;
        let checks_width = |module: &CodeModule| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| encode_module_meta(module)))
                .is_err()
        };
        module.literal_block = Some(too_wide as usize);
        let checked_literal = checks_width(&module);
        module.literal_block = None;
        module.ic_count = too_wide as usize;
        let checked_ic_count = checks_width(&module);
        module.ic_count = 0;
        module.map_key_ics = alloc_code_vec_with(1, |_| {
            let mut ic = MapKeyIC::new(0);
            ic.atom_idx = too_wide;
            ic
        });
        assert_eq!(
            (checked_literal, checked_ic_count, checks_width(&module)),
            (true, true, true)
        );
    }

    #[test]
    fn snapshot_round_trips_module_spec_verified() {
        let mut module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        for flag in [None, Some(false), Some(true)] {
            module.type_table.module_spec_verified = flag;
            let meta = encode_module_meta(&module);
            let restored = decode_module_meta(
                module.insns.clone(),
                &meta,
                dreamvm_core_heap::literal_pool::LiteralSnapshot::empty(),
            )
            .unwrap();
            assert_eq!(restored.type_table.module_spec_verified, flag);
            assert_eq!(restored.is_spec_verified(None), flag == Some(true));
        }
    }
}

/// Exported module slot in a [`CodeServerBootSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootSlotEntry {
    pub mod_atom: u32,
    pub epoch: u64,
    pub curr_mod_id: Option<u32>,
    pub old_mod_id: Option<u32>,
}

/// Portable boot tables for [`crate::CodeServer`] at `before_listen`.
/// The boot image records current and old generations. On-load transactions,
/// retained purged lambda owners, debugger state, coverage, and native entries
/// are outside the boot image format.
#[derive(Clone)]
pub struct CodeServerBootSnapshot {
    pub epoch: u64,
    pub modules_by_id: Vec<Option<Arc<CodeModule>>>,
    pub module_atoms_by_id: Vec<u32>,
    pub slots: Vec<BootSlotEntry>,
    pub active_export_stubs: HashSet<(u32, u32, u8)>,
    pub fun_entries: Vec<((u32, [u8; 16]), u32)>,
    pub fun_identities: Vec<(u32, FunIdentity)>,
    pub retired_lambdas: Vec<(u32, Arc<crate::RetiredLambdas>)>,
    pub literal_words: Vec<RawWord>,
    pub literal_blocks: Vec<(usize, usize, Vec<ColdHandleId>)>,
    pub persistent_terms: Vec<PersistentSnapshotEntry>,
    pub app_env: Vec<(u64, DetachedRow, DetachedRow)>,
    pub started_apps: Vec<u32>,
    pub autoload_paths: Vec<(u32, String)>,
    pub autoload_handed_off: bool,
    pub autoload_kept: bool,
    pub code_server_started: bool,
    pub boot_started: bool,
    pub export_redirect: Option<ExportRedirect>,
    pub boot_init: Option<RawWord>,
    pub literal_area_collector: Option<RawWord>,
    /// The raw `erlang:system_flag(system_logger, _)` setting (`0` for the default).
    pub system_logger: u64,
    pub init_args: Vec<(String, Vec<Vec<String>>)>,
    pub plain_args: Vec<String>,
}

/// Prevalidated components for restoring a literal pool and code server.
pub struct CodeServerRestoreInput<'a> {
    pub epoch: u64,
    pub modules_by_id: &'a [Option<Arc<CodeModule>>],
    pub module_atoms_by_id: &'a [u32],
    pub slots: &'a [BootSlotEntry],
    pub active_export_stubs: &'a HashSet<(u32, u32, u8)>,
    pub fun_entries: &'a [((u32, [u8; 16]), u32)],
    pub fun_identities: &'a [(u32, FunIdentity)],
    pub retired_lambdas: &'a [(u32, Arc<crate::RetiredLambdas>)],
    pub literal_source: LiteralWordsSource,
    pub literal_blocks: Vec<(usize, usize, Arc<[ColdRef]>)>,
    pub persistent_terms: &'a [PersistentSnapshotEntry],
    pub app_env: Vec<(u64, DetachedRow, DetachedRow)>,
    pub started_apps: &'a [u32],
    pub autoload_paths: &'a [(u32, String)],
    pub autoload_handed_off: bool,
    pub autoload_kept: bool,
    pub code_server_started: bool,
    pub boot_started: bool,
    pub export_redirect: Option<ExportRedirect>,
    pub boot_init: Option<RawWord>,
    pub literal_area_collector: Option<RawWord>,
    /// The raw `erlang:system_flag(system_logger, _)` setting (`0` for the default).
    pub system_logger: u64,
    pub init_args: Vec<(String, Vec<Vec<String>>)>,
    pub plain_args: Vec<String>,
    /// When `true`, clones every module with [`CodeModule::clone_with_fresh_ics`]
    /// and clears its module-local literal snapshot. When `false`, reuses the
    /// module instances from the boot template.
    pub isolate_fresh_ics: bool,
}

impl CodeServerRestoreInput<'_> {
    /// Builds the restored literal pool by consuming this input's literal
    /// words and block data. The transfer is one-shot: a later call observes
    /// an empty source and builds an empty pool.
    pub fn build_literal_pool(&mut self) -> Arc<LiteralPool> {
        let src = core::mem::replace(
            &mut self.literal_source,
            LiteralWordsSource::Owned(Vec::new()),
        );
        let blocks = core::mem::take(&mut self.literal_blocks);
        Arc::new(LiteralPool::from_boot_snapshot(src, blocks))
    }
}
