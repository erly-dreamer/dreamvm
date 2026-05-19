//! `catch_unwind` infrastructure for consumer-supplied handler callbacks.

use std::panic::{UnwindSafe, catch_unwind};

use crate::events::{HandlerContext, HandlerKind};

/// Payload from a handler panic, normalised to a `String`.
#[allow(dead_code)]
pub(crate) type HandlerPanicPayload = String;

/// Invoke a consumer-supplied handler closure, catching any panic.
#[allow(dead_code)]
///
/// Returns `(result, None)` on success. On panic, returns `(default, Some(payload))`
/// where `payload` is the panic message normalised to a `String`.
///
/// `kind` and `context` are supplied to caller for event construction; they are
/// not consumed by this function.
pub(crate) fn invoke_handler<F, R>(
    _kind: HandlerKind,
    _context: HandlerContext,
    default: R,
    f: F,
) -> (R, Option<HandlerPanicPayload>)
where
    F: FnOnce() -> R + UnwindSafe,
{
    match catch_unwind(f) {
        Ok(result) => (result, None),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "panic with non-string payload".to_string()
            };
            (default, Some(msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{HandlerContext, HandlerKind};
    use crate::spawn::SpawnMfa;
    use rizer_symbols::{Atom, Pid, Ref};

    fn dummy_kind() -> HandlerKind {
        HandlerKind::Spawn
    }

    fn dummy_context() -> HandlerContext {
        let node = Atom::from_utf8(b"test@host").unwrap();
        let pid = Pid::new(node.clone(), 0, 0, 1);
        let ref_ = Ref::new(node.clone(), 1, &[1, 0, 0]).unwrap();
        HandlerContext::Spawn {
            from: pid,
            ref_,
            mfa: SpawnMfa {
                module: node.clone(),
                function: node.clone(),
                arity: 0,
            },
        }
    }

    #[test]
    fn no_panic_returns_result_and_none() {
        let (result, payload) = invoke_handler(dummy_kind(), dummy_context(), 0u32, || 42u32);
        assert_eq!(result, 42);
        assert!(payload.is_none());
    }

    #[test]
    fn panic_returns_default_and_payload() {
        let (result, payload) = invoke_handler(dummy_kind(), dummy_context(), 99u32, || -> u32 {
            panic!("something went wrong");
        });
        assert_eq!(result, 99);
        let msg = payload.expect("should have captured panic payload");
        assert!(msg.contains("something went wrong"), "msg = {msg}");
    }

    #[test]
    fn panic_with_string_payload() {
        let (result, payload) =
            invoke_handler(dummy_kind(), dummy_context(), "fallback", || -> &str {
                panic!("{}", "owned string panic".to_string());
            });
        assert_eq!(result, "fallback");
        let msg = payload.expect("should have captured panic payload");
        assert!(msg.contains("owned string panic"), "msg = {msg}");
    }
}
