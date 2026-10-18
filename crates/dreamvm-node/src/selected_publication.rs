//! One-shot publication for retained selected distribution hooks.

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeferredPublicationStep<E> {
    Complete,
    More,
    Rejected(E),
    Panicked,
}

pub(crate) fn publish_one_deferred<T, E>(
    sources: &mut [&mut std::vec::IntoIter<T>],
    publish: impl FnOnce(T) -> Result<(), E>,
) -> DeferredPublicationStep<E> {
    let next = sources.iter_mut().find_map(|source| source.next());
    let Some(next) = next else {
        return DeferredPublicationStep::Complete;
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| publish(next))) {
        Ok(Ok(())) if sources.iter().all(|source| source.len() == 0) => {
            DeferredPublicationStep::Complete
        }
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
            publish_one_deferred(&mut [&mut message, &mut token], |value| {
                calls.push(value);
                Ok::<(), u8>(())
            }),
            DeferredPublicationStep::More
        );
        assert_eq!(calls, vec![1]);
        assert_eq!(message.len(), 0);
        assert_eq!(token.len(), 2);

        assert_eq!(
            publish_one_deferred(&mut [&mut message, &mut token], |value| {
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
    fn empty_middle_source_does_not_hide_the_final_publication_tail() {
        let mut options = vec![1_u8].into_iter();
        let mut token = Vec::new().into_iter();
        let mut arguments = vec![2_u8].into_iter();
        let mut calls = Vec::new();
        for expected in [
            DeferredPublicationStep::More,
            DeferredPublicationStep::Complete,
        ] {
            assert_eq!(
                publish_one_deferred(&mut [&mut options, &mut token, &mut arguments], |value| {
                    calls.push(value);
                    Ok::<(), ()>(())
                },),
                expected,
            );
        }
        assert_eq!(calls, [1, 2]);
    }

    #[test]
    fn panicking_hook_is_consumed_before_containment() {
        let mut message = vec![5_u8].into_iter();
        let mut token = Vec::new().into_iter();
        assert_eq!(
            publish_one_deferred::<_, ()>(&mut [&mut message, &mut token], |_| {
                panic!("hostile save hook")
            }),
            DeferredPublicationStep::Panicked
        );
        assert_eq!(message.len(), 0);
    }
}
