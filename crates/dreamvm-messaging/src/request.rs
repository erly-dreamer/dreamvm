//! Associate a typed call request with its reply type.

use dreamvm_nif::{Decode, Encode};
use dreamvm_term::{Pid, Ref};

/// A synchronous request whose expected reply is known at compile time.
///
/// Define the protocol once and use it from fibers, `Node`, typed services, or
/// tests. Erlang and Elixir callers see the ordinary encoded term and may use
/// `gen_server:call` without a separate bridge protocol.
///
/// `#[derive(Request)]` with `#[reply(Type)]` generates the implementation. The
/// reply implements both [`Encode`] and [`Decode`] because servers encode it and
/// Rust callers decode it.
pub trait Request: Encode {
    /// The reply this request expects.
    type Reply: Encode + Decode;
}

/// The ordinary three-part `'$gen_call'` envelope using an alias reply tag.
///
/// Runtime adapters use this wrapper to encode both borrowed request recipes
/// and already-owned request terms through the same wire shape. It is public
/// only because those adapters live in separate crates.
#[doc(hidden)]
pub struct ProcessRequestEnvelope<'a, R: ?Sized> {
    caller: &'a Pid,
    reference: &'a Ref,
    request: &'a R,
}

impl<'a, R: ?Sized> ProcessRequestEnvelope<'a, R> {
    /// Borrow the values that form one alias-backed process request.
    pub fn new(caller: &'a Pid, reference: &'a Ref, request: &'a R) -> Self {
        Self {
            caller,
            reference,
            request,
        }
    }
}

impl<R: Encode + ?Sized> Encode for ProcessRequestEnvelope<'_, R> {
    fn owned_role_count(&self) -> usize {
        self.request.owned_role_count()
    }

    fn encode<'build>(
        &self,
        context: &mut dreamvm_nif::EncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let gen_call = context.atom(erly_symbols::Atom::known("$gen_call"))?;
        let caller = context.pid(self.caller.clone())?;
        let alias = context.atom(erly_symbols::Atom::known("alias"))?;
        let reference = context.reference(self.reference.clone())?;
        let tag = context.cons(alias, reference)?;
        let from = context.tuple(&[caller, tag])?;
        let request = self.request.encode(context)?;
        context.tuple(&[gen_call, from, request])
    }
}
