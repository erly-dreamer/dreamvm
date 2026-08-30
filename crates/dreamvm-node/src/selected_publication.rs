//! One-shot publication for retained selected distribution hooks.

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeferredPublicationStep<E> {
    Complete,
    More,
    Rejected(E),
    Panicked,
}

pub(crate) fn publish_one_deferred<T, E>(
    first: &mut std::vec::IntoIter<T>,
    second: &mut std::vec::IntoIter<T>,
    publish: impl FnOnce(T) -> Result<(), E>,
) -> DeferredPublicationStep<E> {
    let next = first.next().or_else(|| second.next());
    let Some(next) = next else {
        return DeferredPublicationStep::Complete;
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| publish(next))) {
        Ok(Ok(())) if first.len() + second.len() == 0 => DeferredPublicationStep::Complete,
        Ok(Ok(())) => DeferredPublicationStep::More,
        Ok(Err(error)) => DeferredPublicationStep::Rejected(error),
        Err(_) => DeferredPublicationStep::Panicked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_hook_is_not_replayed_before_a_late_failure() {
        let mut message = vec![1_u8].into_iter();
        let mut token = vec![2_u8, 3_u8].into_iter();
        let mut calls = Vec::new();

        assert_eq!(
            publish_one_deferred(&mut message, &mut token, |value| {
                calls.push(value);
                Ok::<(), u8>(())
            }),
            DeferredPublicationStep::More
        );
        assert_eq!(calls, vec![1]);
        assert_eq!(message.len(), 0);
        assert_eq!(token.len(), 2);

        assert_eq!(
            publish_one_deferred(&mut message, &mut token, |value| {
                calls.push(value);
                Err::<(), _>(17_u8)
            }),
            DeferredPublicationStep::Rejected(17)
        );
        assert_eq!(calls, vec![1, 2]);
        assert_eq!(message.len(), 0);
        assert_eq!(
            token.len(),
            1,
            "the terminal owns only the unpublished tail"
        );
    }

    #[test]
    fn panicking_hook_is_consumed_before_containment() {
        let mut message = vec![5_u8].into_iter();
        let mut token = Vec::new().into_iter();
        assert_eq!(
            publish_one_deferred::<_, ()>(&mut message, &mut token, |_| {
                panic!("hostile save hook")
            }),
            DeferredPublicationStep::Panicked
        );
        assert_eq!(message.len(), 0);
    }
}
