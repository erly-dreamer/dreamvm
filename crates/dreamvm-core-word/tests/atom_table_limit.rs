//! `+t` capacity semantics of [`AtomTable`]: validates requests against
//! `[MIN_REQUEST, MAX_REQUEST]` and enforces the exact requested capacity
//! without page rounding, reporting [`AtomTableFull`] when full.

use dreamvm_core_word::{AtomLimit, AtomTable, AtomTableFull};

#[test]
fn requests_are_validated_like_erl_and_reported_unchanged() {
    assert_eq!(AtomLimit::from_request(8_191), None);
    assert_eq!(AtomLimit::from_request(2_147_483_648), None);
    assert_eq!(AtomLimit::DEFAULT.reported(), 1_048_576);
    let max = AtomLimit::from_request(2_147_483_647).unwrap();
    assert_eq!(max.reported(), 2_147_483_647);
    assert_eq!(max.capacity(), 2_147_483_647);

    for requested in [8_192, 20_000, 20_480] {
        let limit = AtomLimit::from_request(requested).unwrap();
        assert_eq!(limit.reported(), requested as u32);
        assert_eq!(limit.capacity(), requested, "+t {requested}");
    }
}

#[test]
fn a_full_table_rejects_only_new_atoms() {
    let limit = AtomLimit::from_request(8_193).unwrap();
    let atoms = AtomTable::with_limit(limit);
    assert_eq!(atoms.count(), 48);
    // Exactly `capacity - 48` admissions fit; the loop bound is the declared
    // capacity, not an observed count.
    let fill_0 = atoms.try_intern("fill_0").unwrap();
    for n in 1..(8_193 - 48) {
        atoms.try_intern(&format!("fill_{n}")).unwrap();
    }
    assert_eq!(atoms.count() as u64, limit.capacity());

    let full = AtomTableFull { limit: 8_193 };
    assert_eq!(atoms.try_intern("one_too_many"), Err(full));
    assert_eq!(atoms.count(), 8_193, "a rejected atom is not added");
    assert_eq!(atoms.try_intern("fill_0"), Ok(fill_0));
    assert_eq!(atoms.try_intern("ok"), Ok(atoms.intern("ok")));

    let vm_name = atoms.intern("vm_defined_after_full");
    assert_eq!(atoms.count(), 8_194, "VM-defined names bypass the limit");
    assert_eq!(atoms.try_intern("vm_defined_after_full"), Ok(vm_name));
}
