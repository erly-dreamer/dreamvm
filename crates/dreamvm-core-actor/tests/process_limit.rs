//! `+P` process-table semantics of [`PidSlotDirectory`], checked against the pinned
//! OTP 29.0.5 sources: `erl_init.c` validates the request, `erts_ptab_init_table`
//! rounds it up to a power of two, `erts_ptab_new_element` admits by incrementing the
//! count and undoing it past the table size, and `erts_ptab_max` / `erts_ptab_count`
//! report it. The BEAM-visible spawn errors are covered by the `dreamvm-cli`
//! process-limit differential.

use std::sync::atomic::Ordering;

use dreamvm_core_actor::{PidSlotDirectory, ProcessLimit};

#[test]
fn requests_are_validated_and_rounded_like_erl() {
    assert_eq!(ProcessLimit::from_request(1_023), None);
    assert_eq!(ProcessLimit::from_request(134_217_728), None);
    assert_eq!(ProcessLimit::DEFAULT.reported(), 1_048_576);
    for (requested, table_size, reported) in [
        (1_024, 1_024, 1_024),
        (1_025, 2_048, 2_048),
        (3_000, 4_096, 4_096),
        (134_217_727, 134_217_728, 134_217_727),
    ] {
        let limit = ProcessLimit::from_request(requested).unwrap();
        assert_eq!(limit.table_size(), table_size, "+P {requested}");
        assert_eq!(limit.reported(), reported, "+P {requested}");
    }
}

#[test]
fn a_full_table_refuses_reservations_until_a_pid_is_released() {
    let dir = PidSlotDirectory::new(2, 10, 11, 12);
    dir.set_process_limit(ProcessLimit::from_request(1_024).unwrap());
    let mut pids = Vec::new();
    while let Some((_, pid, _)) = dir.try_reserve_pid_round_robin() {
        pids.push(pid);
    }
    assert_eq!(pids.len(), 1_024);
    assert_eq!(dir.process_count(), 1_024);
    assert_eq!(dir.try_reserve_pid_round_robin(), None);
    assert_eq!(
        dir.live_actors.load(Ordering::Acquire),
        1_024,
        "a refused reservation leaves the count unchanged"
    );

    dir.release_pid(pids.pop().unwrap());
    assert!(dir.try_reserve_pid_round_robin().is_some());
    assert_eq!(dir.try_reserve_pid_round_robin(), None);
}

#[test]
fn process_count_is_clamped_like_erts_ptab_count() {
    let dir = PidSlotDirectory::new(1, 10, 11, 12);
    dir.set_process_limit(ProcessLimit::from_request(1_024).unwrap());
    for _ in 0..1_030 {
        let _ = dir.reserve_pid_on(0);
    }
    assert_eq!(dir.process_count(), 1_024);
    assert_eq!(dir.try_reserve_pid_round_robin(), None);
}
