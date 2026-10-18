use super::poll_retrying_transient;
use std::io::{Error, ErrorKind};
use std::task::{Context, Poll};

fn poll_script(
    script: &mut Vec<Poll<std::io::Result<usize>>>,
) -> (Poll<std::io::Result<usize>>, usize) {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let mut calls = 0;
    let result = poll_retrying_transient(&mut cx, |_| {
        calls += 1;
        script.remove(0)
    });
    (result, calls)
}

#[test]
fn interrupted_is_retried_in_place() {
    let mut script = vec![
        Poll::Ready(Err(Error::from(ErrorKind::Interrupted))),
        Poll::Ready(Err(Error::from(ErrorKind::Interrupted))),
        Poll::Ready(Ok(7)),
    ];
    let (result, calls) = poll_script(&mut script);
    assert!(matches!(result, Poll::Ready(Ok(7))));
    assert_eq!(calls, 3);
}

#[test]
fn would_block_rearms_instead_of_reporting() {
    let mut script = vec![Poll::Ready(Err(Error::from(ErrorKind::WouldBlock)))];
    let (result, calls) = poll_script(&mut script);
    assert!(matches!(result, Poll::Pending));
    assert_eq!(calls, 1);
}

#[test]
fn real_errors_pass_through() {
    let mut script = vec![Poll::Ready(Err(Error::from(ErrorKind::ConnectionReset)))];
    let (result, _) = poll_script(&mut script);
    assert!(matches!(result, Poll::Ready(Err(e)) if e.kind() == ErrorKind::ConnectionReset));
}
