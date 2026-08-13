//! Direct ETF decoding into DREAM terms.
//!
//! The `binary_to_term` entry points use this decoder to avoid building an
//! intermediate `erly_etf::Term`. Distribution still uses [`crate::conv`]
//! because it must resolve connection-local atom-cache references first.
//! Validation follows OTP's `erts/emulator/beam/external.c` `dec_term` and
//! `decoded_size` paths. Containers are assembled by an explicit frame/value
//! machine, so wire nesting does not consume the Rust call stack.

use std::collections::HashSet;
use std::io::Read as _;
use std::sync::Arc;

use dreamvm_term::{
    AtomIndex, ExternalNodeLease, FunClosure, FunKind, Pid as DreamPid, ReprView, Term,
    VmIdentityDomain,
};
use erly_etf::DecodeError;
use erly_symbols::{Atom as ErlAtom, AtomError, ConstructionError, Pid, Port, Ref};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::EtfError;

// ETF version prefix byte.
const VERSION_BYTE: u8 = 131;

// The direct decoder is iterative. Keep its remaining-depth counter as a
// sentinel-backed integer rather than adding optional state to every build
// frame. Public finite limits are enforced by the structural scanner before
// this constructor runs.
const UNLIMITED_DEPTH: usize = usize::MAX;

// Maximum decompressed size for COMPRESSED terms, matching OTP's
// `dest_len > 32*1024*1024` guard and `erly_etf::decode`.
const MAX_COMPRESSED_DECODED: usize = 32 * 1024 * 1024;

// Maximum LARGE_BIG_EXT digit-byte count (65535 * 8 on 64-bit BEAM), matching
// OTP's `decoded_size` cap and `erly_etf::decode::LARGE_BIG_DIGIT_BYTE_CAP`.
const LARGE_BIG_DIGIT_BYTE_CAP: usize = 65535 * 8;

// Tag byte constants matching the OTP spec (mirrors `erly_etf::decode::tag`).
mod tag {
    pub const RECORD_EXT: u8 = 67;
    /// `ATOM_INTERNAL_REF2`, a 16-bit index into the node's atom table.
    pub const ATOM_INTERNAL_REF2: u8 = 73;
    /// `ATOM_INTERNAL_REF3`, a 24-bit index into the node's atom table.
    pub const ATOM_INTERNAL_REF3: u8 = 75;
    pub const COMPRESSED: u8 = 80;
    pub const ATOM_CACHE_REF: u8 = 82;
    pub const SMALL_INTEGER_EXT: u8 = 97;
    pub const INTEGER_EXT: u8 = 98;
    pub const FLOAT_EXT: u8 = 99;
    pub const REFERENCE_EXT: u8 = 101;
    pub const PORT_EXT: u8 = 102;
    pub const PID_EXT: u8 = 103;
    pub const SMALL_TUPLE_EXT: u8 = 104;
    pub const LARGE_TUPLE_EXT: u8 = 105;
    pub const NIL_EXT: u8 = 106;
    pub const STRING_EXT: u8 = 107;
    pub const LIST_EXT: u8 = 108;
    pub const BINARY_EXT: u8 = 109;
    pub const SMALL_BIG_EXT: u8 = 110;
    pub const LARGE_BIG_EXT: u8 = 111;
    pub const NEW_FUN_EXT: u8 = 112;
    pub const EXPORT_EXT: u8 = 113;
    pub const NEW_REFERENCE_EXT: u8 = 114;
    pub const SMALL_ATOM_EXT: u8 = 115;
    pub const FUN_EXT: u8 = 117;
    pub const ATOM_UTF8_EXT: u8 = 118;
    pub const SMALL_ATOM_UTF8_EXT: u8 = 119;
    pub const V4_PORT_EXT: u8 = 120;
    pub const LOCAL_EXT: u8 = 121;
    pub const BIT_BINARY_EXT: u8 = 77;
    pub const NEW_FLOAT_EXT: u8 = 70;
    pub const NEW_PID_EXT: u8 = 88;
    pub const NEW_PORT_EXT: u8 = 89;
    pub const NEWER_REFERENCE_EXT: u8 = 90;
    pub const ATOM_EXT: u8 = 100;
    pub const MAP_EXT: u8 = 116;
}

/// Decode one 131-prefixed ETF term into a DREAM [`Term`], ignoring any
/// trailing bytes (OTP `binary_to_term/1` semantics).
pub(crate) fn binary_to_term(bytes: &[u8]) -> Result<Term, EtfError> {
    let (term, _used) = decode_prefixed(bytes, None, None, None, None)?;
    Ok(term)
}

pub(crate) fn binary_to_term_in_domain(
    bytes: &[u8],
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<Term, EtfError> {
    let (term, _) = decode_prefixed(bytes, None, None, Some(domain), peer_lease)?;
    Ok(term)
}

pub(crate) fn binary_to_term_used_prevalidated_in_domain(
    bytes: &[u8],
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    decode_prefixed_with_policy(
        bytes,
        UNLIMITED_DEPTH,
        None,
        None,
        Some(domain),
        peer_lease,
        false,
    )
}

/// Decode one 131-prefixed ETF term and report how many input bytes it
/// consumed (version byte + term body, excluding trailing bytes). Backs
/// `binary_to_term/2`'s `used` option; for a COMPRESSED payload the count is
/// the compressed outer length, matching OTP.
pub(crate) fn binary_to_term_used(bytes: &[u8]) -> Result<(Term, usize), EtfError> {
    decode_prefixed(bytes, None, None, None, None)
}

pub(crate) fn binary_to_term_used_trusted_with_hooks(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&ErlAtom) -> bool,
    hook: &mut dyn FnMut(ErlAtom, ErlAtom, u32),
) -> Result<(Term, usize), EtfError> {
    decode_prefixed(bytes, Some(atom_hook), Some(hook), None, None)
}

pub(crate) fn binary_to_term_used_prevalidated_trusted_with_hooks_in_domain(
    bytes: &[u8],
    atom_hook: &mut dyn FnMut(&ErlAtom) -> bool,
    hook: &mut dyn FnMut(ErlAtom, ErlAtom, u32),
    domain: &VmIdentityDomain,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    decode_prefixed_with_policy(
        bytes,
        UNLIMITED_DEPTH,
        Some(atom_hook),
        Some(hook),
        Some(domain),
        peer_lease,
        false,
    )
}

fn decode_prefixed(
    bytes: &[u8],
    atom_hook: Option<&mut dyn FnMut(&ErlAtom) -> bool>,
    export_hook: Option<&mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
    identity_domain: Option<&VmIdentityDomain>,
    peer_lease: Option<&ExternalNodeLease>,
) -> Result<(Term, usize), EtfError> {
    decode_prefixed_with_policy(
        bytes,
        UNLIMITED_DEPTH,
        atom_hook,
        export_hook,
        identity_domain,
        peer_lease,
        true,
    )
}

#[cfg(test)]
fn decode_prefixed_with_depth(
    bytes: &[u8],
    depth: usize,
    atom_hook: Option<&mut dyn FnMut(&ErlAtom) -> bool>,
    export_hook: Option<&mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
) -> Result<(Term, usize), EtfError> {
    decode_prefixed_with_policy(bytes, depth, atom_hook, export_hook, None, None, true)
}

