//! Owned request and completion for a native process entering interpreted BEAM.

pub use dreamvm_messaging::{
    ProcessApplyArguments, ProcessApplyError, ProcessApplyResult, ProcessApplyTarget,
};
use tokio::sync::oneshot;

/// One completion producer. Closing it wakes the original Rust continuation.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessApplyAck(oneshot::Sender<ProcessApplyResult>);

impl ProcessApplyAck {
    /// Create the one producer and its original receiver.
    #[doc(hidden)]
    pub fn channel() -> (Self, oneshot::Receiver<ProcessApplyResult>) {
        let (sender, receiver) = oneshot::channel();
        (Self(sender), receiver)
    }

    /// Publish a terminal after resident and heap loans have ended.
    #[doc(hidden)]
    pub fn complete(self, result: ProcessApplyResult) {
        if let Err(result) = self.0.send(result)
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

/// One owned application and its original completion.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessApplyRequest {
    /// A nonwrapping context operation identity, including cancellation.
    pub generation: u64,
    /// Target qualified by the ordinary interpreter under the original pid.
    pub target: ProcessApplyTarget,
    /// Independently owned arguments, never borrowed resident words.
    pub arguments: ProcessApplyArguments,
    /// Whether an exception resumes the original Rust continuation.
    pub caught: bool,
    /// Original single-use completion.
    pub ack: ProcessApplyAck,
}

/// Argument encoder for ETF terms passed to process application.
pub struct EtfArgsEncode(pub Vec<erly_etf::Term>);

fn encode_etf_term<'build>(
    term: &erly_etf::Term,
    context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match term {
        erly_etf::Term::SmallInteger(n) => context.unsigned(u64::from(*n)),
        erly_etf::Term::Integer(n) => context.signed(i64::from(*n)),
        erly_etf::Term::BigInt(b) => {
            let sign = match b.sign {
                erly_etf::Sign::Positive => num_bigint::Sign::Plus,
                erly_etf::Sign::Negative => num_bigint::Sign::Minus,
            };
            let bigint = num_bigint::BigInt::from_bytes_le(sign, &b.digits);
            context.bigint(bigint)
        }
        erly_etf::Term::Float(f) => context.float(f.value()),
        erly_etf::Term::Atom(a) => context.atom(a.clone()),
        erly_etf::Term::Nil => context.nil(),
        erly_etf::Term::Binary(bytes) => context.binary(bytes.clone()),
        erly_etf::Term::Tuple(elements) => {
            let mut built = Vec::with_capacity(elements.len());
            for elem in elements {
                built.push(encode_etf_term(elem, context)?);
            }
            context.tuple(&built)
        }
        erly_etf::Term::List { elements, tail } => {
            let mut current = encode_etf_term(tail, context)?;
            for elem in elements.iter().rev() {
                let head = encode_etf_term(elem, context)?;
                current = context.cons(head, current)?;
            }
            Ok(current)
        }
        erly_etf::Term::Pid(p) => context.pid(dreamvm_term::Pid::external(p.clone())),
        erly_etf::Term::Reference(r) => context.reference(dreamvm_term::Ref::external(r.clone())),
        erly_etf::Term::Port(p) => context.port(dreamvm_term::Port::external(p.clone())),
        erly_etf::Term::Map(pairs) => {
            let mut built = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let key = encode_etf_term(k, context)?;
                let value = encode_etf_term(v, context)?;
                built.push((key, value));
            }
            let comparisons = pairs.len().saturating_mul(pairs.len());
            context.canonical_map(
                &built,
                dreamvm_term::CanonicalMapBuildBudget::new(
                    pairs.len(),
                    comparisons,
                    usize::MAX,
                    usize::MAX,
                ),
            )
        }
        _ => Err(dreamvm_term::RegionSetTermBuildRejection::Capacity),
    }
}

impl dreamvm_nif::Encode for EtfArgsEncode {
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let mut tail = context.nil()?;
        for term in self.0.iter().rev() {
            let item = encode_etf_term(term, context)?;
            tail = context.cons(item, tail)?;
        }
        Ok(tail)
    }
}
