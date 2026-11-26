//! `.ti` metadata-file parser.
//!
//! TTB writes self-framed terms via `observer_backend:ttb_make_binary/1`
//! (`observer_backend.erl:925-935`):
//!
//! - Short form (term ETF <= 255 bytes):
//!   `<<Size:8, ETF/binary>>`
//! - Long form (term ETF > 255 bytes):
//!   `<<SzFieldSize:8, ETF({'$size', N}), ETF(Term)>>`. The 1-byte
//!   `SzFieldSize` is the length of a `term_to_binary({'$size', N})`
//!   blob; decoding that blob yields the actual size `N` of the term
//!   that follows.
//!
//! `ttb.erl:1874-1884` (`get_term/1`) is the canonical reader.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

use crate::ttb::error::TtbError;

/// Parsed `.ti` content.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TtbMetadata {
    /// Session config entries: `{Key :: term(), Val :: term()}` pairs,
    /// in file order.
    ///
    /// OTP's `interpret_binary/3` (`ttb.erl:1684-1693`) pattern-matches
    /// `{Key, Val}` 2-tuples and stores `Key` as the dict key without
    /// type restriction; keys are not restricted to atoms. Atom keys
    /// (e.g. `node`, `file`) are the common case, but non-atom keys
    /// are preserved verbatim.
    pub config: Vec<(Term, Term)>,
    /// Pid -> process info, accumulated across `{pid, PI}` records,
    /// in file order.
    ///
    /// Entries are stored losslessly: every `{pid, {Pid, Info}}`
    /// record in the `.ti` file produces one entry. OTP's
    /// `ttb:prepare/1` (`ttb.erl:1645`) applies last-wins semantics
    /// ("The last definition for a Pid will overwrite any previous
    /// definitions"); callers that need to reproduce that behaviour
    /// should keep only the last entry per `Pid`.
    pub pid_info: Vec<(Pid, PidInfo)>,
}

/// One pid-info record from a `.ti` file.
///
/// Note: spawn-return interception writes `{M, F, Arity}` (an
/// integer arity, not the original argument list) per
/// `observer_backend.erl:768-791`. There is no separate
/// `SpawnedAs` variant because OTP never emits `{M, F, ArgList}`
/// in this position; spawned processes flow through the `Mfa`
/// arm with their args already reduced to an arity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidInfo {
    /// `{Pid, RegisteredName}` (atom).
    Registered(Atom),
    /// `{Pid, {global, GlobalName}}`.
    Global(Term),
    /// `{Pid, {Module, Function, Arity}}` -- initial-call MFA
    /// for anonymous processes and spawn-return interception.
    Mfa {
        module: Atom,
        function: Atom,
        arity: u32,
    },
    /// Anything else; preserved verbatim.
    Other(Term),
}

/// Parse a TTB metadata (`.ti`) byte slice.
pub fn parse_metadata(bytes: &[u8]) -> Result<TtbMetadata, TtbError> {
    let mut out = TtbMetadata::default();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let frame_offset = cursor;
        let term = read_frame(bytes, &mut cursor)?;
        classify_frame(term, frame_offset, &mut out)?;
    }
    Ok(out)
}

/// Read one self-framed term, advancing `cursor`. Mirrors
/// `ttb:get_term/1`.
fn read_frame(bytes: &[u8], cursor: &mut usize) -> Result<Term, TtbError> {
    let frame_offset = *cursor;
    let size_byte = *bytes.get(*cursor).ok_or(TtbError::MetadataTruncated {
        offset: frame_offset,
        declared: 1,
        remaining: 0,
    })? as usize;
    *cursor += 1;

    let body_end = cursor
        .checked_add(size_byte)
        .ok_or_else(|| TtbError::MetadataFrameShape {
            offset: frame_offset,
            detail: "size byte wraps usize".into(),
        })?;
    if body_end > bytes.len() {
        return Err(TtbError::MetadataTruncated {
            offset: frame_offset,
            declared: size_byte,
            remaining: bytes.len() - *cursor,
        });
    }
    let body = &bytes[*cursor..body_end];
    *cursor = body_end;

    let first_term =
        erly_etf::decode_with_prefix(body).map_err(|source| TtbError::MetadataEtf {
            offset: frame_offset,
            source,
        })?;

    // Check for the long-form `'$size'` escape.
    if let Term::Tuple(fields) = &first_term
        && fields.len() == 2
        && let (Term::Atom(tag), size_term) = (&fields[0], &fields[1])
        && tag.as_str() == "$size"
    {
        let actual_size = decode_size(size_term).map_err(|d| TtbError::MetadataFrameShape {
            offset: frame_offset,
            detail: d,
        })?;
        let actual_end =
            cursor
                .checked_add(actual_size)
                .ok_or_else(|| TtbError::MetadataFrameShape {
                    offset: frame_offset,
                    detail: "$size wraps usize".into(),
                })?;
        if actual_end > bytes.len() {
            return Err(TtbError::MetadataTruncated {
                offset: frame_offset,
                declared: actual_size,
                remaining: bytes.len() - *cursor,
            });
        }
        let real_body = &bytes[*cursor..actual_end];
        *cursor = actual_end;
        let real_term =
            erly_etf::decode_with_prefix(real_body).map_err(|source| TtbError::MetadataEtf {
                offset: frame_offset,
                source,
            })?;
        return Ok(real_term);
    }
    Ok(first_term)
}

