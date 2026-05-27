//! PER complete encoder -- `encode_per_complete`.
//!
//! ## What this does
//!
//! Implements `asn1rt_nif:encode_per_complete/1`, which takes a binary
//! containing a PER bit-stream in OTP's internal packed encoding and emits
//! the final byte-aligned binary.
//!
//! ## OTP internal bit-stream format
//!
//! The input binary is NOT raw PER data; it is OTP's ASN.1 compiler's
//! intermediate representation. Each byte is an instruction:
//!
//! | Byte value | Meaning |
//! |------------|---------|
//! | `0`        | Insert one `0` bit. |
//! | `1`        | Insert one `1` bit. |
//! | `2`        | Align to next byte boundary. |
//! | `10`       | Next byte = bit count; byte after = value bits (LS-justified). |
//! | `20..=29`  | Insert N-20 octets from the following N-20 bytes. |
//! | `30`       | Next two bytes = u16 big-endian octet count; then that many bytes. |
//! | `31`       | Next byte = bit count; following bytes = value bits (MS-justified). |
//!
//! OTP source: `per_complete`, lines 135-200+ in `asn1_erl_nif.c`.
//! The full instruction set is documented in the C source switch statement.
//!
//! ## Scope
//!
//! At v0.4 the `encode_per_complete` surface is exercised by `:public_key`'s
//! generated ASN.1 modules when encoding DER structures. The implementation
//! is a faithful port of the C NIF logic.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// BIF implementation: `asn1rt_nif:encode_per_complete/1`.
///
/// Takes a binary `TagValueList` in OTP's PER internal encoding and returns
/// the completed, byte-aligned binary.
///
/// OTP source: `encode_per_complete` (NIF, lines 1202-1231) which delegates
/// to `per_complete` (lines 135-~200).
///
/// Error handling: OTP returns `{error, ErrCode}` from the NIF and the
/// Erlang wrapper calls `handle_error` which does `exit({error, {asn1, ...}})`.
/// DREAM returns an `Exception::exit` to match.
pub fn encode_per_complete(input_term: Term) -> Result<Term, Exception> {
    let bytes = match &input_term.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if bytes.is_empty() {
        return Ok(Term(Repr::Binary(vec![])));
    }
    match per_complete(&bytes) {
        Ok(out) => Ok(Term(Repr::Binary(out))),
        Err(_) => {
            // OTP handle_error: exit({error,{asn1,L}}).
            let asn1_atom = Term::atom("asn1".parse().expect("static atom"));
            let error_atom = Term::atom("error".parse().expect("static atom"));
            let inner = Term(Repr::Tuple(vec![asn1_atom, input_term]));
            let outer = Term(Repr::Tuple(vec![error_atom, inner]));
            Err(Exception::exit(outer))
        }
    }
}

