//! Bounded selected ETF encoding over canonical owned terms.

use dreamvm_term::{
    DeferredMagicReferenceSave, FragmentBigIntSign, FunKind, OwnedTerm, OwnedTermBoundedVisitEvent,
    OwnedTermBoundedVisitor, OwnedTermFunHeader, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use erly_symbols::{Atom, Pid, Port, Ref};

use crate::EtfError;

const TAG_RECORD_EXT: u8 = 67;
const TAG_NEW_FLOAT_EXT: u8 = 70;
const TAG_BIT_BINARY_EXT: u8 = 77;
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_LARGE_TUPLE_EXT: u8 = 105;
const TAG_NIL_EXT: u8 = 106;
const TAG_LIST_EXT: u8 = 108;
const TAG_BINARY_EXT: u8 = 109;
const TAG_LARGE_BIG_EXT: u8 = 111;
const TAG_NEW_FUN_EXT: u8 = 112;
const TAG_EXPORT_EXT: u8 = 113;
const TAG_MAP_EXT: u8 = 116;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;
const TAG_V4_PORT_EXT: u8 = 120;

fn projection(reason: &'static str) -> EtfError {
    EtfError::OwnedTermProjection { reason }
}

fn storage(reason: &'static str) -> EtfError {
    EtfError::OwnedTermProjection { reason }
}

fn allocate_bytes(capacity: usize, reason: &'static str) -> Result<Vec<u8>, EtfError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(capacity)
        .map_err(|_| storage(reason))?;
    Ok(bytes)
}

fn atom_wire_len(atom: &Atom) -> Result<usize, EtfError> {
    let len = atom.as_bytes().len();
    let prefix: usize = if len <= u8::MAX as usize { 2 } else { 3 };
    u16::try_from(len).map_err(|_| EtfError::UnsupportedTermShape {
        reason: "atom exceeds the ETF u16 byte width",
    })?;
    prefix
        .checked_add(len)
        .ok_or_else(|| projection("atom wire length overflowed"))
}

fn write_atom(atom: &Atom, out: &mut Vec<u8>) -> Result<(), EtfError> {
    let bytes = atom.as_bytes();
    if let Ok(len) = u8::try_from(bytes.len()) {
        out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, len]);
    } else {
        let len = u16::try_from(bytes.len()).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "atom exceeds the ETF u16 byte width",
        })?;
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn pid_wire_len(pid: &Pid) -> Result<usize, EtfError> {
    atom_wire_len(pid.node())?
        .checked_add(13)
        .ok_or_else(|| projection("pid wire length overflowed"))
}

fn write_pid(pid: &Pid, out: &mut Vec<u8>) -> Result<(), EtfError> {
    out.push(TAG_NEW_PID_EXT);
    write_atom(pid.node(), out)?;
    out.extend_from_slice(&pid.id().to_be_bytes());
    out.extend_from_slice(&pid.serial().to_be_bytes());
    out.extend_from_slice(&pid.creation().to_be_bytes());
    Ok(())
}

fn port_wire_len(port: &Port) -> Result<usize, EtfError> {
    atom_wire_len(port.node())?
        .checked_add(13)
        .ok_or_else(|| projection("port wire length overflowed"))
}

fn write_port(port: &Port, out: &mut Vec<u8>) -> Result<(), EtfError> {
    out.push(TAG_V4_PORT_EXT);
    write_atom(port.node(), out)?;
    out.extend_from_slice(&port.id().to_be_bytes());
    out.extend_from_slice(&port.creation().to_be_bytes());
    Ok(())
}

fn ref_wire_len(reference: &Ref) -> Result<usize, EtfError> {
    u16::try_from(reference.ids().len()).map_err(|_| EtfError::UnsupportedTermShape {
        reason: "reference id count exceeds the ETF u16 width",
    })?;
    let ids = reference
        .ids()
        .len()
        .checked_mul(4)
        .ok_or_else(|| projection("reference wire length overflowed"))?;
    atom_wire_len(reference.node())?
        .checked_add(7)
        .and_then(|len| len.checked_add(ids))
        .ok_or_else(|| projection("reference wire length overflowed"))
}