fn decode_prefixed_with_policy(
    bytes: &[u8],
    depth: usize,
    atom_hook: Option<&mut dyn FnMut(&ErlAtom) -> bool>,
    export_hook: Option<&mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
    identity_domain: Option<&VmIdentityDomain>,
    peer_lease: Option<&ExternalNodeLease>,
    validate_local_hashes: bool,
) -> Result<(Term, usize), EtfError> {
    if bytes.is_empty() {
        return Err(EtfError::Decode(DecodeError::Truncated));
    }
    if bytes[0] != VERSION_BYTE {
        return Err(EtfError::Decode(DecodeError::BadVersionByte(bytes[0])));
    }
    let mut dec = Decoder {
        buf: &bytes[1..],
        pos: 0,
        atom_hook,
        atom_admission_failed: false,
        export_hook,
        identity_domain,
        peer_lease,
        local_depth: 0,
        validate_local_hashes,
    };
    // COMPRESSED_EXT is an outer envelope recognized only immediately after
    // VERSION_MAGIC. OTP's nested term decoder has no tag-80 arm.
    let decoded = if dec.buf.first() == Some(&tag::COMPRESSED) {
        dec.pos = 1;
        dec.decode_outer_compressed(depth)
    } else {
        dec.read_term(depth)
    };
    let term = match decoded {
        Ok(term) => term,
        Err(_) if dec.atom_admission_failed => return Err(EtfError::AtomTableCapExceeded),
        Err(error) => return Err(error),
    };
    // Bytes consumed from the body, plus the 1-byte version prefix. Trailing
    // bytes are ignored (OTP semantics).
    Ok((term, 1 + dec.pos))
}

struct Decoder<'input, 'atom_hook, 'export_hook, 'identity> {
    buf: &'input [u8],
    pos: usize,
    atom_hook: Option<&'atom_hook mut dyn FnMut(&ErlAtom) -> bool>,
    atom_admission_failed: bool,
    export_hook: Option<&'export_hook mut dyn FnMut(ErlAtom, ErlAtom, u32)>,
    identity_domain: Option<&'identity VmIdentityDomain>,
    peer_lease: Option<&'identity ExternalNodeLease>,
    local_depth: usize,
    validate_local_hashes: bool,
}

struct DecodedValue {
    term: Term,
    root_tag: u8,
}

enum IdentityNode {
    Local,
    External(ErlAtom),
}

enum BuildFrame {
    Tuple {
        root_tag: u8,
        elements: Vec<Term>,
        remaining: usize,
        child_depth: usize,
    },
    List {
        root_tag: u8,
        elements: Vec<Term>,
        remaining_heads: usize,
        awaiting_tail: bool,
        child_depth: usize,
    },
    Map {
        root_tag: u8,
        pairs: Vec<(Term, Term)>,
        seen_keys: HashSet<Term>,
        remaining_pairs: usize,
        pending_key: Option<Term>,
        child_depth: usize,
    },
    Record {
        root_tag: u8,
        module: AtomIndex,
        name: AtomIndex,
        is_exported: bool,
        field_names: Vec<AtomIndex>,
        fields: Vec<(AtomIndex, Term)>,
        next_field: usize,
        child_depth: usize,
    },
    Export {
        root_tag: u8,
        module: ErlAtom,
        function: ErlAtom,
    },
    NewFun {
        root_tag: u8,
        module: AtomIndex,
        arity: u8,
        uniq: [u8; 16],
        index: u32,
        num_free: usize,
        old_index: Option<i32>,
        old_uniq: Option<u32>,
        creator: Option<DreamPid>,
        env: Vec<Term>,
        stage: NewFunStage,
        child_depth: usize,
    },
    Local {
        root_tag: u8,
        expected_hash: u32,
        body_start: usize,
    },
}

#[derive(Clone, Copy)]
enum NewFunStage {
    OldIndex,
    OldUniq,
    Creator,
    Environment,
}

enum DecodeStep {
    Value(Term),
    Child { frame: BuildFrame, depth: usize },
}

enum FrameStep {
    Value(DecodedValue),
    Child { frame: BuildFrame, depth: usize },
}

