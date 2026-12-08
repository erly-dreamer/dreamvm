#![forbid(unsafe_code)]

mod tenant_pool;

use dreamvm::prelude::atom;
use dreamvm::sandbox::{EtfTerm, IsolateOutcome};

use tenant_pool::Tenant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()?;
    Ok(())
}

fn run() -> Result<EtfTerm, Box<dyn std::error::Error>> {
    let scorer = Tenant::new(1, 4_000, 256 * 1024)?;
    let reviewer = Tenant::new(2, 1_000, 64 * 1024)?;

    let first = scorer.call("score", &[EtfTerm::from(25_000)])?;
    let IsolateOutcome::FuelExhausted { consumed_reds } = first else {
        return Err(format!("expected the scorer to yield, got {first:?}").into());
    };
    println!("Scorer yielded after {consumed_reds} reductions");

    let reservation = reviewer.call("reserve_bytes", &[EtfTerm::from(128 * 1024)])?;
    if reservation != IsolateOutcome::Completed(EtfTerm::Atom(atom("system_limit"))) {
        return Err(format!("expected the reviewer to refuse 128 KiB, got {reservation:?}").into());
    }
    println!("Reviewer refused 128 KiB under its 64 KiB binary cap");

    let waiting = reviewer.call("receive_score", &[])?;
    if !matches!(waiting, IsolateOutcome::Idle { .. }) {
        return Err(format!("expected the reviewer to wait for a score, got {waiting:?}").into());
    }

    // Give the parked call another bounded turn each time it runs out of fuel.
    let mut score = first;
    for _ in 0..16 {
        if !matches!(score, IsolateOutcome::FuelExhausted { .. }) {
            break;
        }
        score = scorer.resume()?;
    }
    let IsolateOutcome::Completed(score) = score else {
        return Err(format!("expected a completed score, got {score:?}").into());
    };
    println!("Scorer resumed and returned {score:?}");

    // The Rust host explicitly grants a bridge and routes the value to a mailbox.
    let (send, receive) = scorer.vm.connect_bridge(reviewer.vm.isolate_id(), 128);
    let bytes = send.send(&score)?;
    if !reviewer
        .vm
        .deliver_bridge_message(&receive, "score_inbox")?
    {
        return Err("expected the reviewer's mailbox to receive the score".into());
    }
    let reviewed = reviewer.resume()?;
    let IsolateOutcome::Completed(reviewed) = reviewed else {
        return Err(format!("expected a reviewed score, got {reviewed:?}").into());
    };
    println!("Reviewer received {bytes} ETF bytes and returned {reviewed:?}");
    Ok(reviewed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_adds_ten_to_the_resumed_scorers_total() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(run()?, EtfTerm::from(312_512_510));
        Ok(())
    }
}