/// PER complete packing.
///
/// Processes the OTP internal encoding instruction sequence and emits the
/// packed, byte-aligned output binary.
///
/// OTP source: `per_complete`, lines 135 onward.
fn per_complete(input: &[u8]) -> Result<Vec<u8>, ()> {
    let mut out: Vec<u8> = Vec::with_capacity(input.len());
    // Current partial byte being built. `bit_buf` holds the bits accumulated
    // in the current output byte; `bits_used` tracks how many bits of
    // `bit_buf` are occupied (from MSB). When `bits_used == 8`, flush.
    // OTP uses a pointer into a pre-allocated buffer; DREAM uses a Vec.
    let mut bit_buf: u8 = 0;
    let mut bits_used: u8 = 0; // 0..8; when 8, flush and reset

    // Helper: push one bit (0 or 1) into the output stream.
    macro_rules! push_bit {
        ($b:expr) => {{
            bit_buf = (bit_buf << 1) | ($b & 1);
            bits_used += 1;
            if bits_used == 8 {
                out.push(bit_buf);
                bit_buf = 0;
                bits_used = 0;
            }
        }};
    }

    // Helper: align to byte boundary (pad with 0 bits if needed).
    // Used within the instruction loop; the final alignment is inlined at
    // the end of per_complete to avoid dead-assignment warnings from the
    // reset assignments that would follow the final push.
    macro_rules! align {
        () => {{
            if bits_used != 0 {
                // Shift remaining bits to MSB and push.
                bit_buf <<= 8 - bits_used;
                out.push(bit_buf);
                bit_buf = 0;
                bits_used = 0;
            }
        }};
    }

    // Helper: push N LS-justified bits from `val`.
    macro_rules! push_ls_bits {
        ($n:expr, $val:expr) => {{
            let n = $n as u8;
            let val = $val as u8;
            // Push from MSB of the n-bit field down to LSB.
            for shift in (0..n).rev() {
                push_bit!((val >> shift) & 1);
            }
        }};
    }

    let mut i = 0usize;
    while i < input.len() {
        match input[i] {
            0 => {
                // Insert one 0-bit. OTP switch case 0.
                push_bit!(0);
            }
            1 => {
                // Insert one 1-bit. OTP switch case 1.
                push_bit!(1);
            }
            2 => {
                // Align to byte boundary. OTP switch case 2.
                align!();
            }
            10 => {
                // Next byte = bit count N; byte after = value (LS N bits).
                // OTP switch case 10, lines ~172-180.
                if i + 2 >= input.len() {
                    return Err(());
                }
                let n = input[i + 1];
                let val = input[i + 2];
                push_ls_bits!(n, val);
                i += 2;
            }
            20..=29 => {
                // Insert N-20 octets. OTP switch case 20..29 (per_insert_octets).
                let n_octets = (input[i] - 20) as usize;
                if i + n_octets >= input.len() {
                    return Err(());
                }
                for j in 1..=n_octets {
                    let byte = input[i + j];
                    // Insert all 8 bits of the byte (MSB first).
                    for shift in (0..8u8).rev() {
                        push_bit!((byte >> shift) & 1);
                    }
                }
                i += n_octets;
            }
            30 => {
                // Two-byte count then that many octets. OTP switch case 30.
                if i + 2 >= input.len() {
                    return Err(());
                }
                let count = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let start = i + 3;
                if start + count > input.len() {
                    return Err(());
                }
                for j in 0..count {
                    let byte = input[start + j];
                    for shift in (0..8u8).rev() {
                        push_bit!((byte >> shift) & 1);
                    }
                }
                i += 2 + count;
            }
            31 => {
                // Next byte = bit count N; following bytes = MS-justified bits.
                // OTP switch case 31 (per_insert_octets_as_bits).
                if i + 1 >= input.len() {
                    return Err(());
                }
                let n_bits = input[i + 1] as usize;
                let n_bytes = n_bits.div_ceil(8);
                let start = i + 2;
                if start + n_bytes > input.len() {
                    return Err(());
                }
                // Insert `n_bits` bits from `input[start..start+n_bytes]`, MSB first.
                // The bits are stored MS-justified in the byte array.
                let mut remaining = n_bits;
                for j in 0..n_bytes {
                    let byte = input[start + j];
                    let bits_in_this_byte = remaining.min(8);
                    for shift in (8 - bits_in_this_byte..8).rev() {
                        push_bit!((byte >> shift) & 1);
                    }
                    remaining = remaining.saturating_sub(8);
                }
                i += 1 + n_bytes;
            }
            _ => {
                // Unknown instruction. OTP's C switch has no default; falls
                // through to continue. DREAM treats unknown as error.
                return Err(());
            }
        }
        i += 1;
    }

    // Final alignment: flush any partial byte.
    // The reset assignments inside align!() are dead at this call site (we
    // are about to return), but they are needed when align!() is used mid-
    // stream to preserve the bit_buf/bits_used invariant. Suppress the lint
    // for this specific expansion.
    if bits_used != 0 {
        bit_buf <<= 8 - bits_used;
        out.push(bit_buf);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Empty input -> empty output.
    /// OTP source: `encode_per_complete` NIF lines 1214-1215: if in_binary.size == 0,
    /// return an empty binary.
    #[test]
    fn per_complete_empty() {
        let input = Term(Repr::Binary(vec![]));
        let result = encode_per_complete(input).expect("empty input must succeed");
        assert!(matches!(result.0, Repr::Binary(ref b) if b.is_empty()));
    }

    /// Single 1-bit -> padded to one byte (0x80).
    /// Instruction 1 (insert 1-bit), then implicit alignment at end.
    #[test]
    fn per_complete_single_one_bit() {
        let input = Term(Repr::Binary(vec![1])); // one `1` bit
        let result = encode_per_complete(input).expect("single bit");
        let bytes = match result.0 {
            Repr::Binary(b) => b,
            _ => panic!("must be binary"),
        };
        assert_eq!(bytes.len(), 1);
        assert_eq!(bytes[0], 0x80, "1 bit followed by 7 pad zeros = 0x80");
    }

    /// Eight 1-bits -> one byte 0xFF.
    #[test]
    fn per_complete_eight_ones() {
        let input = Term(Repr::Binary(vec![1, 1, 1, 1, 1, 1, 1, 1]));
        let result = encode_per_complete(input).expect("eight ones");
        let bytes = match result.0 {
            Repr::Binary(b) => b,
            _ => panic!("must be binary"),
        };
        assert_eq!(bytes, vec![0xFF]);
    }

    /// Align instruction (2) flushes partial byte.
    ///
    /// Sequence: 1, 1, 2, 1, 1
    ///
    /// - Bits `1, 1` -> bit_buf = 0b11, bits_used = 2.
    /// - Instruction `2` (align): shift left by 6 -> 0xC0, push 0xC0.
    /// - Bits `1, 1` -> bit_buf = 0b11, bits_used = 2.
    /// - End-of-input alignment: shift left by 6 -> 0xC0, push 0xC0.
    ///
    /// Expected output: [0xC0, 0xC0].
    #[test]
    fn per_complete_align_flushes() {
        let input = Term(Repr::Binary(vec![1, 1, 2, 1, 1]));
        let result = encode_per_complete(input).expect("align");
        let bytes = match result.0 {
            Repr::Binary(b) => b,
            _ => panic!("must be binary"),
        };
        assert_eq!(bytes, vec![0xC0, 0xC0]);
    }

    /// Non-binary input returns an error.
    #[test]
    fn per_complete_non_binary_returns_error() {
        let input = Term(Repr::Int(5));
        assert!(encode_per_complete(input).is_err());
    }
}