impl<'input> Decoder<'input, '_, '_, '_> {
    fn read_u8(&mut self) -> Result<u8, DecodeError> {
        if self.pos >= self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, DecodeError> {
        let hi = self.read_u8()? as u16;
        let lo = self.read_u8()? as u16;
        Ok((hi << 8) | lo)
    }

    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let a = self.read_u8()? as u32;
        let b = self.read_u8()? as u32;
        let c = self.read_u8()? as u32;
        let d = self.read_u8()? as u32;
        Ok((a << 24) | (b << 16) | (c << 8) | d)
    }

    fn read_i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.read_u32()? as i32)
    }

    fn read_u64(&mut self) -> Result<u64, DecodeError> {
        let hi = self.read_u32()? as u64;
        let lo = self.read_u32()? as u64;
        Ok((hi << 32) | lo)
    }

    fn read_f64(&mut self) -> Result<f64, DecodeError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'input [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        if end > self.buf.len() {
            return Err(DecodeError::Truncated);
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Read a tag byte then decode an atom to its canonical `erly_symbols::Atom`
    /// (node atoms in identity terms, module/function atoms in Export/NewFun/
    /// Record). Only the four atom tags are accepted.
    fn read_atom(&mut self) -> Result<ErlAtom, DecodeError> {
        let t = self.read_u8()?;
        self.decode_atom_for_tag(t)
    }

    fn read_identity_node(&mut self) -> Result<IdentityNode, DecodeError> {
        let tag = self.read_u8()?;
        if tag == tag::NIL_EXT {
            if self.local_depth == 0 || self.identity_domain.is_none() {
                return Err(DecodeError::UnknownTag(tag));
            }
            Ok(IdentityNode::Local)
        } else {
            self.decode_atom_for_tag(tag).map(IdentityNode::External)
        }
    }

    fn decode_atom_for_tag(&mut self, t: u8) -> Result<ErlAtom, DecodeError> {
        let map_err = |e: AtomError| match e {
            AtomError::TooLong | AtomError::InvalidUtf8 => DecodeError::InvalidAtom,
        };
        let atom = match t {
            tag::ATOM_CACHE_REF => {
                // binary_to_term never carries a per-message atom table, so an
                // ATOM_CACHE_REF cannot be resolved. Skip the index byte and
                // surface the same error erly_etf's non-resolving decoder does.
                let _tix = self.read_u8()?;
                Err(DecodeError::AtomCacheRef)
            }
            tag::ATOM_UTF8_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_utf8(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_UTF8_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_utf8(bytes).map_err(map_err)
            }
            tag::ATOM_EXT => {
                let len = self.read_u16()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_latin1(bytes).map_err(map_err)
            }
            tag::SMALL_ATOM_EXT => {
                let len = self.read_u8()? as usize;
                let bytes = self.read_bytes(len)?;
                ErlAtom::from_latin1(bytes).map_err(map_err)
            }
            tag::ATOM_INTERNAL_REF2 => {
                let index = u32::from(self.read_u16()?);
                self.atom_at_registry_index(index)
            }
            tag::ATOM_INTERNAL_REF3 => {
                let hi = u32::from(self.read_u8()?);
                let index = (hi << 16) | u32::from(self.read_u16()?);
                self.atom_at_registry_index(index)
            }
            _ => Err(DecodeError::UnknownTag(t)),
        }?;
        if self
            .atom_hook
            .as_deref_mut()
            .is_some_and(|admit| !admit(&atom))
        {
            // The public trusted wrapper maps this private sentinel back to
            // AtomTableCapExceeded. Decoder traversal stops here, so no later
            // atom or export hook can run.
            self.atom_admission_failed = true;
            return Err(DecodeError::Truncated);
        }
        Ok(atom)
    }

    /// Resolve an already-existing atom named by its table index.
    ///
    /// `ATOM_INTERNAL_REF2` / `ATOM_INTERNAL_REF3` name an atom the runtime
    /// already holds rather than spelling it out. OTP emits them only when
    /// `DFLAG_INTERNAL_TAGS` is set — never from `term_to_binary/1,2` — but
    /// `dec_term` accepts them from any source, checks the index with
    /// `erts_is_atom_index_ok` and errors otherwise
    /// (`erts/emulator/beam/external.c`). This mirrors that: an assigned index
    /// resolves, an unassigned one is `badarg`.
    ///
    /// Real code reaches this. `ct_proper_ext:existing_atom/0`, which OTP's own
    /// property suites use for `?CT_SAFE_ANY()` and `?CT_EXISTING_ATOM()`,
    /// generates atoms by decoding `<<131, 75, Index:24>>` for a random index
    /// below `system_info(atom_count)` — atom-limit-safe generation, since
    /// inventing names would exhaust the table.
    ///
    /// The index space is the process-wide registry rather than a per-VM view,
    /// which is the closest analogue DREAM has to OTP's node-wide atom table at
    /// this layer: co-resident VMs share one registry, so an index assigned by
    /// a sibling VM resolves here where OTP would have no such atom. It cannot
    /// resolve to something that is not an atom, and the tag carries no name to
    /// intern, so nothing new is admitted and no cap is bypassed.
    fn atom_at_registry_index(&self, index: u32) -> Result<ErlAtom, DecodeError> {
        dreamvm_term::atom_registry::resolve(index)
            .map(|entry| entry.atom_index().atom().clone())
            .ok_or(DecodeError::InvalidAtom)
    }

    /// Decode an atom tag straight to a DREAM atom term, building the index
    /// from the canonical identity (`AtomIndex::pack(a, 0, 0)`) exactly as
    /// `etf_to_dream_unindexed` does.
    fn atom_term(&mut self, t: u8) -> Result<Term, DecodeError> {
        let a = self.decode_atom_for_tag(t)?;
        Ok(Term::atom_indexed(AtomIndex::pack(a, 0, 0)))
    }

    /// Decode one term with an explicit stack of partially-built containers.
    /// `depth` is a remaining-depth budget used by focused tests; production
    /// direct decoding passes [`UNLIMITED_DEPTH`]. It is a policy counter, not
    /// a Rust call-stack guard.
    fn read_term(&mut self, depth: usize) -> Result<Term, EtfError> {
        let mut frames = Vec::new();
        let mut next_depth = depth;
        let configured_depth = depth;

        loop {
            if next_depth == 0 {
                let max = u32::try_from(configured_depth).unwrap_or(u32::MAX);
                return Err(EtfError::DepthLimitExceeded {
                    depth: max.saturating_add(1),
                    max,
                });
            }
            let root_tag = self.read_u8().map_err(EtfError::Decode)?;
            let mut value = match self.decode_tag_step(root_tag, next_depth)? {
                DecodeStep::Value(term) => DecodedValue { term, root_tag },
                DecodeStep::Child { frame, depth } => {
                    frames.push(frame);
                    next_depth = depth;
                    continue;
                }
            };

            loop {
                let Some(frame) = frames.pop() else {
                    return Ok(value.term);
                };
                match self.accept_frame_value(frame, value)? {
                    FrameStep::Value(completed) => value = completed,
                    FrameStep::Child { frame, depth } => {
                        frames.push(frame);
                        next_depth = depth;
                        break;
                    }
                }
            }
        }
    }

    fn decode_tag_step(&mut self, t: u8, depth: usize) -> Result<DecodeStep, EtfError> {
        let child_depth = depth - 1;
        let value = match t {
            tag::ATOM_CACHE_REF => return Err(EtfError::Decode(DecodeError::AtomCacheRef)),
            tag::LOCAL_EXT => {
                let domain = self.identity_domain.ok_or(EtfError::LocalExtRequiresVm)?;
                if !domain.accepts_local_identity() {
                    return Err(EtfError::LocalExtRequiresVm);
                }
                let expected_hash = self.read_u32().map_err(EtfError::Decode)?;
                let body_start = self.pos;
                self.local_depth = self
                    .local_depth
                    .checked_add(1)
                    .ok_or(EtfError::LocalExtRequiresVm)?;
                return Ok(DecodeStep::Child {
                    frame: BuildFrame::Local {
                        root_tag: t,
                        expected_hash,
                        body_start,
                    },
                    depth: child_depth,
                });
            }
            tag::FUN_EXT => return Err(EtfError::Decode(DecodeError::RemovedFunExt)),
            // COMPRESSED_EXT is an outer post-version envelope, not a term tag
            // accepted by OTP's nested decoder.
            tag::COMPRESSED => return Err(EtfError::Decode(DecodeError::UnknownTag(t))),

            tag::SMALL_INTEGER_EXT => Term::int(self.read_u8().map_err(EtfError::Decode)? as i64),
            tag::INTEGER_EXT => Term::int(self.read_i32().map_err(EtfError::Decode)? as i64),
            tag::SMALL_BIG_EXT => {
                let n = self.read_u8().map_err(EtfError::Decode)? as usize;
                self.decode_bigint(n).map_err(EtfError::Decode)?
            }
            tag::LARGE_BIG_EXT => {
                let n = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                if n > LARGE_BIG_DIGIT_BYTE_CAP {
                    return Err(EtfError::Decode(DecodeError::BigIntTooLarge {
                        declared: n,
                        cap: LARGE_BIG_DIGIT_BYTE_CAP,
                    }));
                }
                self.decode_bigint(n).map_err(EtfError::Decode)?
            }

            tag::NEW_FLOAT_EXT => {
                let f = self.read_f64().map_err(EtfError::Decode)?;
                if !f.is_finite() {
                    return Err(EtfError::Decode(DecodeError::NonFiniteFloat));
                }
                Term::float(f)
            }
            tag::FLOAT_EXT => self.decode_legacy_float().map_err(EtfError::Decode)?,

            tag::ATOM_UTF8_EXT
            | tag::SMALL_ATOM_UTF8_EXT
            | tag::ATOM_EXT
            | tag::SMALL_ATOM_EXT
            | tag::ATOM_INTERNAL_REF2
            | tag::ATOM_INTERNAL_REF3 => self.atom_term(t).map_err(EtfError::Decode)?,

            tag::SMALL_TUPLE_EXT => {
                let arity = self.read_u8().map_err(EtfError::Decode)? as usize;
                if arity == 0 {
                    Term::tuple(Vec::new())
                } else {
                    return Ok(DecodeStep::Child {
                        frame: BuildFrame::Tuple {
                            root_tag: t,
                            elements: Vec::with_capacity(arity.min(64)),
                            remaining: arity,
                            child_depth,
                        },
                        depth: child_depth,
                    });
                }
            }
            tag::LARGE_TUPLE_EXT => {
                let arity = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                // OTP `ERTS_MAX_TUPLE_SIZE` = (1 << 24) - 1. Since OTP
                // 29.0.5 (`c5210b42a9`) oversized arities are rejected.
                const MAX_TUPLE_ARITY: u32 = (1 << 24) - 1;
                if arity as u32 > MAX_TUPLE_ARITY {
                    return Err(EtfError::Decode(DecodeError::TupleArityTooLarge {
                        declared: arity as u32,
                        cap: MAX_TUPLE_ARITY,
                    }));
                }
                if arity == 0 {
                    Term::tuple(Vec::new())
                } else {
                    return Ok(DecodeStep::Child {
                        frame: BuildFrame::Tuple {
                            root_tag: t,
                            elements: Vec::with_capacity(arity.min(64)),
                            remaining: arity,
                            child_depth,
                        },
                        depth: child_depth,
                    });
                }
            }

            tag::NIL_EXT => Term::nil(),
            tag::LIST_EXT => {
                let len = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                return Ok(DecodeStep::Child {
                    frame: BuildFrame::List {
                        root_tag: t,
                        elements: Vec::with_capacity(len.min(64)),
                        remaining_heads: len,
                        awaiting_tail: len == 0,
                        child_depth,
                    },
                    depth: child_depth,
                });
            }
            tag::STRING_EXT => self.decode_string_ext().map_err(EtfError::Decode)?,

            tag::BINARY_EXT => {
                let len = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                let bytes = self.read_bytes(len).map_err(EtfError::Decode)?;
                Term::binary(bytes.to_vec())
            }
            tag::BIT_BINARY_EXT => self.decode_bit_binary().map_err(EtfError::Decode)?,

            tag::MAP_EXT => {
                let arity = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
                    .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
                if arity == 0 {
                    Term::map_from_pairs(Vec::new())
                } else {
                    return Ok(DecodeStep::Child {
                        frame: BuildFrame::Map {
                            root_tag: t,
                            pairs: Vec::with_capacity(arity.min(16)),
                            seen_keys: HashSet::with_capacity(arity.min(16)),
                            remaining_pairs: arity,
                            pending_key: None,
                            child_depth,
                        },
                        depth: child_depth,
                    });
                }
            }
            tag::RECORD_EXT => return self.decode_native_record_frame(t, child_depth),

            tag::NEW_PID_EXT => self.decode_new_pid()?,
            tag::PID_EXT => self.decode_pid_ext()?,
            tag::V4_PORT_EXT => self.decode_v4_port()?,
            tag::NEW_PORT_EXT => self.decode_new_port_ext()?,
            tag::PORT_EXT => self.decode_port_ext()?,
            tag::NEWER_REFERENCE_EXT => self.decode_newer_reference()?,
            tag::NEW_REFERENCE_EXT => self.decode_new_reference_ext()?,
            tag::REFERENCE_EXT => self.decode_reference_ext()?,

            tag::EXPORT_EXT => return self.decode_export_frame(t, child_depth),
            tag::NEW_FUN_EXT => return self.decode_new_fun_frame(t, child_depth),

            other => return Err(EtfError::Decode(DecodeError::UnknownTag(other))),
        };
        Ok(DecodeStep::Value(value))
    }

    fn decode_outer_compressed(&mut self, depth: usize) -> Result<Term, EtfError> {
        let declared_size = self.read_u32().map_err(EtfError::Decode)?;
        let uncompressed_size = usize::try_from(declared_size)
            .map_err(|_| EtfError::Decode(DecodeError::CompressedTooLarge))?;
        if uncompressed_size > MAX_COMPRESSED_DECODED {
            return Err(EtfError::Decode(DecodeError::CompressedTooLarge));
        }
        let remaining = &self.buf[self.pos..];
        let mut inflated = Vec::with_capacity(uncompressed_size);
        {
            let mut decoder = flate2::read::ZlibDecoder::new(remaining);
            // OTP inflates into a buffer of exactly `declared_size` bytes. A
            // corrupt stream must not make us allocate beyond the declared
            // bound before the size mismatch is reported.
            decoder
                .by_ref()
                .take((uncompressed_size as u64).saturating_add(1))
                .read_to_end(&mut inflated)
                .map_err(|e| EtfError::Decode(DecodeError::Decompress(e.to_string())))?;
            let consumed = decoder.total_in() as usize;
            self.pos += consumed;
        }
        if inflated.len() != uncompressed_size {
            return Err(EtfError::Decode(DecodeError::Truncated));
        }
        let (result, atom_admission_failed, atom_hook, export_hook) = {
            let mut inner = Decoder {
                buf: &inflated,
                pos: 0,
                atom_hook: self.atom_hook.take(),
                atom_admission_failed: false,
                export_hook: self.export_hook.take(),
                identity_domain: self.identity_domain,
                peer_lease: self.peer_lease,
                local_depth: 0,
                validate_local_hashes: self.validate_local_hashes,
            };
            let result = inner.read_term(depth);
            (
                result,
                inner.atom_admission_failed,
                inner.atom_hook.take(),
                inner.export_hook.take(),
            )
        };
        self.atom_hook = atom_hook;
        self.export_hook = export_hook;
        self.atom_admission_failed |= atom_admission_failed;
        result
    }

    fn accept_frame_value(
        &mut self,
        frame: BuildFrame,
        value: DecodedValue,
    ) -> Result<FrameStep, EtfError> {
        match frame {
            BuildFrame::Tuple {
                root_tag,
                mut elements,
                remaining,
                child_depth,
            } => {
                elements.push(value.term);
                if remaining == 1 {
                    Ok(FrameStep::Value(DecodedValue {
                        term: Term::tuple(elements),
                        root_tag,
                    }))
                } else {
                    Ok(FrameStep::Child {
                        frame: BuildFrame::Tuple {
                            root_tag,
                            elements,
                            remaining: remaining - 1,
                            child_depth,
                        },
                        depth: child_depth,
                    })
                }
            }
            BuildFrame::List {
                root_tag,
                mut elements,
                remaining_heads,
                awaiting_tail,
                child_depth,
            } => {
                if awaiting_tail {
                    let mut result = value.term;
                    for head in elements.into_iter().rev() {
                        result = Term::cons(head, result);
                    }
                    Ok(FrameStep::Value(DecodedValue {
                        term: result,
                        root_tag,
                    }))
                } else {
                    elements.push(value.term);
                    let remaining_heads = remaining_heads - 1;
                    Ok(FrameStep::Child {
                        frame: BuildFrame::List {
                            root_tag,
                            elements,
                            remaining_heads,
                            awaiting_tail: remaining_heads == 0,
                            child_depth,
                        },
                        depth: child_depth,
                    })
                }
            }
            BuildFrame::Map {
                root_tag,
                mut pairs,
                mut seen_keys,
                remaining_pairs,
                pending_key,
                child_depth,
            } => {
                if let Some(key) = pending_key {
                    pairs.push((key, value.term));
                    if remaining_pairs == 1 {
                        return Ok(FrameStep::Value(DecodedValue {
                            term: Term::map_from_pairs(pairs),
                            root_tag,
                        }));
                    }
                    Ok(FrameStep::Child {
                        frame: BuildFrame::Map {
                            root_tag,
                            pairs,
                            seen_keys,
                            remaining_pairs: remaining_pairs - 1,
                            pending_key: None,
                            child_depth,
                        },
                        depth: child_depth,
                    })
                } else {
                    if !seen_keys.insert(value.term.clone()) {
                        return Err(EtfError::Decode(DecodeError::DuplicateMapKey));
                    }
                    Ok(FrameStep::Child {
                        frame: BuildFrame::Map {
                            root_tag,
                            pairs,
                            seen_keys,
                            remaining_pairs,
                            pending_key: Some(value.term),
                            child_depth,
                        },
                        depth: child_depth,
                    })
                }
            }
            BuildFrame::Record {
                root_tag,
                module,
                name,
                is_exported,
                field_names,
                mut fields,
                next_field,
                child_depth,
            } => {
                fields.push((field_names[next_field].clone(), value.term));
                let next_field = next_field + 1;
                if next_field == field_names.len() {
                    Ok(FrameStep::Value(DecodedValue {
                        term: Term::native_record(dreamvm_term::NativeRecord {
                            module,
                            name,
                            is_exported,
                            fields,
                        }),
                        root_tag,
                    }))
                } else {
                    Ok(FrameStep::Child {
                        frame: BuildFrame::Record {
                            root_tag,
                            module,
                            name,
                            is_exported,
                            field_names,
                            fields,
                            next_field,
                            child_depth,
                        },
                        depth: child_depth,
                    })
                }
            }
            BuildFrame::Export {
                root_tag,
                module,
                function,
            } => {
                let ReprView::Int(arity) = value.term.view() else {
                    return Err(EtfError::Decode(DecodeError::InvalidExportArity));
                };
                if !(0..=(1_i64 << 59) - 1).contains(&arity) {
                    return Err(EtfError::Decode(DecodeError::InvalidExportArity));
                }
                let arity = arity as u32;
                if let Some(hook) = self.export_hook.as_deref_mut() {
                    hook(module.clone(), function.clone(), arity);
                }
                Ok(FrameStep::Value(DecodedValue {
                    term: Term::fun(FunClosure {
                        module: AtomIndex::pack(module, 0, 0),
                        function: AtomIndex::pack(function, 0, 0),
                        arity,
                        fun_label: u32::MAX,
                        env: Vec::new(),
                        index: 0,
                        old_index: 0,
                        old_uniq: 0,
                        new_uniq: None,
                        kind: FunKind::External,
                        creator: None,
                    }),
                    root_tag,
                }))
            }
            BuildFrame::NewFun {
                root_tag,
                module,
                arity,
                uniq,
                index,
                num_free,
                mut old_index,
                mut old_uniq,
                mut creator,
                mut env,
                stage,
                child_depth,
            } => {
                let next_stage = match stage {
                    NewFunStage::OldIndex => {
                        old_index = Some(validate_new_fun_word(&value.term)? as i32);
                        NewFunStage::OldUniq
                    }
                    NewFunStage::OldUniq => {
                        old_uniq = Some(validate_new_fun_word(&value.term)?);
                        NewFunStage::Creator
                    }
                    NewFunStage::Creator => {
                        let decoded = match value.term.view() {
                            ReprView::Pid(pid) => pid.clone(),
                            _ => {
                                return Err(EtfError::Decode(DecodeError::NewFunPidExpected {
                                    observed_tag: value.root_tag,
                                }));
                            }
                        };
                        creator = Some(match self.identity_domain {
                            Some(domain) => domain.mint_pid(0, 0)?,
                            None => decoded.init_process(),
                        });
                        if num_free == 0 {
                            return Ok(FrameStep::Value(DecodedValue {
                                term: build_new_fun(
                                    module,
                                    NewFunMetadata {
                                        arity,
                                        uniq,
                                        index,
                                        old_index: old_index.expect("OldIndex stage completed"),
                                        old_uniq: old_uniq.expect("OldUniq stage completed"),
                                    },
                                    creator.expect("creator stage completed"),
                                    env,
                                ),
                                root_tag,
                            }));
                        }
                        NewFunStage::Environment
                    }
                    NewFunStage::Environment => {
                        env.push(value.term);
                        if env.len() == num_free {
                            return Ok(FrameStep::Value(DecodedValue {
                                term: build_new_fun(
                                    module,
                                    NewFunMetadata {
                                        arity,
                                        uniq,
                                        index,
                                        old_index: old_index.expect("OldIndex stage completed"),
                                        old_uniq: old_uniq.expect("OldUniq stage completed"),
                                    },
                                    creator.expect("creator stage completed"),
                                    env,
                                ),
                                root_tag,
                            }));
                        }
                        NewFunStage::Environment
                    }
                };
                Ok(FrameStep::Child {
                    frame: BuildFrame::NewFun {
                        root_tag,
                        module,
                        arity,
                        uniq,
                        index,
                        num_free,
                        old_index,
                        old_uniq,
                        creator,
                        env,
                        stage: next_stage,
                        child_depth,
                    },
                    depth: child_depth,
                })
            }
            BuildFrame::Local {
                root_tag,
                expected_hash,
                body_start,
            } => {
                let domain = self.identity_domain.ok_or(EtfError::LocalExtRequiresVm)?;
                if self.validate_local_hashes {
                    let observed = crate::block_hash::block_hash(
                        &self.buf[body_start..self.pos],
                        domain.local_ext_seed(),
                    );
                    if observed != expected_hash {
                        return Err(EtfError::LocalExtHashMismatch);
                    }
                }
                self.local_depth -= 1;
                Ok(FrameStep::Value(DecodedValue {
                    term: value.term,
                    root_tag,
                }))
            }
        }
    }

    fn decode_native_record_frame(
        &mut self,
        root_tag: u8,
        child_depth: usize,
    ) -> Result<DecodeStep, EtfError> {
        let field_count = usize::try_from(self.read_u32().map_err(EtfError::Decode)?)
            .map_err(|_| EtfError::Decode(DecodeError::Truncated))?;
        let flags = self.read_u8().map_err(EtfError::Decode)?;
        let is_exported = match flags {
            0 => false,
            1 => true,
            other => return Err(EtfError::Decode(DecodeError::InvalidRecordFlags(other))),
        };
        let module = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);
        let name = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);
        let mut field_names = Vec::with_capacity(field_count.min(64));
        for _ in 0..field_count {
            field_names.push(AtomIndex::pack(
                self.read_atom().map_err(EtfError::Decode)?,
                0,
                0,
            ));
        }
        if field_count == 0 {
            return Ok(DecodeStep::Value(Term::native_record(
                dreamvm_term::NativeRecord {
                    module,
                    name,
                    is_exported,
                    fields: Vec::new(),
                },
            )));
        }
        Ok(DecodeStep::Child {
            frame: BuildFrame::Record {
                root_tag,
                module,
                name,
                is_exported,
                field_names,
                fields: Vec::with_capacity(field_count.min(64)),
                next_field: 0,
                child_depth,
            },
            depth: child_depth,
        })
    }

    fn decode_export_frame(
        &mut self,
        root_tag: u8,
        child_depth: usize,
    ) -> Result<DecodeStep, EtfError> {
        let module = self.read_atom().map_err(EtfError::Decode)?;
        let function = self.read_atom().map_err(EtfError::Decode)?;
        Ok(DecodeStep::Child {
            frame: BuildFrame::Export {
                root_tag,
                module,
                function,
            },
            depth: child_depth,
        })
    }

    fn decode_new_fun_frame(
        &mut self,
        root_tag: u8,
        child_depth: usize,
    ) -> Result<DecodeStep, EtfError> {
        let _size = self.read_u32().map_err(EtfError::Decode)?;
        let arity = self.read_u8().map_err(EtfError::Decode)?;
        let uniq: [u8; 16] = self
            .read_bytes(16)
            .map_err(EtfError::Decode)?
            .try_into()
            .expect("read_bytes(16) returned exactly 16 bytes");
        let index = self.read_u32().map_err(EtfError::Decode)?;
        let num_free = self.read_u32().map_err(EtfError::Decode)?;
        if num_free > 255 {
            return Err(EtfError::WireLimitExceeded {
                field: "NEW_FUN_EXT num_free",
                value: u64::from(num_free),
                max: 255,
            });
        }
        let module = AtomIndex::pack(self.read_atom().map_err(EtfError::Decode)?, 0, 0);
        Ok(DecodeStep::Child {
            frame: BuildFrame::NewFun {
                root_tag,
                module,
                arity,
                uniq,
                index,
                num_free: num_free as usize,
                old_index: None,
                old_uniq: None,
                creator: None,
                env: Vec::with_capacity(num_free as usize),
                stage: NewFunStage::OldIndex,
                child_depth,
            },
            depth: child_depth,
        })
    }

    fn decode_bigint(&mut self, n: usize) -> Result<Term, DecodeError> {
        let sign_byte = self.read_u8()?;
        // OTP reads the sign as raw int8: any non-zero value is negative.
        let sign = if sign_byte == 0 {
            NumSign::Plus
        } else {
            NumSign::Minus
        };
        let digits = self.read_bytes(n)?;
        // erly_etf stores LE base-256 digits; num_bigint reads the same order.
        // `bigint_or_int` demotes to a small integer when the value fits i64,
        // matching OTP's "small integers stay small" invariant (etf_to_dream).
        let value = NumBigInt::from_bytes_le(sign, digits);
        Ok(Term::bigint_or_int(value))
    }

    fn decode_legacy_float(&mut self) -> Result<Term, DecodeError> {
        let raw = self.read_bytes(31)?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(31);
        let s = std::str::from_utf8(&raw[..end]).map_err(|_| DecodeError::InvalidLegacyFloat)?;
        let f: f64 = s
            .trim()
            .parse()
            .map_err(|_| DecodeError::InvalidLegacyFloat)?;
        if !f.is_finite() {
            return Err(DecodeError::NonFiniteFloat);
        }
        Ok(Term::float(f))
    }

    fn decode_string_ext(&mut self) -> Result<Term, DecodeError> {
        let len = self.read_u16()? as usize;
        // OTP: `if (n == 0) { *objp = NIL; }`.
        if len == 0 {
            return Ok(Term::nil());
        }
        let bytes = self.read_bytes(len)?;
        // A list of one small integer per byte, built right-to-left.
        let mut result = Term::nil();
        for &b in bytes.iter().rev() {
            result = Term::cons(Term::int(b as i64), result);
        }
        Ok(result)
    }

    fn decode_bit_binary(&mut self) -> Result<Term, DecodeError> {
        let len = usize::try_from(self.read_u32()?).map_err(|_| DecodeError::Truncated)?;
        let bits = self.read_u8()?;
        // Since OTP 29.0.5 (`dc1bf9344c`) a zero-byte `BIT_BINARY_EXT` is
        // rejected; the empty bitstring is always encoded as `BINARY_EXT`
        // (tag 109). Trailing-bits must be 1..=8 (8 accepted for backwards
        // compat).
        if len == 0 || !(1..=8).contains(&bits) {
            return Err(DecodeError::InvalidBitCount(bits));
        }
        let bytes = self.read_bytes(len)?;
        // etf_to_dream: bit_len = (len-1)*8 + bits.
        let bit_len = (len as u64 - 1) * 8 + u64::from(bits);
        Ok(Term::bitstring(Arc::from(bytes), 0, bit_len))
    }

    fn decode_new_pid(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u32().map_err(EtfError::Decode)?;
        let serial = self.read_u32().map_err(EtfError::Decode)?;
        let creation = self.read_u32().map_err(EtfError::Decode)?;
        self.make_pid(node, id, serial, creation)
    }

    fn decode_pid_ext(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u32().map_err(EtfError::Decode)?;
        let serial = self.read_u32().map_err(EtfError::Decode)?;
        let creation = self.tiny_creation(tag::PID_EXT).map_err(EtfError::Decode)?;
        self.make_pid(node, id, serial, creation)
    }

    fn decode_v4_port(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u64().map_err(EtfError::Decode)?;
        let creation = self.read_u32().map_err(EtfError::Decode)?;
        self.make_port(node, id, creation)
    }

    fn decode_new_port_ext(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u32().map_err(EtfError::Decode)? as u64;
        let creation = self.read_u32().map_err(EtfError::Decode)?;
        self.make_port(node, id, creation)
    }

    fn decode_port_ext(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u32().map_err(EtfError::Decode)? as u64;
        let creation = self
            .tiny_creation(tag::PORT_EXT)
            .map_err(EtfError::Decode)?;
        self.make_port(node, id, creation)
    }

    fn decode_newer_reference(&mut self) -> Result<Term, EtfError> {
        let len = self.read_u16().map_err(EtfError::Decode)? as usize;
        if len > 5 {
            return Err(EtfError::Decode(DecodeError::RefTooManyIds));
        }
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let creation = self.read_u32().map_err(EtfError::Decode)?;
        let mut ids = Vec::with_capacity(len);
        for _ in 0..len {
            ids.push(self.read_u32().map_err(EtfError::Decode)?);
        }
        self.make_ref_for_node(node, creation, &ids)
    }

    fn decode_new_reference_ext(&mut self) -> Result<Term, EtfError> {
        let len = self.read_u16().map_err(EtfError::Decode)? as usize;
        if len > 5 {
            return Err(EtfError::Decode(DecodeError::RefTooManyIds));
        }
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let creation = self
            .tiny_creation(tag::NEW_REFERENCE_EXT)
            .map_err(EtfError::Decode)?;
        let mut ids = Vec::with_capacity(len);
        for _ in 0..len {
            ids.push(self.read_u32().map_err(EtfError::Decode)?);
        }
        if ids.first().is_some_and(|word| *word >= 1 << 18) {
            return Err(EtfError::LegacyReferenceNumberOutOfRange);
        }
        self.make_ref_for_node(node, creation, &ids)
    }

    fn decode_reference_ext(&mut self) -> Result<Term, EtfError> {
        let node = self.read_identity_node().map_err(EtfError::Decode)?;
        let id = self.read_u32().map_err(EtfError::Decode)?;
        if id >= 1 << 18 {
            return Err(EtfError::LegacyReferenceNumberOutOfRange);
        }
        let creation = self
            .tiny_creation(tag::REFERENCE_EXT)
            .map_err(EtfError::Decode)?;
        self.make_ref_for_node(node, creation, &[id])
    }

    fn make_pid(
        &self,
        node: IdentityNode,
        id: u32,
        serial: u32,
        creation: u32,
    ) -> Result<Term, EtfError> {
        let pid = match node {
            IdentityNode::Local => self
                .identity_domain
                .ok_or(EtfError::LocalExtRequiresVm)?
                .mint_pid(id, serial)?,
            IdentityNode::External(node) => {
                self.classify_pid(Pid::new(node, id, serial, creation))?
            }
        };
        Ok(Term::pid(pid))
    }

    fn make_port(&self, node: IdentityNode, id: u64, creation: u32) -> Result<Term, EtfError> {
        let port = match node {
            IdentityNode::Local => self
                .identity_domain
                .ok_or(EtfError::LocalExtRequiresVm)?
                .mint_port(id)?,
            IdentityNode::External(node) => self.classify_port(Port::new(node, id, creation))?,
        };
        Ok(Term::port(port))
    }

    fn classify_pid(&self, value: Pid) -> Result<DreamPid, EtfError> {
        match self.identity_domain {
            Some(domain) => Ok(domain.classify_pid(value, self.peer_lease)?),
            None => Ok(DreamPid::external(value)),
        }
    }

    fn classify_port(&self, value: Port) -> Result<dreamvm_term::Port, EtfError> {
        match self.identity_domain {
            Some(domain) => Ok(domain.classify_port(value, self.peer_lease)?),
            None => Ok(dreamvm_term::Port::external(value)),
        }
    }

    fn make_ref_for_node(
        &self,
        node: IdentityNode,
        creation: u32,
        ids: &[u32],
    ) -> Result<Term, EtfError> {
        let reference = match node {
            IdentityNode::Local => {
                let domain = self.identity_domain.ok_or(EtfError::LocalExtRequiresVm)?;
                let wire = domain.wire_identity();
                let value = Ref::new(wire.atom().clone(), wire.creation(), ids).map_err(
                    |error| match error {
                        ConstructionError::InvalidRefLen => {
                            EtfError::Decode(DecodeError::RefTooManyIds)
                        }
                    },
                )?;
                domain.classify_ref(value, None)?
            }
            IdentityNode::External(node) => {
                let value = Ref::new(node, creation, ids).map_err(|error| match error {
                    ConstructionError::InvalidRefLen => {
                        EtfError::Decode(DecodeError::RefTooManyIds)
                    }
                })?;
                match self.identity_domain {
                    Some(domain) => domain.classify_ref(value, self.peer_lease)?,
                    None => dreamvm_term::Ref::external(value),
                }
            }
        };
        if let Some(payload) = self
            .identity_domain
            .and_then(|domain| domain.recover_magic_reference(&reference))
        {
            Ok(Term::magic_reference(reference, payload))
        } else {
            Ok(Term::reference(reference))
        }
    }

    /// Read a 1-byte creation and reject values outside 0..=3, the
    /// `is_tiny_creation` range OTP enforces on legacy identity terms.
    fn tiny_creation(&mut self, tag: u8) -> Result<u32, DecodeError> {
        let value = self.read_u8()?;
        if value > 3 {
            return Err(DecodeError::InvalidCreation { tag, value });
        }
        Ok(value as u32)
    }
}