fn write_ref(reference: &Ref, out: &mut Vec<u8>) -> Result<(), EtfError> {
    let count =
        u16::try_from(reference.ids().len()).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "reference id count exceeds the ETF u16 width",
        })?;
    out.push(TAG_NEWER_REFERENCE_EXT);
    out.extend_from_slice(&count.to_be_bytes());
    write_atom(reference.node(), out)?;
    out.extend_from_slice(&reference.creation().to_be_bytes());
    for word in reference.ids() {
        out.extend_from_slice(&word.to_be_bytes());
    }
    Ok(())
}

fn write_integer_field(value: i32, out: &mut Vec<u8>) {
    if let Ok(value) = u8::try_from(value) {
        out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, value]);
    } else {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

fn integer_field_len(value: i32) -> usize {
    if u8::try_from(value).is_ok() { 2 } else { 5 }
}

enum SelectedEtfFrame {
    Plain,
    LocalFun { header_chunk: usize, size_base: u32 },
}

enum SelectedEtfScalar {
    BigInt {
        header_chunk: usize,
        limb_count: usize,
        next_limb: usize,
        last_nonzero_byte: usize,
    },
    Binary {
        bit_len: u64,
        next_bit: u64,
    },
}

struct SelectedEtfChunkVisitor {
    chunks: Vec<Box<[u8]>>,
    frames: Vec<SelectedEtfFrame>,
    scalar: Option<SelectedEtfScalar>,
    total_len: u32,
    max_len: u32,
}

impl SelectedEtfChunkVisitor {
    fn new(max_len: usize) -> Self {
        Self {
            chunks: Vec::new(),
            frames: Vec::new(),
            scalar: None,
            total_len: 0,
            max_len: u32::try_from(max_len).unwrap_or(u32::MAX),
        }
    }

    fn admit_segment(&mut self, len: usize) -> Result<(), EtfError> {
        let len = u32::try_from(len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "one ETF segment exceeds the u32 wire width",
        })?;
        let total_len = self
            .total_len
            .checked_add(len)
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the u32 wire width",
            })?;
        if total_len > self.max_len {
            return Err(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the admitted wire budget",
            });
        }
        self.chunks
            .try_reserve(1)
            .map_err(|_| storage("ETF segment table allocation rejected"))?;
        Ok(())
    }

    fn admitted_vec(&mut self, capacity: usize, reason: &'static str) -> Result<Vec<u8>, EtfError> {
        self.admit_segment(capacity)?;
        allocate_bytes(capacity, reason)
    }

    fn admit_container(&mut self, segment_len: usize) -> Result<(), EtfError> {
        self.admit_segment(segment_len)?;
        self.frames
            .try_reserve(1)
            .map_err(|_| storage("ETF compound stack allocation rejected"))?;
        Ok(())
    }

    fn append(&mut self, bytes: Vec<u8>) -> Result<(), EtfError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let len = u32::try_from(bytes.len()).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "one ETF segment exceeds the u32 wire width",
        })?;
        let total_len = self
            .total_len
            .checked_add(len)
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the u32 wire width",
            })?;
        debug_assert!(total_len <= self.max_len);
        debug_assert!(self.chunks.len() < self.chunks.capacity());
        self.chunks.push(bytes.into_boxed_slice());
        self.total_len = total_len;
        Ok(())
    }

    fn push_frame(&mut self, frame: SelectedEtfFrame) -> Result<(), EtfError> {
        debug_assert!(self.frames.len() < self.frames.capacity());
        self.frames.push(frame);
        Ok(())
    }

    fn scalar_leaf(&mut self, bytes: &[u8]) -> Result<(), EtfError> {
        let mut out = self.admitted_vec(bytes.len(), "ETF scalar allocation rejected")?;
        out.extend_from_slice(bytes);
        self.append(out)
    }

    fn atom(&mut self, atom: Atom) -> Result<(), EtfError> {
        let mut out = self.admitted_vec(atom_wire_len(&atom)?, "ETF atom allocation rejected")?;
        write_atom(&atom, &mut out)?;
        self.append(out)
    }

    fn pid(&mut self, pid: dreamvm_term::Pid) -> Result<(), EtfError> {
        let pid = pid.to_erly();
        let mut out = self.admitted_vec(pid_wire_len(&pid)?, "ETF pid allocation rejected")?;
        write_pid(&pid, &mut out)?;
        self.append(out)
    }

    fn port(&mut self, port: dreamvm_term::Port) -> Result<(), EtfError> {
        let port = port.to_erly();
        let mut out = self.admitted_vec(port_wire_len(&port)?, "ETF port allocation rejected")?;
        write_port(&port, &mut out)?;
        self.append(out)
    }

    fn reference(&mut self, reference: dreamvm_term::Ref) -> Result<(), EtfError> {
        let reference = reference.to_erly();
        let mut out = self.admitted_vec(
            ref_wire_len(&reference)?,
            "ETF reference allocation rejected",
        )?;
        write_ref(&reference, &mut out)?;
        self.append(out)
    }

    fn begin_bigint(
        &mut self,
        sign: FragmentBigIntSign,
        limb_count: usize,
    ) -> Result<(), EtfError> {
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        limb_count
            .checked_mul(8)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "bignum magnitude exceeds the ETF u32 byte width",
            })?;
        let header_chunk = self.chunks.len();
        self.scalar_leaf(&[
            TAG_LARGE_BIG_EXT,
            0,
            0,
            0,
            0,
            u8::from(matches!(sign, FragmentBigIntSign::Negative)),
        ])?;
        self.scalar = Some(SelectedEtfScalar::BigInt {
            header_chunk,
            limb_count,
            next_limb: 0,
            last_nonzero_byte: 0,
        });
        Ok(())
    }

    fn bigint_limb(&mut self, limb: u64) -> Result<(), EtfError> {
        let output_len = {
            let Some(SelectedEtfScalar::BigInt {
                limb_count,
                next_limb,
                last_nonzero_byte,
                ..
            }) = self.scalar.as_mut()
            else {
                return Err(projection("bignum limb arrived outside a bignum"));
            };
            if *next_limb >= *limb_count {
                return Err(projection("bignum exceeded its admitted limb count"));
            }
            let significant = usize::try_from(8_u32 - limb.leading_zeros() / 8)
                .expect("one u64 has at most eight significant bytes");
            if limb != 0 {
                *last_nonzero_byte = *next_limb * 8 + significant;
            }
            *next_limb += 1;
            if *next_limb == *limb_count {
                if limb == 0 {
                    return Err(projection("bignum retained a zero high limb"));
                }
                significant
            } else {
                8
            }
        };
        let bytes = limb.to_le_bytes();
        self.scalar_leaf(&bytes[..output_len])
    }

    fn end_bigint(&mut self) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::BigInt {
            header_chunk,
            limb_count,
            next_limb,
            last_nonzero_byte,
        }) = self.scalar.take()
        else {
            return Err(projection("bignum ended outside a bignum"));
        };
        if next_limb != limb_count {
            return Err(projection("bignum ended before every limb"));
        }
        let digits =
            u32::try_from(last_nonzero_byte).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "bignum magnitude exceeds the ETF u32 byte width",
            })?;
        self.chunks[header_chunk][1..5].copy_from_slice(&digits.to_be_bytes());
        Ok(())
    }

    fn begin_binary(&mut self, bit_len: u64) -> Result<(), EtfError> {
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        let byte_len = bit_len.div_ceil(8);
        let byte_len = u32::try_from(byte_len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "binary exceeds the ETF u32 byte width",
        })?;
        let tail_bits = u8::try_from(bit_len % 8).expect("a byte remainder fits u8");
        let header_len = if tail_bits == 0 { 5 } else { 6 };
        let mut out = self.admitted_vec(header_len, "ETF binary header allocation rejected")?;
        if tail_bits == 0 {
            out.push(TAG_BINARY_EXT);
            out.extend_from_slice(&byte_len.to_be_bytes());
        } else {
            out.push(TAG_BIT_BINARY_EXT);
            out.extend_from_slice(&byte_len.to_be_bytes());
            out.push(tail_bits);
        }
        self.append(out)?;
        self.scalar = Some(SelectedEtfScalar::Binary {
            bit_len,
            next_bit: 0,
        });
        Ok(())
    }

    fn binary_chunk(&mut self, bits: u64, width: u8) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::Binary { bit_len, next_bit }) = self.scalar.as_ref() else {
            return Err(projection("binary chunk arrived outside a binary"));
        };
        if width == 0 || width > 64 || *next_bit % 8 != 0 {
            return Err(projection("binary chunk violated its bounded alignment"));
        }
        let next = next_bit
            .checked_add(u64::from(width))
            .filter(|next| *next <= *bit_len)
            .ok_or_else(|| projection("binary chunk exceeded its declared bit count"))?;
        let count = usize::from(width).div_ceil(8);
        let mut out = self.admitted_vec(count, "ETF binary segment allocation rejected")?;
        out.extend_from_slice(&bits.to_be_bytes()[..count]);
        let Some(SelectedEtfScalar::Binary { next_bit, .. }) = self.scalar.as_mut() else {
            unreachable!("binary scalar was retained during segment admission")
        };
        *next_bit = next;
        self.append(out)
    }

    fn end_binary(&mut self) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::Binary { bit_len, next_bit }) = self.scalar.take() else {
            return Err(projection("binary ended outside a binary"));
        };
        if next_bit != bit_len {
            return Err(projection("binary ended before every bit"));
        }
        Ok(())
    }

    fn begin_tuple(&mut self, arity: usize) -> Result<(), EtfError> {
        let header_len = if u8::try_from(arity).is_ok() { 2 } else { 5 };
        self.admit_container(header_len)?;
        let mut out = allocate_bytes(header_len, "ETF tuple header allocation rejected")?;
        if let Ok(arity) = u8::try_from(arity) {
            out.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, arity]);
        } else {
            let arity = u32::try_from(arity).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "tuple arity exceeds the ETF u32 width",
            })?;
            out.push(TAG_LARGE_TUPLE_EXT);
            out.extend_from_slice(&arity.to_be_bytes());
        }
        self.append(out)?;
        self.push_frame(SelectedEtfFrame::Plain)
    }

    fn begin_fun(&mut self, header: OwnedTermFunHeader) -> Result<(), EtfError> {
        let arity = u8::try_from(header.arity).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "fun arity exceeds the ETF u8 width",
        })?;
        if header.env_len > 255 {
            return Err(EtfError::UnsupportedTermShape {
                reason: "fun environment exceeds OTP's MAX_ARG limit",
            });
        }
        match header.kind {
            FunKind::External => {
                if header.env_len != 0 {
                    return Err(projection("external fun retained an environment"));
                }
                let capacity = atom_wire_len(&header.module)?
                    .checked_add(atom_wire_len(&header.function)?)
                    .and_then(|len| len.checked_add(3))
                    .ok_or_else(|| projection("external fun wire length overflowed"))?;
                self.admit_container(capacity)?;
                let mut out = allocate_bytes(capacity, "ETF export allocation rejected")?;
                out.push(TAG_EXPORT_EXT);
                write_atom(&header.module, &mut out)?;
                write_atom(&header.function, &mut out)?;
                out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, arity]);
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::Plain)
            }
            FunKind::Local => {
                let uniq = header.new_uniq.ok_or(EtfError::UnsupportedTermShape {
                    reason: "local fun has no 16-byte ETF uniq",
                })?;
                let creator = header.creator.ok_or(EtfError::UnsupportedTermShape {
                    reason: "local fun has no creator pid",
                })?;
                let creator = creator.to_erly();
                let capacity = atom_wire_len(&header.module)?
                    .checked_add(pid_wire_len(&creator)?)
                    .and_then(|len| len.checked_add(30))
                    .and_then(|len| len.checked_add(integer_field_len(header.old_index)))
                    .and_then(|len| len.checked_add(integer_field_len(header.old_uniq as i32)))
                    .ok_or_else(|| projection("local fun header length overflowed"))?;
                self.admit_container(capacity)?;
                let mut out = allocate_bytes(capacity, "ETF local fun header allocation rejected")?;
                out.push(TAG_NEW_FUN_EXT);
                out.extend_from_slice(&[0; 4]);
                out.push(arity);
                out.extend_from_slice(&uniq);
                out.extend_from_slice(&header.index.to_be_bytes());
                let env_len = u32::try_from(header.env_len).expect("MAX_ARG fits u32");
                out.extend_from_slice(&env_len.to_be_bytes());
                write_atom(&header.module, &mut out)?;
                write_integer_field(header.old_index, &mut out);
                write_integer_field(header.old_uniq as i32, &mut out);
                write_pid(&creator, &mut out)?;
                let header_chunk = self.chunks.len();
                let size_base =
                    self.total_len
                        .checked_add(1)
                        .ok_or(EtfError::UnsupportedTermShape {
                            reason: "local fun body exceeds the ETF u32 width",
                        })?;
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::LocalFun {
                    header_chunk,
                    size_base,
                })
            }
        }
    }

    fn begin_native_record(
        &mut self,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
    ) -> Result<(), EtfError> {
        let field_count =
            u32::try_from(field_count).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "native record field count exceeds the ETF u32 width",
            })?;
        let capacity = atom_wire_len(&module)?
            .checked_add(atom_wire_len(&name)?)
            .and_then(|len| len.checked_add(6))
            .ok_or_else(|| projection("native record header length overflowed"))?;
        self.admit_container(capacity)?;
        let mut out = allocate_bytes(capacity, "ETF native record header allocation rejected")?;
        out.push(TAG_RECORD_EXT);
        out.extend_from_slice(&field_count.to_be_bytes());
        out.push(u8::from(is_exported));
        write_atom(&module, &mut out)?;
        write_atom(&name, &mut out)?;
        self.append(out)?;
        self.push_frame(SelectedEtfFrame::Plain)
    }

    fn end_frame(&mut self) -> Result<(), EtfError> {
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| projection("ETF compound stream ended no container"))?;
        if let SelectedEtfFrame::LocalFun {
            header_chunk,
            size_base,
        } = frame
        {
            let size = self
                .total_len
                .checked_sub(size_base)
                .ok_or_else(|| projection("local fun size base moved"))?;
            self.chunks[header_chunk][1..5].copy_from_slice(&size.to_be_bytes());
        }
        Ok(())
    }

    fn finish(self) -> Result<Vec<Box<[u8]>>, EtfError> {
        if self.scalar.is_some() || !self.frames.is_empty() || self.chunks.is_empty() {
            return Err(projection(
                "ETF semantic stream did not close exactly one root",
            ));
        }
        Ok(self.chunks)
    }
}

