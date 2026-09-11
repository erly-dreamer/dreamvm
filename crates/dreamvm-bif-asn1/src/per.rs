//! PER complete encoder: the `encode_per_complete` BIF body.
//!
//! Implements `asn1rt_nif:encode_per_complete/1`, which takes an iolist
//! holding a PER bit-stream in OTP's internal packed encoding and emits the
//! final byte-aligned binary.
//!
//! # OTP internal bit-stream format
//!
//! The input binary is not raw PER data; it is the ASN.1 compiler's
//! intermediate representation. Each byte is an instruction opcode followed
//! by a fixed number of operand bytes:
//!
//! | Opcode | Operands | Meaning |
//! |--------|----------|---------|
//! | `0`    | (none)   | Insert one `0` bit. |
//! | `1`    | (none)   | Insert one `1` bit. |
//! | `2`    | (none)   | Align to next byte boundary. |
//! | `10`   | NB, V    | Insert the NB least-significant bits of value V. |
//! | `20`   | C, ...   | C = 1-byte count; insert C octets (byte-aligned). |
//! | `21`   | C1,C2,...| C = 2-byte big-endian count; insert C octets. |
//! | `30`   | U, C, ...| U = unused rightmost bits, C = 1-byte octet count; insert C octets dropping the U rightmost bits of the last. |
//! | `31`   | U,C1,C2,.| U = unused rightmost bits, C = 2-byte octet count; as opcode 30. |
//! | `40`   | DL,NB,...| DL = desired bit length, NB = 1-byte count of 0/1 bytes; insert NB bits padded/truncated to DL bits. |
//! | `41`   | DL,NB1,NB2| as 40, 2-byte NB. |
//! | `42`   | DL1,DL2,NB| as 40, 2-byte DL. |
//! | `43`   | DL1,DL2,NB1,NB2| as 40, 2-byte DL and NB. |
//! | `45`   | DL,NB,...| DL = desired bit length, NB = 1-byte raw byte count; insert DL leftmost bits of the NB bytes, padding with zeros. |
//! | `46`   | DL1,DL2,NB| as 45, 2-byte DL. |
//! | `47`   | DL1,DL2,NB1,NB2| as 45, 2-byte DL and NB. |
//!
//! # State model
//!
//! The implementation mirrors the NIF's pointer/`unused` model. [`PerWriter`]
//! owns an output `Vec<u8>` whose last element is the byte currently being
//! filled (always present, initialised to `0x00`). `unused` is the number of
//! rightmost bits of that byte still unassigned (`1..=8`); bits fill from the
//! most-significant end.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::iolist::flatten_iolist;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::iolist::{SelectedIolistFailure, flatten_iolist_ref};

/// The integer error code `encode_per_complete` surfaces in the
/// `{error, Code}` tuple on a malformed instruction stream.
///
/// On a malformed stream the NIF emits `{error, '1'}`, where `'1'` is the
/// ASCII character literal, i.e. 49. The allocation-failure branch that OTP
/// uses to produce `{error, 0}` cannot occur in DREAM's allocating `Vec`
/// model, so the observable error code is always 49. The exported function is
/// the NIF itself, so this is returned as a normal value rather than an exit.
const PER_ASN1_ERROR_CODE: i64 = '1' as i64;

/// BIF implementation of `asn1rt_nif:encode_per_complete/1`.
///
/// Takes an iolist in OTP's PER internal encoding and returns the completed,
/// byte-aligned binary. A malformed instruction stream returns
/// `{error, 49}` as a normal value rather than raising, because the exported
/// function is the NIF itself.
///
/// # Errors
///
/// Returns [`Err`] only when the argument is not an `iolist()`/`binary()`,
/// in which case it raises `badarg`. Malformed instruction streams are not
/// errors: they produce `{error, 49}` as a value.
#[dreamvm_bif_macro::bif(
    module = "asn1rt_nif",
    name = "encode_per_complete",
    arity = 1,
    cost = 10
)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn encode_per_complete(input_term: Term) -> Result<Term, Exception> {
    // OTP: enif_inspect_iolist_as_binary -- accepts binaries and iolists.
    // Line 1208. Returns badarg only when the term cannot be flattened.
    let bytes = match flatten_iolist(&input_term) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    if bytes.is_empty() {
        // OTP line 1214-1215: empty input -> empty binary.
        return Ok(Term::binary(Vec::new()));
    }
    match per_complete(&bytes) {
        Ok(out) => Ok(Term::binary(out)),
        Err(()) => {
            // OTP lines 1220-1222: {error, '1'} = {error, 49} for ASN1_ERROR,
            // returned as a normal value.
            let error_atom = Term::atom("error".parse().expect("static atom"));
            let tuple = Term::tuple(vec![error_atom, Term::int(PER_ASN1_ERROR_CODE)]);
            Ok(tuple)
        }
    }
}

