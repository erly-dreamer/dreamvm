use super::selected_trace_pattern_call_cost_already_paid;

#[test]
fn one_call_cost_survives_pending_capacity_and_publication_retry_work() {
    let mut call_cost_paid = false;
    let mut remaining = 100_i32;
    let mut opcode_cost = 0_i32;
    let mut bounded_work = 0_i32;

    // AwaitingDetach and Detaching do not invoke the charge gate. The
    // first compiler attempt does, then Pending, NeedCapacity, and a Ready
    // generation-conflict retry preserve only their explicit work.
    for work in [3_i32, 5, 0] {
        if !selected_trace_pattern_call_cost_already_paid(&mut call_cost_paid) {
            remaining -= 1;
            opcode_cost += 1;
        }
        remaining -= work;
        bounded_work += work;
    }

    assert!(call_cost_paid);
    assert_eq!(opcode_cost, 1);
    assert_eq!(100 - remaining, opcode_cost + bounded_work);
}
