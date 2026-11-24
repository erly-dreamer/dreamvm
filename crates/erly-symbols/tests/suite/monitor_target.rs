// Unit tests for MonitorTarget ordering and equality.

use erly_symbols::{Atom, MonitorTarget, Pid};

fn pid(name: &str, id: u32) -> Pid {
    Pid::new(Atom::known(name), id, 0, 1)
}

#[test]
fn monitor_target_equality_pid() {
    let a = MonitorTarget::Pid(pid("nonode@nohost", 1));
    let b = MonitorTarget::Pid(pid("nonode@nohost", 1));
    assert_eq!(a, b);
}

#[test]
fn monitor_target_equality_name() {
    let a = MonitorTarget::Name(Atom::known("my_server"));
    let b = MonitorTarget::Name(Atom::known("my_server"));
    assert_eq!(a, b);
}

#[test]
fn monitor_target_inequality_variants() {
    let a = MonitorTarget::Pid(pid("nonode@nohost", 1));
    let b = MonitorTarget::Name(Atom::known("my_server"));
    assert_ne!(a, b);
}

#[test]
fn monitor_target_clone() {
    let original = MonitorTarget::Name(Atom::known("my_server"));
    let cloned = original.clone();
    assert_eq!(original, cloned);
}

#[test]
fn monitor_target_ordering_pid_before_name() {
    // Pid variant comes before Name variant (enum declaration order).
    let pid_target = MonitorTarget::Pid(pid("nonode@nohost", 1));
    let name_target = MonitorTarget::Name(Atom::known("zzz"));
    assert!(pid_target < name_target);
}

#[test]
fn monitor_target_ordering_names() {
    let a = MonitorTarget::Name(Atom::known("aaa"));
    let b = MonitorTarget::Name(Atom::known("zzz"));
    assert!(a < b);
}

#[test]
fn monitor_target_hash_stability() {
    use std::collections::HashSet;
    let mut set = HashSet::new();
    set.insert(MonitorTarget::Name(Atom::known("my_server")));
    set.insert(MonitorTarget::Name(Atom::known("my_server")));
    assert_eq!(set.len(), 1);

    set.insert(MonitorTarget::Pid(pid("nonode@nohost", 42)));
    assert_eq!(set.len(), 2);
}