fn validate_new_fun_word(term: &Term) -> Result<u32, EtfError> {
    let ReprView::Int(value) = term.view() else {
        return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
    };
    if !(-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(&value) {
        return Err(EtfError::Decode(DecodeError::IntegerOutOfRangeI32));
    }
    Ok(value as u32)
}

struct NewFunMetadata {
    arity: u8,
    uniq: [u8; 16],
    index: u32,
    old_index: i32,
    old_uniq: u32,
}

fn build_new_fun(
    module: AtomIndex,
    metadata: NewFunMetadata,
    creator: DreamPid,
    env: Vec<Term>,
) -> Term {
    Term::fun(FunClosure {
        module: module.clone(),
        function: module,
        arity: u32::from(metadata.arity),
        fun_label: u32::MAX,
        env,
        index: metadata.index,
        old_index: metadata.old_index,
        old_uniq: metadata.old_uniq,
        new_uniq: Some(Box::new(metadata.uniq)),
        kind: FunKind::Local,
        creator: Some(creator),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use dreamvm_term::ReprView;

    use super::*;

    const DEEP: usize = 20_000;

    fn prefixed(body: Vec<u8>) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(body.len() + 1);
        bytes.push(VERSION_BYTE);
        bytes.extend_from_slice(&body);
        bytes
    }

    fn unary_tuple_body(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(depth * 2 + leaf.len());
        for _ in 0..depth {
            body.extend_from_slice(&[tag::SMALL_TUPLE_EXT, 1]);
        }
        body.extend_from_slice(leaf);
        body
    }

    fn unary_list_body(depth: usize) -> Vec<u8> {
        let mut body = Vec::with_capacity(depth * 7 + 1);
        for _ in 0..depth {
            body.push(tag::LIST_EXT);
            body.extend_from_slice(&1_u32.to_be_bytes());
            body.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 0]);
        }
        body.push(tag::NIL_EXT);
        body
    }

    fn unary_map_value_body(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(depth * 7 + leaf.len());
        for _ in 0..depth {
            body.push(tag::MAP_EXT);
            body.extend_from_slice(&1_u32.to_be_bytes());
            body.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 0]);
        }
        body.extend_from_slice(leaf);
        body
    }

    fn push_small_atom(body: &mut Vec<u8>, name: u8) {
        body.extend_from_slice(&[tag::SMALL_ATOM_UTF8_EXT, 1, name]);
    }

    fn unary_record_field_body(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(depth * 15 + leaf.len());
        for _ in 0..depth {
            body.push(tag::RECORD_EXT);
            body.extend_from_slice(&1_u32.to_be_bytes());
            body.push(0);
            push_small_atom(&mut body, b'm');
            push_small_atom(&mut body, b'r');
            push_small_atom(&mut body, b'f');
        }
        body.extend_from_slice(leaf);
        body
    }

    #[test]
    fn default_direct_decoder_accepts_and_drops_deep_tuples_on_a_small_stack() {
        let deep = prefixed(unary_tuple_body(DEEP, &[tag::SMALL_INTEGER_EXT, 7]));
        let truncated = prefixed(unary_tuple_body(DEEP, &[]));
        std::thread::Builder::new()
            .name("deep-default-etf-decode".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let (term, used) = binary_to_term_used(&deep).unwrap();
                assert_eq!(used, deep.len());

                {
                    let mut cursor: &Term = &term;
                    for _ in 0..DEEP {
                        let ReprView::Tuple(elements) = cursor.view() else {
                            panic!("expected unary tuple");
                        };
                        assert_eq!(elements.len(), 1);
                        cursor = &elements[0];
                    }
                    assert!(matches!(cursor.view(), ReprView::Int(7)));
                }
                drop(term);

                assert!(matches!(
                    binary_to_term(&truncated),
                    Err(EtfError::Decode(DecodeError::Truncated))
                ));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn explicit_frames_decode_deep_lists_and_preserve_improper_tails_and_used() {
        let mut bytes = prefixed(unary_list_body(DEEP));
        let expected_used = bytes.len();
        bytes.extend_from_slice(&[0xaa, 0xbb]);
        let (term, used) = decode_prefixed_with_depth(&bytes, DEEP + 1, None, None).unwrap();
        assert_eq!(used, expected_used);

        let mut cursor: &Term = &term;
        for _ in 0..DEEP {
            let ReprView::Cons(head, tail) = cursor.view() else {
                panic!("expected cons cell");
            };
            assert!(matches!(head.view(), ReprView::Int(0)));
            cursor = tail;
        }
        assert!(matches!(cursor.view(), ReprView::Nil));

        let improper = prefixed(vec![
            tag::LIST_EXT,
            0,
            0,
            0,
            1,
            tag::SMALL_INTEGER_EXT,
            1,
            tag::SMALL_INTEGER_EXT,
            2,
        ]);
        let decoded = binary_to_term(&improper).unwrap();
        let ReprView::Cons(head, tail) = decoded.view() else {
            panic!("expected improper cons");
        };
        assert!(matches!(head.view(), ReprView::Int(1)));
        assert!(matches!(tail.view(), ReprView::Int(2)));
    }

    #[test]
    fn explicit_frames_decode_deep_map_values_and_typed_record_fields() {
        let map_bytes = prefixed(unary_map_value_body(DEEP, &[tag::SMALL_INTEGER_EXT, 9]));
        let (map, _) = decode_prefixed_with_depth(&map_bytes, DEEP + 1, None, None).unwrap();
        let mut cursor: &Term = &map;
        for _ in 0..DEEP {
            let ReprView::Map(entries) = cursor.view() else {
                panic!("expected one-entry map");
            };
            let [(key, value)] = entries.as_slice() else {
                panic!("expected one-entry map");
            };
            assert!(matches!(key.view(), ReprView::Int(0)));
            cursor = value;
        }
        assert!(matches!(cursor.view(), ReprView::Int(9)));

        let record_depth = 8_000;
        let record_bytes = prefixed(unary_record_field_body(
            record_depth,
            &[tag::SMALL_INTEGER_EXT, 11],
        ));
        let (record, _) =
            decode_prefixed_with_depth(&record_bytes, record_depth + 1, None, None).unwrap();
        let mut cursor: &Term = &record;
        for _ in 0..record_depth {
            let ReprView::NativeRecord(native) = cursor.view() else {
                panic!("expected native record");
            };
            let [(_, value)] = native.fields.as_slice() else {
                panic!("expected one record field");
            };
            cursor = value;
        }
        assert!(matches!(cursor.view(), ReprView::Int(11)));
    }

    #[test]
    fn compressed_is_outer_only_and_used_counts_physical_bytes() {
        let inner = unary_tuple_body(DEEP, &[tag::SMALL_INTEGER_EXT, 3]);
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&inner).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut bytes = vec![VERSION_BYTE, tag::COMPRESSED];
        bytes.extend_from_slice(&(inner.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&compressed);
        let expected_used = bytes.len();
        bytes.extend_from_slice(&[0xde, 0xad]);
        let (term, used) = decode_prefixed_with_depth(&bytes, DEEP + 1, None, None).unwrap();
        assert_eq!(used, expected_used);
        drop(term);

        let mut nested = vec![VERSION_BYTE, tag::SMALL_TUPLE_EXT, 1, tag::COMPRESSED];
        nested.extend_from_slice(&(2_u32).to_be_bytes());
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&[tag::SMALL_INTEGER_EXT, 1]).unwrap();
        nested.extend_from_slice(&encoder.finish().unwrap());
        assert!(matches!(
            binary_to_term(&nested),
            Err(EtfError::Decode(DecodeError::UnknownTag(tag::COMPRESSED)))
        ));
    }

    #[test]
    fn deep_truncation_unwinds_empty_frames_and_map_duplicates_stop_before_values() {
        let truncated = prefixed(unary_tuple_body(DEEP, &[]));
        assert!(matches!(
            decode_prefixed_with_depth(&truncated, DEEP + 1, None, None),
            Err(EtfError::Decode(DecodeError::Truncated))
        ));
        let mut truncated_list = prefixed(unary_list_body(DEEP));
        truncated_list.pop();
        assert!(matches!(
            decode_prefixed_with_depth(&truncated_list, DEEP + 1, None, None),
            Err(EtfError::Decode(DecodeError::Truncated))
        ));
        let truncated_map = prefixed(unary_map_value_body(DEEP, &[]));
        assert!(matches!(
            decode_prefixed_with_depth(&truncated_map, DEEP + 1, None, None),
            Err(EtfError::Decode(DecodeError::Truncated))
        ));
        let truncated_record = prefixed(unary_record_field_body(8_000, &[]));
        assert!(matches!(
            decode_prefixed_with_depth(&truncated_record, 8_001, None, None),
            Err(EtfError::Decode(DecodeError::Truncated))
        ));

        let mut duplicate = vec![VERSION_BYTE, tag::MAP_EXT];
        duplicate.extend_from_slice(&2_u32.to_be_bytes());
        duplicate.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 1]);
        push_small_atom(&mut duplicate, b'a');
        duplicate.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 1]);
        push_small_atom(&mut duplicate, b'b');
        let mut visited = Vec::new();
        let mut admit = |atom: &ErlAtom| {
            visited.push(atom.as_str().to_owned());
            true
        };
        let (error, error_pos) = {
            let mut decoder = Decoder {
                buf: &duplicate[1..],
                pos: 0,
                atom_hook: Some(&mut admit),
                atom_admission_failed: false,
                export_hook: None,
                identity_domain: None,
                peer_lease: None,
                local_depth: 0,
                validate_local_hashes: true,
            };
            let error = decoder.read_term(UNLIMITED_DEPTH).unwrap_err();
            (error, decoder.pos)
        };
        assert!(matches!(
            error,
            EtfError::Decode(DecodeError::DuplicateMapKey)
        ));
        assert_eq!(
            error_pos,
            duplicate.len() - 1 - 3,
            "duplicate detection stops after the second key and before its atom value"
        );
        assert_eq!(visited, ["a"], "duplicate key rejects before its value");
    }

    #[test]
    fn deep_duplicate_map_keys_use_stack_safe_term_hash_and_equality() {
        let key = unary_list_body(DEEP);
        let mut duplicate = Vec::with_capacity(6 + key.len() * 2 + 6);
        duplicate.push(VERSION_BYTE);
        duplicate.push(tag::MAP_EXT);
        duplicate.extend_from_slice(&2_u32.to_be_bytes());
        duplicate.extend_from_slice(&key);
        push_small_atom(&mut duplicate, b'a');
        duplicate.extend_from_slice(&key);
        push_small_atom(&mut duplicate, b'b');

        let mut visited = Vec::new();
        let mut admit = |atom: &ErlAtom| {
            visited.push(atom.as_str().to_owned());
            true
        };
        let mut decoder = Decoder {
            buf: &duplicate[1..],
            pos: 0,
            atom_hook: Some(&mut admit),
            atom_admission_failed: false,
            export_hook: None,
            identity_domain: None,
            peer_lease: None,
            local_depth: 0,
            validate_local_hashes: true,
        };

        // Map frames track decoded keys in HashSet<Term>. Inserting the second
        // equal 20,000-cell list necessarily hashes both terms and compares
        // them for equality, exercising Term's iterative Hash/Eq traversal.
        assert!(matches!(
            decoder.read_term(DEEP + 2),
            Err(EtfError::Decode(DecodeError::DuplicateMapKey))
        ));
        assert_eq!(
            visited,
            ["a"],
            "deep duplicate key rejects before decoding its value"
        );
    }

    #[test]
    fn callback_events_remain_in_wire_order_across_record_and_export_frames() {
        let mut bytes = vec![VERSION_BYTE, tag::SMALL_TUPLE_EXT, 2];
        bytes.push(tag::RECORD_EXT);
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.push(0);
        for atom in [b'm', b'r', b'f', b'v'] {
            push_small_atom(&mut bytes, atom);
        }
        bytes.push(tag::EXPORT_EXT);
        push_small_atom(&mut bytes, b'e');
        push_small_atom(&mut bytes, b'g');
        bytes.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 1]);

        let events = std::cell::RefCell::new(Vec::new());
        let (term, used) = decode_prefixed_with_depth(
            &bytes,
            UNLIMITED_DEPTH,
            Some(&mut |atom: &ErlAtom| {
                events.borrow_mut().push(format!("atom:{}", atom.as_str()));
                true
            }),
            Some(&mut |module: ErlAtom, function: ErlAtom, arity| {
                events.borrow_mut().push(format!(
                    "export:{}:{}/{}",
                    module.as_str(),
                    function.as_str(),
                    arity
                ));
            }),
        )
        .unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(
            events.into_inner(),
            [
                "atom:m",
                "atom:r",
                "atom:f",
                "atom:v",
                "atom:e",
                "atom:g",
                "export:e:g/1",
            ]
        );
        let ReprView::Tuple(elements) = term.view() else {
            panic!("expected tuple");
        };
        assert_eq!(elements.len(), 2);
    }

    #[test]
    fn new_fun_creator_error_retains_the_generic_child_root_tag() {
        let mut bytes = vec![VERSION_BYTE, tag::NEW_FUN_EXT];
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        push_small_atom(&mut bytes, b'm');
        bytes.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 0]);
        bytes.extend_from_slice(&[tag::SMALL_INTEGER_EXT, 0]);
        bytes.extend_from_slice(&[tag::SMALL_TUPLE_EXT, 1, tag::SMALL_INTEGER_EXT, 0]);

        assert!(matches!(
            binary_to_term(&bytes),
            Err(EtfError::Decode(DecodeError::NewFunPidExpected {
                observed_tag: tag::SMALL_TUPLE_EXT
            }))
        ));
    }

    /// Both internal atom-table tags resolve an atom already in the registry.
    ///
    /// `ct_proper_ext:existing_atom/0` builds exactly `<<131, 75, Index:24>>`
    /// to draw an atom without inventing a name, so this is the shape OTP's own
    /// property suites depend on. The index is taken from a freshly interned
    /// atom rather than written as a literal: registry indices are assigned in
    /// admission order, so a hard-coded one would assert on whatever the test
    /// binary happened to intern first.
    #[test]
    fn the_internal_atom_ref_tags_resolve_a_registered_atom_by_index() {
        let atom = ErlAtom::from_utf8(b"internal_ref_probe").expect("valid atom");
        let index = dreamvm_term::atom_registry::intern_atom(&atom).index();

        let ref3 = [
            VERSION_BYTE,
            tag::ATOM_INTERNAL_REF3,
            (index >> 16) as u8,
            (index >> 8) as u8,
            index as u8,
        ];
        let decoded = binary_to_term(&ref3).expect("ATOM_INTERNAL_REF3 decodes");
        assert_eq!(
            decoded,
            Term::atom_indexed(AtomIndex::pack(atom.clone(), 0, 0))
        );

        // The 16-bit form is the same lookup; it can only address the low
        // 65,536 indices, so it is only exercised when the probe landed there.
        if index <= u32::from(u16::MAX) {
            let ref2 = [
                VERSION_BYTE,
                tag::ATOM_INTERNAL_REF2,
                (index >> 8) as u8,
                index as u8,
            ];
            let decoded = binary_to_term(&ref2).expect("ATOM_INTERNAL_REF2 decodes");
            assert_eq!(decoded, Term::atom_indexed(AtomIndex::pack(atom, 0, 0)));
        }
    }

    /// An index the registry never assigned is `badarg`, as OTP's
    /// `erts_is_atom_index_ok` guard makes it.
    #[test]
    fn an_unassigned_internal_atom_index_is_rejected() {
        let bytes = [VERSION_BYTE, tag::ATOM_INTERNAL_REF3, 0xFF, 0xFF, 0xFF];
        assert!(matches!(
            binary_to_term(&bytes),
            Err(EtfError::Decode(DecodeError::InvalidAtom))
        ));
    }
}