impl OwnedTermBoundedVisitor for SelectedEtfChunkVisitor {
    type Error = EtfError;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Small(value) => {
                if let Ok(value) = u8::try_from(value) {
                    self.scalar_leaf(&[TAG_SMALL_INTEGER_EXT, value])
                } else if let Ok(value) = i32::try_from(value) {
                    let mut out = self.admitted_vec(5, "ETF integer allocation rejected")?;
                    out.push(TAG_INTEGER_EXT);
                    out.extend_from_slice(&value.to_be_bytes());
                    self.append(out)
                } else {
                    self.begin_bigint(
                        if value.is_negative() {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        },
                        1,
                    )?;
                    self.bigint_limb(value.unsigned_abs())?;
                    self.end_bigint()
                }
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => self.atom(atom),
            OwnedTermBoundedVisitEvent::Nil => self.scalar_leaf(&[TAG_NIL_EXT]),
            OwnedTermBoundedVisitEvent::Float(value) => {
                if !value.is_finite() {
                    return Err(EtfError::UnsupportedTermShape {
                        reason: "non-finite float cannot be encoded in ETF",
                    });
                }
                let mut out = self.admitted_vec(9, "ETF float allocation rejected")?;
                out.push(TAG_NEW_FLOAT_EXT);
                out.extend_from_slice(&value.to_bits().to_be_bytes());
                self.append(out)
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                self.begin_bigint(sign, limb_count)
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => self.bigint_limb(limb),
            OwnedTermBoundedVisitEvent::EndBigInt => self.end_bigint(),
            OwnedTermBoundedVisitEvent::Reference(reference) => self.reference(reference),
            OwnedTermBoundedVisitEvent::Port(port) => self.port(port),
            OwnedTermBoundedVisitEvent::Pid(pid) => self.pid(pid),
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => self.begin_binary(bit_len),
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => {
                self.binary_chunk(bits, width)
            }
            OwnedTermBoundedVisitEvent::EndBinary => self.end_binary(),
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin_tuple(arity),
            OwnedTermBoundedVisitEvent::BeginCons => {
                self.admit_container(5)?;
                let mut out = allocate_bytes(5, "ETF cons header allocation rejected")?;
                out.push(TAG_LIST_EXT);
                out.extend_from_slice(&1_u32.to_be_bytes());
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::Plain)
            }
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => {
                let pair_count =
                    u32::try_from(pair_count).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "map pair count exceeds the ETF u32 width",
                    })?;
                self.admit_container(5)?;
                let mut out = allocate_bytes(5, "ETF map header allocation rejected")?;
                out.push(TAG_MAP_EXT);
                out.extend_from_slice(&pair_count.to_be_bytes());
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::Plain)
            }
            OwnedTermBoundedVisitEvent::BeginFun(header) => self.begin_fun(header),
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => self.begin_native_record(module, name, is_exported, field_count),
            OwnedTermBoundedVisitEvent::NativeRecordField { atom, .. } => self.atom(atom),
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => Ok(()),
            OwnedTermBoundedVisitEvent::End => self.end_frame(),
        }
    }
}

