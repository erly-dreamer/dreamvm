//! Selected scheduler wait handling at the node drive boundary.

fn item_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("item signature");
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("item body");
    let mut depth = 0_usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated item body");
}

#[test]
fn selected_callback_pump_parks_the_retained_resident_action() {
    let driver = include_str!("../src/driver.rs");
    let pump = item_body(driver, "async fn pump_scheduler_until<F>(");
    let capacity = pump.find("RunResult::ProcessCapacityWait(wait)").unwrap();
    let resident = pump.find("RunResult::ResidentActionWait(_)").unwrap();
    let drained = pump.find("RunResult::Drained").unwrap();
    assert!(capacity < resident && resident < drained);

    let resident_arm = &pump[resident..drained];
    assert!(resident_arm.contains("scheduler.park_for_io_public(10);"));
    assert!(resident_arm.contains("return true;"));
    let cfg = pump[..resident]
        .rfind("#[cfg")
        .map(|offset| &pump[offset..resident])
        .expect("resident wait cfg");
    assert_eq!(
        cfg.trim(),
        "#[cfg(feature = \"term-heap-kernel-migration\")]"
    );
    assert_eq!(pump.matches("RunResult::ResidentActionWait(_)").count(), 1);
}
