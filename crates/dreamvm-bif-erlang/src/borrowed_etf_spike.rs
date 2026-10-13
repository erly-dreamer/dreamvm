//! Diagnostic traversal inside one immutable argument loan.
//!
//! Wire rules stay in the selected ETF writer. Unsupported families and bounds
//! discard private output before the original continuation starts. Scheduling,
//! refusal and exact semantic-work accounting are deliberately unqualified.

use dreamvm_bif_traits::BifArgs;
use dreamvm_etf::{
    SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress, SelectedEtfEncodeOptions,
    SelectedEtfEncodeStream,
};
use dreamvm_term::{
    LexicalTermClass as Class, RegionSetListItem as Item, RegionSetListVisit as Visit,
    RegionSetNumber, RegionSetTermRef,
};

const MAX_VALUES: usize = 64 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_WIRE: usize = 4 * 1024 * 1024;

fn push(stream: &mut SelectedEtfEncodeStream, event: Event) -> Result<(), ()> {
    stream.push(event).map_err(|_| ())
}

fn value(
    term: &RegionSetTermRef<'_>,
    stream: &mut SelectedEtfEncodeStream,
    work: &mut usize,
    depth: usize,
) -> Result<(), ()> {
    *work += 1;
    if *work > MAX_VALUES || depth > MAX_DEPTH {
        return Err(());
    }
    if let Some(small) = term.as_small() {
        return push(stream, Event::Small(small));
    }
    if term.is_nil() {
        return push(stream, Event::Nil);
    }
    if let Some(atom) = term.as_atom().map_err(|_| ())? {
        return push(stream, Event::Atom(atom));
    }
    match term.class().map_err(|_| ())? {
        Class::Integer | Class::Float => match term.as_number().map_err(|_| ())? {
            Some(RegionSetNumber::Small(small)) => push(stream, Event::Small(small)),
            Some(RegionSetNumber::Float(float)) => push(stream, Event::Float(float)),
            Some(RegionSetNumber::BigInt(big)) => {
                let (sign, limbs) = big.to_u64_digits();
                let sign = if sign == num_bigint::Sign::Minus {
                    dreamvm_term::FragmentBigIntSign::Negative
                } else {
                    dreamvm_term::FragmentBigIntSign::Positive
                };
                push(
                    stream,
                    Event::BeginBigInt {
                        sign,
                        limb_count: limbs.len(),
                    },
                )?;
                for limb in limbs {
                    push(stream, Event::BigIntLimb(limb))?;
                }
                push(stream, Event::EndBigInt)
            }
            None => Err(()),
        },
        Class::Tuple { arity } => {
            push(stream, Event::BeginTuple { arity })?;
            for index in 0..arity {
                term.with_tuple_element(index, |child| value(&child, stream, work, depth + 1))
                    .map_err(|_| ())?
                    .ok_or(())??;
            }
            push(stream, Event::End)
        }
        Class::ListCell => {
            let mut bytes_only = true;
            let shape = term
                .visit_list(MAX_VALUES, |item| {
                    if let Item::Element(head) = item {
                        bytes_only &= head.as_small().is_some_and(|v| u8::try_from(v).is_ok());
                    }
                    true
                })
                .map_err(|_| ())?;
            let length = match shape {
                Visit::Proper { elements } | Visit::Improper { elements } => elements,
                _ => return Err(()),
            };
            if bytes_only && length <= u16::MAX as usize && matches!(shape, Visit::Proper { .. }) {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(length).map_err(|_| ())?;
                let walked = term
                    .visit_list(MAX_VALUES, |item| {
                        if let Item::Element(head) = item {
                            bytes.push(head.as_small().expect("unchanged byte list") as u8);
                        }
                        true
                    })
                    .map_err(|_| ())?;
                if walked != shape {
                    return Err(());
                }
                *work += length;
                if *work > MAX_VALUES {
                    return Err(());
                }
                push(stream, Event::BeginString { byte_len: length })?;
                push(stream, Event::StringChunk(bytes.into_boxed_slice()))?;
                return push(stream, Event::EndString);
            }
            push(stream, Event::BeginList { length })?;
            let mut failure = false;
            let walked = term
                .visit_list(MAX_VALUES, |item| {
                    let child = match item {
                        Item::Element(child) | Item::ImproperTail(child) => child,
                    };
                    failure = value(&child, stream, work, depth + 1).is_err();
                    !failure
                })
                .map_err(|_| ())?;
            if failure || walked != shape {
                return Err(());
            }
            if matches!(shape, Visit::Proper { .. }) {
                push(stream, Event::Nil)?;
            }
            push(stream, Event::End)
        }
        Class::Binary { bit_len } if bit_len.is_multiple_of(8) => {
            push(
                stream,
                Event::BeginBinary {
                    bit_len,
                    iovec_scatter: false,
                },
            )?;
            term.with_binary_bytes(|bytes| -> Result<(), ()> {
                for chunk in bytes.chunks(8) {
                    *work += 1;
                    if *work > MAX_VALUES {
                        return Err(());
                    }
                    let mut word = [0; 8];
                    word[..chunk.len()].copy_from_slice(chunk);
                    push(
                        stream,
                        Event::BinaryChunk {
                            bits: u64::from_be_bytes(word),
                            width: (chunk.len() * 8) as u8,
                        },
                    )?;
                }
                Ok(())
            })
            .map_err(|_| ())?
            .ok_or(())??;
            push(stream, Event::EndBinary)
        }
        // MagicRef publication, VM identity, maps, funs, partial bitstrings and
        // native records remain in the original selected continuation.
        _ => Err(()),
    }
}

pub(crate) fn try_encode(args: BifArgs<'_>) -> Option<Vec<u8>> {
    let mut stream =
        SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), MAX_WIRE);
    args.with_term_ref(0, |term| {
        term.with_joined(|term| value(term, &mut stream, &mut 0, 0))
    })
    .ok()?
    .ok()?;
    let mut finish = stream.finish().ok()?;
    let encoded = loop {
        match finish.resume(MAX_WIRE) {
            SelectedEtfEncodeFinishProgress::Pending { session, .. } => finish = session,
            SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => break encoded,
            SelectedEtfEncodeFinishProgress::Failed { .. } => return None,
        }
    };
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(encoded.wire_len()).ok()?;
    let (chunks, _empty_magic_cursor) = encoded.into_parts();
    for chunk in chunks {
        bytes.extend_from_slice(chunk.as_ref());
    }
    Some(bytes)
}
