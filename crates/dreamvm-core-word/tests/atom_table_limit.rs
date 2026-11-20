//! `+t` capacity semantics of [`AtomTable`], checked against the pinned OTP 29.0.5
//! sources: `erl_init.c` validates the request, `atom.h` bounds it, and
//! `index_put_entry` in `index.c` grows the table in 1024-entry pages and only checks
//! the limit when it needs a new page. Where OTP then stops the emulator, DREAM reports
//! [`AtomTableFull`]; the `dreamvm-cli` atom-limit differential covers the BEAM side.

use dreamvm_core_word::{AtomLimit, AtomTable, AtomTableFull};

#[test]
fn requests_are_validated_like_erl_and_reported_unchanged() {
    assert_eq!(AtomLimit::from_request(8_191), None);
    assert_eq!(AtomLimit::from_request(2_147_483_648), None);
    assert_eq!(AtomLimit::DEFAULT.reported(), 1_048_576);
    let max = AtomLimit::from_request(2_147_483_647).unwrap();
    assert_eq!(max.reported(), 2_147_483_647);
    assert_eq!(max.capacity(), 2_147_483_648);

    for (requested, capacity) in [(8_192, 8_192), (20_000, 20_480), (20_480, 20_480)] {
        let limit = AtomLimit::from_request(requested).unwrap();
        assert_eq!(limit.reported(), requested as u32);
        assert_eq!(limit.capacity(), capacity, "+t {requested}");
    }
}

#[test]
fn a_full_table_rejects_only_new_atoms() {
    let limit = AtomLimit::from_request(8_193).unwrap();
    let atoms = AtomTable::with_limit(limit);
    let mut created = Vec::new();
    let mut n = 0u32;
    while atoms.count() < 9_216 {
        created.push(atoms.try_intern(&format!("fill_{n}")).unwrap());
        n += 1;
    }
    assert_eq!(atoms.count() as u64, limit.capacity());

    let full = AtomTableFull { limit: 8_193 };
    assert_eq!(atoms.try_intern("one_too_many"), Err(full));
    assert_eq!(atoms.count(), 9_216, "a rejected atom is not added");
    assert_eq!(atoms.try_intern("fill_0"), Ok(created[0]));
    assert_eq!(atoms.try_intern("ok"), Ok(atoms.intern("ok")));

    let vm_name = atoms.intern("vm_defined_after_full");
    assert_eq!(atoms.count(), 9_217, "VM-defined names bypass the limit");
    assert_eq!(atoms.try_intern("vm_defined_after_full"), Ok(vm_name));
}