/// Selected lexical `asn1rt_nif:encode_per_complete/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "asn1rt_nif",
    name = "encode_per_complete",
    arity = 1,
    cost = 10
)]
pub fn encode_per_complete_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let bytes = match args.with_term_ref(0, flatten_iolist_ref) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(SelectedIolistFailure::Invalid)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid iolist leaves the exception terminal available");
        }
        Ok(Err(
            SelectedIolistFailure::Allocation
            | SelectedIolistFailure::Projection(RegionSetTermProjectionRejection::Allocation),
        )) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("an iolist resource failure leaves the exception terminal available");
        }
        Ok(Err(SelectedIolistFailure::Projection(_))) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an iolist invariant failure leaves the exception terminal available");
        }
        Err(failure) => return selected_access_failure(call, failure),
    };
    let output = if bytes.is_empty() {
        Vec::new()
    } else {
        match per_complete(&bytes) {
            Ok(output) => output,
            Err(()) => return selected_per_error(call, args),
        }
    };
    call.return_binary(args, output)
        .unwrap_or_else(|failure| selected_terminal_failure(call, failure))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_per_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom("error".parse().expect("static error atom"))?;
        let code = builder.small(PER_ASN1_ERROR_CODE)?;
        let result = builder.tuple(&[error, code])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_terminal_failure(call, failure))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_terminal_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(RegionSetTermBuildRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        NativeCallInstallRejection::Build(_)
        | NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected prepublication build leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_access_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: BifArgAccessRejection,
) -> NativeOutcome<'call> {
    let exception = match failure {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected lexical projection leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// Bit writer -- direct port of the C `ptr`/`unused` model.
// ---------------------------------------------------------------------------

/// Output accumulator mirroring the C NIF's `ptr`/`unused` pair.
///
/// `out` always has at least one byte; `out.last()` is the byte currently
/// being filled. `unused` is how many of that byte's rightmost bits are still
/// unassigned (`1..=8`). Bits fill from the MSB downward.
struct PerWriter {
    out: Vec<u8>,
    unused: u8,
}

impl PerWriter {
    fn new(capacity: usize) -> Self {
        // C: *ptr = 0x00; ptr starts at out_binary->data, unused = 8.
        let mut out = Vec::with_capacity(capacity.max(1));
        out.push(0x00);
        PerWriter { out, unused: 8 }
    }

    /// Advance to a fresh zero byte. C idiom: `*++ptr = 0x00`.
    fn next_byte(&mut self) {
        self.out.push(0x00);
    }

    /// OR `bits` into the current byte.
    fn or_cur(&mut self, bits: u8) {
        let last = self.out.last_mut().expect("writer always has a byte");
        *last |= bits;
    }

    /// Insert one bit. C `per_complete` cases 0 and 1.
    fn push_bit(&mut self, one: bool) {
        if self.unused == 1 {
            if one {
                self.or_cur(1);
            }
            self.unused = 8;
            self.next_byte();
        } else {
            if one {
                self.or_cur(1 << (self.unused - 1));
            }
            self.unused -= 1;
        }
    }

    /// Align to the next byte boundary. C `per_complete` case 2.
    fn align(&mut self) {
        if self.unused != 8 {
            self.next_byte();
            self.unused = 8;
        }
    }

    /// Insert the `no_bits` least-significant bits of `val`.
    /// C source: `per_insert_least_sign_bits`.
    fn insert_least_sign_bits(&mut self, no_bits: u8, val: u8) {
        let unused = self.unused;
        if no_bits < unused {
            self.or_cur(val << (unused - no_bits));
            self.unused = unused - no_bits;
        } else if no_bits == unused {
            self.or_cur(val);
            self.unused = 8;
            self.next_byte();
        } else {
            self.or_cur(val >> (no_bits - unused));
            self.next_byte();
            self.or_cur(val << (8 - (no_bits - unused)));
            self.unused = 8 - (no_bits - unused);
        }
    }

    /// Pad `no_bits` zero bits. C source: `per_pad_bits`.
    fn pad_bits(&mut self, mut no_bits: u32) {
        while no_bits > 0 {
            if self.unused == 1 {
                self.unused = 8;
                self.next_byte();
            } else {
                self.unused -= 1;
            }
            no_bits -= 1;
        }
    }

    /// Insert the most-significant `no_bits` bits of `val`.
    /// C source: `per_insert_most_sign_bits`.
    fn insert_most_sign_bits(&mut self, no_bits: u8, val: u8) {
        let unused = self.unused;
        if no_bits < unused {
            self.or_cur(val >> (8 - unused));
            self.unused = unused - no_bits;
        } else if no_bits == unused {
            self.or_cur(val >> (8 - unused));
            self.unused = 8;
            self.next_byte();
        } else {
            self.or_cur(val >> (8 - unused));
            self.next_byte();
            self.or_cur(val << unused);
            self.unused = 8 - (no_bits - unused);
        }
    }

    /// Insert `no_bytes` whole octets, byte-aligning first.
    /// C source: `per_insert_octets`.
    fn insert_octets(&mut self, no_bytes: usize, input: &[u8]) {
        if self.unused != 8 {
            self.next_byte();
            self.unused = 8;
        }
        // Aligned: each octet becomes its own filled byte, then a fresh zero
        // byte is opened (mirroring `*ptr = b; *++ptr = 0x00`).
        for &b in &input[..no_bytes] {
            self.or_cur(b);
            self.next_byte();
        }
    }

    /// Insert `no_bytes` octets without aligning first.
    /// C source: `per_insert_octets_unaligned`.
    fn insert_octets_unaligned(&mut self, no_bytes: usize, input: &[u8]) {
        let unused = self.unused;
        for &val in &input[..no_bytes] {
            if unused == 8 {
                self.or_cur(val);
                self.next_byte();
            } else {
                self.or_cur(val >> (8 - unused));
                self.next_byte();
                self.or_cur(val << unused);
            }
        }
        // unused is unchanged by an unaligned octet run (each byte consumes
        // exactly 8 bits). C leaves *unused as passed in.
    }

    /// Insert `no_bytes` octets, excluding the rightmost `in_unused` bits of
    /// the last octet. C source: `per_insert_octets_except_unused`.
    fn insert_octets_except_unused(&mut self, no_bytes: usize, input: &[u8], in_unused: u8) {
        if in_unused == 0 {
            self.insert_octets_unaligned(no_bytes, input);
            return;
        }
        // Insert all but the last octet unaligned, then the last octet's
        // most-significant (8 - in_unused) bits via the inlined tail logic.
        self.insert_octets_unaligned(no_bytes - 1, &input[..no_bytes - 1]);
        let val = input[no_bytes - 1];
        let no_bits = 8 - in_unused;
        let unused = self.unused;
        if no_bits < unused {
            self.or_cur(val >> (8 - unused));
            self.unused = unused - no_bits;
        } else if no_bits == unused {
            self.or_cur(val >> (8 - unused));
            self.next_byte();
            self.unused = 8;
        } else {
            self.or_cur(val >> (8 - unused));
            self.next_byte();
            self.or_cur(val << unused);
            self.unused = 8 - (no_bits - unused);
        }
    }

    /// Insert `no_bytes` bytes (each 0 or 1) as single bits.
    /// C source: `per_insert_octets_as_bits`.
    fn insert_octets_as_bits(&mut self, no_bytes: usize, input: &[u8]) -> Result<(), ()> {
        for &b in &input[..no_bytes] {
            match b {
                0 => self.push_bit(false),
                1 => self.push_bit(true),
                _ => return Err(()),
            }
        }
        Ok(())
    }

    /// Exact-length bit insertion. C source:
    /// `per_insert_octets_as_bits_exact_len`.
    ///
    /// Each input byte is a single 0/1 bit. The result is exactly
    /// `desired_len` bits, padding with zeros or truncating as needed.
    fn insert_octets_as_bits_exact_len(
        &mut self,
        desired_len: usize,
        in_buff_len: usize,
        input: &[u8],
    ) -> Result<(), ()> {
        use std::cmp::Ordering;
        match desired_len.cmp(&in_buff_len) {
            Ordering::Equal => self.insert_octets_as_bits(in_buff_len, input)?,
            Ordering::Greater => {
                self.insert_octets_as_bits(in_buff_len, input)?;
                self.pad_bits((desired_len - in_buff_len) as u32);
            }
            Ordering::Less => {
                self.insert_octets_as_bits(desired_len, input)?;
                // C advances in_ptr by (in_buff_len - desired_len); the caller
                // consumes `in_buff_len` bytes regardless, so nothing to do.
            }
        }
        Ok(())
    }

    /// Insert `desired_no` bits taken from `no_bytes` raw bytes (MS-first),
    /// padding with zeros if `desired_no` exceeds the available bits.
    /// C source: `per_insert_bits_as_bits`.
    fn insert_bits_as_bits(&mut self, desired_no: usize, no_bytes: usize, input: &[u8]) {
        use std::cmp::Ordering;
        match desired_no.cmp(&(no_bytes * 8)) {
            Ordering::Equal => {
                self.insert_octets_unaligned(no_bytes, input);
            }
            Ordering::Less => {
                let whole = desired_no / 8;
                self.insert_octets_unaligned(whole, input);
                // C: val = *++in_ptr after the whole octets -> input[whole].
                let val = if whole < input.len() { input[whole] } else { 0 };
                let no_bits = (desired_no % 8) as u8;
                self.insert_most_sign_bits(no_bits, val);
            }
            Ordering::Greater => {
                self.insert_octets_unaligned(no_bytes, input);
                self.pad_bits((desired_no - no_bytes * 8) as u32);
            }
        }
    }

    /// Finalise: produce the octet-aligned output buffer.
    /// C source: `per_complete` tail.
    fn finish(self) -> Vec<u8> {
        // C: ptr points at the current (partially or fully unused) byte.
        // length = (ptr - data). If unused == 8 and ptr != data, the current
        // byte is empty and excluded; otherwise the current byte is included
        // (ptr++ then length = ptr - data).
        let ptr = self.out.len() - 1; // index of the current byte
        let len = if self.unused == 8 && ptr != 0 {
            ptr
        } else {
            ptr + 1
        };
        let mut out = self.out;
        out.truncate(len);
        out
    }
}

// ---------------------------------------------------------------------------
// Instruction-stream driver.
// ---------------------------------------------------------------------------

/// PER complete packing. Processes the OTP internal-encoding instruction
/// sequence and emits the packed, byte-aligned output binary.
///
/// C source: `per_complete`.
fn per_complete(input: &[u8]) -> Result<Vec<u8>, ()> {
    let mut w = PerWriter::new(input.len());
    let mut i = 0usize;

    // Helper closures cannot borrow `input`/`i` mutably and be reused easily;
    // operand reads are inlined per arm with explicit bounds checks. A missing
    // operand byte is a malformed stream -> ASN1_ERROR (the C code's `counter`
    // underflow guards map to these bounds checks).
    macro_rules! need {
        ($n:expr) => {
            if i + $n >= input.len() {
                return Err(());
            }
        };
    }

    while i < input.len() {
        match input[i] {
            0 => w.push_bit(false),
            1 => w.push_bit(true),
            2 => w.align(),
            10 => {
                // NB, V. C lines 186-199.
                need!(2);
                let no_bits = input[i + 1];
                let val = input[i + 2];
                w.insert_least_sign_bits(no_bits, val);
                i += 2;
            }
            20 => {
                // 1-byte count + count octets. C lines 201-213.
                need!(1);
                let no_bytes = input[i + 1] as usize;
                // C: counter -= (no_bytes + 1); checks counter < 0.
                let start = i + 2;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets(no_bytes, &input[start..]);
                i += 1 + no_bytes;
            }
            21 => {
                // 2-byte big-endian count + count octets. C lines 215-229.
                need!(2);
                let no_bytes = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let start = i + 3;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets(no_bytes, &input[start..]);
                i += 2 + no_bytes;
            }
            30 => {
                // U, 1-byte count, count octets. C lines 231-246.
                need!(2);
                let in_unused = input[i + 1];
                let no_bytes = input[i + 2] as usize;
                let start = i + 3;
                if no_bytes == 0 || start + no_bytes > input.len() {
                    // C requires at least one octet (it reads input[no_bytes-1]).
                    return Err(());
                }
                w.insert_octets_except_unused(no_bytes, &input[start..], in_unused);
                i += 2 + no_bytes;
            }
            31 => {
                // U, 2-byte count, count octets. C lines 248-265.
                need!(3);
                let in_unused = input[i + 1];
                let no_bytes = ((input[i + 2] as usize) << 8) | (input[i + 3] as usize);
                let start = i + 4;
                if no_bytes == 0 || start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets_except_unused(no_bytes, &input[start..], in_unused);
                i += 3 + no_bytes;
            }
            40 => {
                // DL, 1-byte NB, NB bit-bytes. C lines 267-304.
                need!(2);
                let desired_len = input[i + 1] as usize;
                let no_bytes = input[i + 2] as usize;
                let start = i + 3;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets_as_bits_exact_len(desired_len, no_bytes, &input[start..])?;
                i += 2 + no_bytes;
            }
            41 => {
                // DL, 2-byte NB. C lines 306-332.
                need!(3);
                let desired_len = input[i + 1] as usize;
                let no_bytes = ((input[i + 2] as usize) << 8) | (input[i + 3] as usize);
                let start = i + 4;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets_as_bits_exact_len(desired_len, no_bytes, &input[start..])?;
                i += 3 + no_bytes;
            }
            42 => {
                // 2-byte DL, 1-byte NB. C lines 334-360.
                need!(3);
                let desired_len = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let no_bytes = input[i + 3] as usize;
                let start = i + 4;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets_as_bits_exact_len(desired_len, no_bytes, &input[start..])?;
                i += 3 + no_bytes;
            }
            43 => {
                // 2-byte DL, 2-byte NB. C lines 362-390.
                need!(4);
                let desired_len = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let no_bytes = ((input[i + 3] as usize) << 8) | (input[i + 4] as usize);
                let start = i + 5;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_octets_as_bits_exact_len(desired_len, no_bytes, &input[start..])?;
                i += 4 + no_bytes;
            }
            45 => {
                // DL, 1-byte NB, NB raw bytes. C lines 392-420.
                need!(2);
                let desired_len = input[i + 1] as usize;
                let no_bytes = input[i + 2] as usize;
                let start = i + 3;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_bits_as_bits(desired_len, no_bytes, &input[start..]);
                i += 2 + no_bytes;
            }
            46 => {
                // 2-byte DL, 1-byte NB. C lines 422-448.
                need!(3);
                let desired_len = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let no_bytes = input[i + 3] as usize;
                let start = i + 4;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_bits_as_bits(desired_len, no_bytes, &input[start..]);
                i += 3 + no_bytes;
            }
            47 => {
                // 2-byte DL, 2-byte NB. C lines 450-478.
                need!(4);
                let desired_len = ((input[i + 1] as usize) << 8) | (input[i + 2] as usize);
                let no_bytes = ((input[i + 3] as usize) << 8) | (input[i + 4] as usize);
                let start = i + 5;
                if start + no_bytes > input.len() {
                    return Err(());
                }
                w.insert_bits_as_bits(desired_len, no_bytes, &input[start..]);
                i += 4 + no_bytes;
            }
            _ => {
                // C default: return ASN1_ERROR (line 480-481).
                return Err(());
            }
        }
        i += 1;
    }

    Ok(w.finish())
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprOwned;

    /// Helper: run `encode_per_complete` over raw instruction bytes and return
    /// the output bytes, asserting success.
    fn complete(bytes: &[u8]) -> Vec<u8> {
        let result = encode_per_complete_inner(Term::binary(bytes.to_vec()))
            .expect("encode_per_complete must succeed");
        match result.into_repr_owned() {
            ReprOwned::Binary(b) => b,
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    /// Empty input -> empty output. OTP line 1214-1215.
    #[test]
    fn empty_input() {
        assert_eq!(complete(&[]), Vec::<u8>::new());
    }

    /// Single 1-bit -> 0x80. (Differential: OTP 29.0.5 `<<1>>` -> `<<128>>`.)
    #[test]
    fn single_one_bit() {
        assert_eq!(complete(&[1]), vec![0x80]);
    }

    /// Eight 1-bits -> 0xFF.
    #[test]
    fn eight_ones() {
        assert_eq!(complete(&[1, 1, 1, 1, 1, 1, 1, 1]), vec![0xFF]);
    }

    /// Align flushes a partial byte. (OTP 29.0.5 `<<1,1,2,1,1>>` -> `<<192,192>>`.)
    #[test]
    fn align_flushes() {
        assert_eq!(complete(&[1, 1, 2, 1, 1]), vec![0xC0, 0xC0]);
    }

    /// Non-iolist input returns badarg.
    #[test]
    fn non_iolist_input_errors() {
        assert!(encode_per_complete_inner(Term::int(5)).is_err());
    }
}