fn decode_size(term: &Term) -> Result<usize, String> {
    match term {
        Term::SmallInteger(n) => Ok(usize::from(*n)),
        Term::Integer(n) if *n >= 0 => {
            usize::try_from(*n).map_err(|_| format!("$size value out of range: {term:?}"))
        }
        Term::BigInt(b) => {
            // Accept up to 8 bytes -- realistic .ti sizes do not
            // exceed u64. Convert with `try_from` so a declared length
            // beyond `usize` (reachable on 32-bit targets) is rejected
            // instead of silently truncated.
            if !matches!(b.sign, erly_etf::Sign::Positive) || b.digits.len() > 8 {
                return Err(format!("$size value out of range: {term:?}"));
            }
            let mut v: u64 = 0;
            for (i, byte) in b.digits.iter().enumerate() {
                v |= (*byte as u64) << (i * 8);
            }
            usize::try_from(v).map_err(|_| format!("$size value out of range: {term:?}"))
        }
        other => Err(format!("$size value is not an integer: {other:?}")),
    }
}

fn classify_frame(mut term: Term, offset: usize, out: &mut TtbMetadata) -> Result<(), TtbError> {
    let fields = match &mut term {
        Term::Tuple(fields) if fields.len() == 2 => std::mem::take(fields),
        _ => {
            return Err(TtbError::MetadataFrameShape {
                offset,
                detail: "frame term is not a 2-tuple".into(),
            });
        }
    };

    // Dispatch on the well-known `pid` tag; everything else is a
    // config entry. OTP's interpret_binary/3 (ttb.erl:1684-1693)
    // accepts any `{Key, Val}` 2-tuple as a config record, so the
    // key is not required to be an atom.
    let is_pid_tag = matches!(&fields[0], Term::Atom(a) if a.as_str() == "pid");

    if is_pid_tag {
        let info_pair = match &fields[1] {
            Term::Tuple(p) if p.len() == 2 => p,
            _ => {
                return Err(TtbError::MetadataFrameShape {
                    offset,
                    detail: "pid info is not a {Pid, _} 2-tuple".into(),
                });
            }
        };
        let pid = match &info_pair[0] {
            Term::Pid(p) => p.clone(),
            _ => {
                return Err(TtbError::MetadataFrameShape {
                    offset,
                    detail: "pid info Pid slot is not a pid".into(),
                });
            }
        };
        let info = decode_pid_info(&info_pair[1]);
        out.pid_info.push((pid, info));
    } else {
        let mut fields = fields.into_iter();
        let key = fields.next().expect("2-tuple has a key");
        let value = fields.next().expect("2-tuple has a value");
        out.config.push((key, value));
    }
    Ok(())
}

fn decode_pid_info(term: &Term) -> PidInfo {
    match term {
        Term::Atom(a) => PidInfo::Registered(a.clone()),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(a) = &fields[0]
                && a.as_str() == "global"
            {
                return PidInfo::Global(fields[1].clone());
            }
            PidInfo::Other(term.clone())
        }
        Term::Tuple(fields) if fields.len() == 3 => {
            if let (Term::Atom(m), Term::Atom(f)) = (&fields[0], &fields[1]) {
                match &fields[2] {
                    Term::SmallInteger(arity) => {
                        return PidInfo::Mfa {
                            module: m.clone(),
                            function: f.clone(),
                            arity: *arity as u32,
                        };
                    }
                    Term::Integer(arity) if *arity >= 0 => {
                        return PidInfo::Mfa {
                            module: m.clone(),
                            function: f.clone(),
                            arity: *arity as u32,
                        };
                    }
                    _ => {}
                }
            }
            PidInfo::Other(term.clone())
        }
        _ => PidInfo::Other(term.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_config_moves_owned_term_fields() {
        let key_bytes = vec![1; 4096];
        let value_bytes = vec![2; 4096];
        let key_ptr = key_bytes.as_ptr();
        let value_ptr = value_bytes.as_ptr();
        let term = Term::Tuple(vec![Term::Binary(key_bytes), Term::Binary(value_bytes)]);
        let mut metadata = TtbMetadata::default();

        classify_frame(term, 0, &mut metadata).expect("config frame classifies");

        assert_eq!(metadata.config.len(), 1);
        match &metadata.config[0] {
            (Term::Binary(key), Term::Binary(value)) => {
                assert_eq!(key.as_ptr(), key_ptr);
                assert_eq!(value.as_ptr(), value_ptr);
            }
            other => panic!("expected binary config pair, got {other:?}"),
        }
    }
}