/// One complete version-free ETF body plus its exact source owner.
#[doc(hidden)]
pub struct SelectedOwnedEtfTerm {
    source: OwnedTerm,
    chunks: Vec<Box<[u8]>>,
    deferred_magic: Vec<DeferredMagicReferenceSave>,
}

impl SelectedOwnedEtfTerm {
    /// Exact version-free ETF body length admitted before any segment was
    /// allocated.
    #[must_use]
    pub fn wire_len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.len()).sum()
    }

    /// Consume the terminal into the exact source, retained wire chunks, and
    /// still-unpublished MagicRef recovery hooks.
    pub fn into_parts(self) -> (OwnedTerm, Vec<Box<[u8]>>, Vec<DeferredMagicReferenceSave>) {
        (self.source, self.chunks, self.deferred_magic)
    }
}

/// Source-retaining work-bounded selected DREAM-to-ETF conversion.
#[doc(hidden)]
pub struct SelectedOwnedEtfEncodeSession {
    cursor: OwnedTermVisitCursor,
    visitor: SelectedEtfChunkVisitor,
}

/// One bounded selected ETF encode continuation outcome.
#[doc(hidden)]
pub enum SelectedOwnedEtfEncodeProgress {
    /// The exact source remains in this continuation.
    Pending {
        /// Retained conversion.
        session: SelectedOwnedEtfEncodeSession,
        /// Exact semantic work charged in this slice.
        work_charged: usize,
    },
    /// The current source task is unchanged until host-only cursor storage grows.
    NeedCapacity {
        /// Retained conversion.
        session: SelectedOwnedEtfEncodeSession,
        /// Exact semantic work charged before the capacity boundary.
        work_charged: usize,
        /// Required total cursor work capacity.
        required: usize,
    },
    /// The exact source and one complete segmented ETF body are ready.
    Ready {
        /// Source-retaining encoded body.
        encoded: SelectedOwnedEtfTerm,
        /// Exact semantic work charged in the final slice.
        work_charged: usize,
    },
    /// Conversion failed before publication and returned the exact source.
    Failed {
        /// Exact caller-supplied source.
        source: OwnedTerm,
        /// Typed ETF rejection.
        error: EtfError,
        /// Exact semantic work charged in the failing slice.
        work_charged: usize,
    },
}

