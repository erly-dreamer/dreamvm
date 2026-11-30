//! Filename composition for `prim_file:internal_normalize_utf8/1`.
//!
//! OTP composes decomposed filenames (as macOS returns them) with a fixed
//! table compiled into the emulator, not with Unicode NFC: it never decomposes,
//! never reorders combining marks, and only composes Basic Multilingual Plane
//! sequences of up to four code points that the table lists. [`compose`]
//! reproduces that algorithm (`do_utf8_to_list_normalize` in OTP's
//! `erl_unicode.c`) over the generated [`table`], scanning from the end of the
//! name and holding at most four pending code points.

mod table;

use table::{CANDIDATE_MAP, CANDIDATE_MAP_OFFSET, COMPOSE};

/// The result of matching pending code points (last first) against the table.
enum Match {
    /// No table path starts with these code points.
    No,
    /// A table path continues past these code points.
    Maybe,
    /// The first `len + 1` pending code points compose to `cp`.
    ///
    /// OTP reports a composition by the index of its last matched code point,
    /// and its fallback scans advance by that index, so the last matched code
    /// point is emitted again (`a`, U+0303, U+0301 becomes `[97, 227, 769]`).
    /// [`compose`] keeps that arithmetic so its output matches the pinned
    /// emulator.
    Composed { len: usize, cp: u16 },
}

fn is_candidate(cp: u32) -> bool {
    if cp > 4023 {
        return cp == 12441 || cp == 12442;
    }
    let Some(index) = (cp / 32).checked_sub(CANDIDATE_MAP_OFFSET) else {
        return false;
    };
    CANDIDATE_MAP
        .get(index as usize)
        .is_some_and(|word| word & (1 << (cp % 32)) != 0)
}

/// Walks the composition tree along `pending` (last code point first).
fn translate(pending: &[u16]) -> Match {
    for end in 1..=pending.len() {
        let Ok(at) = COMPOSE.binary_search_by(|(path, _)| path.cmp(&&pending[..end])) else {
            return Match::No;
        };
        let res = COMPOSE[at].1;
        if res != 0 {
            return match end - 1 {
                0 => Match::No,
                len => Match::Composed { len, cp: res },
            };
        }
    }
    Match::Maybe
}

/// Emits `pending` after a failed composition, composing any later run that
/// matches by itself. Returns the run still waiting for more code points.
fn flush(out: &mut Vec<u32>, pending: &[u16], keep_maybe: bool) -> usize {
    out.push(u32::from(pending[0]));
    let mut i = 1;
    while i < pending.len() {
        if !is_candidate(u32::from(pending[i])) {
            out.push(u32::from(pending[i]));
            i += 1;
            continue;
        }
        match translate(&pending[i..]) {
            Match::Composed { len, cp } => {
                out.push(u32::from(cp));
                i += len;
            }
            Match::Maybe if keep_maybe => return i,
            Match::No | Match::Maybe => {
                out.push(u32::from(pending[i]));
                i += 1;
            }
        }
    }
    pending.len()
}

/// Composes `chars` the way OTP's filename normalization does.
pub(crate) fn compose(chars: &[u32]) -> Vec<u32> {
    // Built back to front, like OTP's list construction, then reversed.
    let mut out = Vec::with_capacity(chars.len());
    let mut pending = [0u16; 4];
    let mut n = 0;
    for &cp in chars.iter().rev() {
        if n == 0 {
            match u16::try_from(cp) {
                Ok(small) if is_candidate(cp) => {
                    pending[0] = small;
                    n = 1;
                }
                _ => out.push(cp),
            }
            continue;
        }
        let Ok(small) = u16::try_from(cp) else {
            // Outside the BMP: nothing composes across it.
            flush(&mut out, &pending[..n], false);
            out.push(cp);
            n = 0;
            continue;
        };
        pending[n] = small;
        n += 1;
        match translate(&pending[..n]) {
            Match::Composed { cp, .. } => {
                out.push(u32::from(cp));
                n = 0;
            }
            Match::Maybe => {}
            Match::No => {
                let kept = flush(&mut out, &pending[..n], true);
                pending.copy_within(kept..n, 0);
                n -= kept;
            }
        }
    }
    if n > 0 {
        flush(&mut out, &pending[..n], false);
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::compose;

    #[test]
    fn composes_only_what_the_otp_table_lists() {
        // Values from `prim_file:internal_normalize_utf8/1` on pinned OTP.
        let cases: &[(&[u32], &[u32])] = &[
            (&[101, 769], &[233]),
            (&[97, 769, 803], &[225, 803]),
            (&[97, 803, 769], &[7841, 769]),
            (&[65, 778, 769], &[506]),
            // OTP's fallback scan re-emits the base it just composed.
            (&[97, 771, 769], &[97, 227, 769]),
            (&[8491], &[8491]),
            (&[4352, 4449], &[4352, 4449]),
            (&[7691, 803], &[7691, 803]),
            (&[832], &[832]),
            (&[119_134], &[119_134]),
        ];
        for (input, want) in cases {
            assert_eq!(compose(input), *want, "input {input:?}");
        }
    }
}