impl SelectedOwnedEtfEncodeSession {
    /// Retain one exact source without projecting or allocating it.
    #[must_use]
    pub fn new(source: OwnedTerm) -> Self {
        Self::new_with_wire_limit(source, u32::MAX as usize)
    }

    /// Retain one exact source and reject the first segment which would exceed
    /// `max_wire_len` before allocating that segment.
    #[must_use]
    pub fn new_with_wire_limit(source: OwnedTerm, max_wire_len: usize) -> Self {
        Self {
            cursor: OwnedTermVisitCursor::new_with_deferred_magic(source),
            visitor: SelectedEtfChunkVisitor::new(max_wire_len),
        }
    }

    /// Grow host-only cursor storage between semantic leases.
    ///
    /// # Errors
    ///
    /// Returns [`OwnedTermVisitCursorCapacityRejection`] when the cursor cannot
    /// reserve `required` work entries. The session retains the exact source
    /// and remains available to the caller.
    pub fn reserve_work_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), OwnedTermVisitCursorCapacityRejection> {
        self.cursor.reserve_work_capacity(required)
    }

    /// Recover the exact retained source before publication.
    pub fn into_source(self) -> OwnedTerm {
        self.cursor.into_source()
    }

    /// Advance at most `work_budget` scalar chunks, container edges, or flags.
    #[must_use]
    pub fn resume(mut self, work_budget: usize) -> SelectedOwnedEtfEncodeProgress {
        match self.cursor.resume(&mut self.visitor, work_budget) {
            Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session: self,
                    work_charged,
                }
            }
            Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            }) => SelectedOwnedEtfEncodeProgress::NeedCapacity {
                session: self,
                work_charged,
                required,
            },
            Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                match self.visitor.finish() {
                    Ok(chunks) => {
                        let (source, deferred_magic) = self.cursor.into_source_and_deferred_magic();
                        SelectedOwnedEtfEncodeProgress::Ready {
                            encoded: SelectedOwnedEtfTerm {
                                source,
                                chunks,
                                deferred_magic,
                            },
                            work_charged,
                        }
                    }
                    Err(error) => SelectedOwnedEtfEncodeProgress::Failed {
                        source: self.cursor.into_source(),
                        error,
                        work_charged,
                    },
                }
            }
            Err(failure) => {
                let error = match failure.rejection {
                    OwnedTermVisitCursorRejection::Visitor(error) => error,
                    OwnedTermVisitCursorRejection::Resource => EtfError::UnsupportedTermShape {
                        reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
                    },
                    OwnedTermVisitCursorRejection::PrivateTerm => EtfError::UnsupportedTermShape {
                        reason: "private VM term cannot be encoded in ETF",
                    },
                    OwnedTermVisitCursorRejection::MagicReferenceSave(error) => {
                        EtfError::MagicReferenceSave(error)
                    }
                    OwnedTermVisitCursorRejection::Storage => EtfError::OwnedTermProjection {
                        reason: "bounded semantic cursor storage allocation rejected",
                    },
                    OwnedTermVisitCursorRejection::Projection => EtfError::OwnedTermProjection {
                        reason: "sealed owned graph projection rejected",
                    },
                    OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                        EtfError::OwnedTermProjection {
                            reason: "bounded ETF encode requires a positive work budget",
                        }
                    }
                    OwnedTermVisitCursorRejection::Terminal => EtfError::OwnedTermProjection {
                        reason: "completed bounded ETF encode was resumed",
                    },
                };
                SelectedOwnedEtfEncodeProgress::Failed {
                    source: self.cursor.into_source(),
                    error,
                    work_charged: failure.work_charged,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::{FragmentBigIntSign, OwnedTerm, OwnedTermBoundedVisitEvent};
    use erly_etf::{BigInt, Sign, Term};
    use erly_symbols::Atom;

    use super::{
        OwnedTermBoundedVisitor, SelectedEtfChunkVisitor, SelectedOwnedEtfEncodeProgress,
        SelectedOwnedEtfEncodeSession,
    };

    fn decode_chunks(chunks: Vec<Box<[u8]>>) -> Term {
        let len = 1 + chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        let mut bytes = Vec::with_capacity(len);
        bytes.push(131);
        for chunk in chunks {
            bytes.extend_from_slice(&chunk);
        }
        erly_etf::decode_with_prefix(&bytes).expect("segmented ETF body decodes")
    }

    #[test]
    fn session_preserves_capacity_boundary_and_failure_source() {
        let session =
            SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known("normal")));
        let SelectedOwnedEtfEncodeProgress::NeedCapacity {
            mut session,
            work_charged,
            required,
        } = session.resume(1)
        else {
            panic!("the first source task requires cursor capacity");
        };
        assert_eq!(work_charged, 0);
        session.reserve_work_capacity(required).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready {
            encoded,
            work_charged,
        } = session.resume(1)
        else {
            panic!("one admitted immediate completes in one work unit");
        };
        assert_eq!(work_charged, 1);
        let (source, chunks, saves) = encoded.into_parts();
        assert!(saves.is_empty());
        assert_eq!(decode_chunks(chunks), Term::Atom(Atom::known("normal")));
        drop(source);

        let failed = SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known(
            "retry_source",
        )))
        .resume(0);
        let SelectedOwnedEtfEncodeProgress::Failed {
            source,
            error: crate::EtfError::OwnedTermProjection { .. },
            work_charged: 0,
        } = failed
        else {
            panic!("an empty lease returns its exact source");
        };
        let mut resumed = SelectedOwnedEtfEncodeSession::new(source);
        resumed.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } = resumed.resume(1) else {
            panic!("the recovered source remains encodable");
        };
        let (_, chunks, _) = encoded.into_parts();
        assert_eq!(
            decode_chunks(chunks),
            Term::Atom(Atom::known("retry_source"))
        );
    }

    #[test]
    fn event_stream_encodes_nested_and_chunked_values_without_tree_completion() {
        let mut visitor = SelectedEtfChunkVisitor::new(u32::MAX as usize);
        let events = [
            OwnedTermBoundedVisitEvent::BeginTuple { arity: 3 },
            OwnedTermBoundedVisitEvent::BeginCons,
            OwnedTermBoundedVisitEvent::Small(1),
            OwnedTermBoundedVisitEvent::Nil,
            OwnedTermBoundedVisitEvent::End,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count: 1 },
            OwnedTermBoundedVisitEvent::Atom(Atom::known("answer")),
            OwnedTermBoundedVisitEvent::Small(42),
            OwnedTermBoundedVisitEvent::End,
            OwnedTermBoundedVisitEvent::BeginBigInt {
                sign: FragmentBigIntSign::Negative,
                limb_count: 2,
            },
            OwnedTermBoundedVisitEvent::BigIntLimb(9),
            OwnedTermBoundedVisitEvent::BigIntLimb(1),
            OwnedTermBoundedVisitEvent::EndBigInt,
            OwnedTermBoundedVisitEvent::End,
        ];
        for event in events {
            visitor.visit(event).unwrap();
        }
        assert_eq!(
            decode_chunks(visitor.finish().unwrap()),
            Term::Tuple(vec![
                Term::List {
                    elements: vec![Term::SmallInteger(1)],
                    tail: Box::new(Term::Nil),
                },
                Term::Map(vec![(
                    Term::Atom(Atom::known("answer")),
                    Term::SmallInteger(42),
                )]),
                Term::BigInt(BigInt {
                    sign: Sign::Negative,
                    digits: vec![9, 0, 0, 0, 0, 0, 0, 0, 1],
                }),
            ])
        );
    }

    #[test]
    fn deep_event_stream_advances_one_admitted_edge_at_a_time() {
        const DEPTH: usize = 1_024;
        let mut visitor = SelectedEtfChunkVisitor::new(u32::MAX as usize);
        for _ in 0..DEPTH {
            visitor
                .visit(OwnedTermBoundedVisitEvent::BeginCons)
                .unwrap();
            visitor.visit(OwnedTermBoundedVisitEvent::Small(1)).unwrap();
        }
        visitor.visit(OwnedTermBoundedVisitEvent::Nil).unwrap();
        for _ in 0..DEPTH {
            visitor.visit(OwnedTermBoundedVisitEvent::End).unwrap();
        }
        let chunks = visitor.finish().unwrap();
        assert_eq!(chunks.len(), DEPTH * 2 + 1);
        assert!(
            chunks.iter().all(|chunk| chunk.len() <= 5),
            "one event may allocate only its admitted scalar or container segment"
        );
    }

    #[test]
    fn wire_limit_rejects_before_the_crossing_segment_and_returns_source() {
        let mut session = SelectedOwnedEtfEncodeSession::new_with_wire_limit(
            OwnedTerm::portable_atom(Atom::known("normal")),
            7,
        );
        session.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Failed {
            source,
            error: crate::EtfError::UnsupportedTermShape { reason },
            work_charged,
        } = session.resume(1)
        else {
            panic!("the exact wire cap rejects the crossing atom segment");
        };
        assert_eq!(work_charged, 0, "a rejected segment is not committed work");
        assert_eq!(reason, "ETF term body exceeds the admitted wire budget");

        let mut session = SelectedOwnedEtfEncodeSession::new_with_wire_limit(source, 8);
        session.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } = session.resume(1) else {
            panic!("the exact returned source fits its exact wire length");
        };
        assert_eq!(encoded.wire_len(), 8);
        let (_, chunks, _) = encoded.into_parts();
        assert_eq!(decode_chunks(chunks), Term::Atom(Atom::known("normal")));
    }
}
