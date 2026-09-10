//! Selected scheduler wait handling at every CLI daemon drive boundary.

fn assert_cfg_selected_arms(source: &str, pattern: &str, expected: usize) {
    assert_eq!(source.matches(pattern).count(), expected);
    let mut rest = source;
    for _ in 0..expected {
        let start = rest.find(pattern).expect("resident wait arm");
        let cfg = rest[..start]
            .rfind("#[cfg")
            .map(|offset| &rest[offset..start])
            .expect("resident wait cfg");
        let cfg = cfg.trim();
        let cfg = cfg.strip_suffix("dreamvm_sched::").unwrap_or(cfg).trim();
        assert_eq!(cfg, "#[cfg(feature = \"term-heap-kernel-migration\")]");
        rest = &rest[start + pattern.len()..];
    }
}

#[test]
fn every_selected_daemon_drive_parks_retained_resident_actions() {
    let source = include_str!("../src/daemon_cmd.rs");

    let production = source
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("production prefix");

    assert_cfg_selected_arms(production, "RunResult::ResidentActionWait(_)", 8);
    assert_cfg_selected_arms(production, "ServeRunObservation::ResidentActionWait =>", 2);
    assert!(
        production.contains(
            "RunResult::ResidentActionWait(_) => ServeRunObservation::ResidentActionWait"
        )
    );
    assert!(
        production
            .contains("#[cfg(feature = \"term-heap-kernel-migration\")]\n    ResidentActionWait,")
    );

    let direct_parks = production
        .match_indices("RunResult::ResidentActionWait(_)")
        .filter(|(start, _)| {
            let tail = &production[*start..];
            let end = tail[1..]
                .find("RunResult::")
                .map(|offset| offset + 1)
                .unwrap_or(tail.len());
            tail[..end].contains("park_for_io_public(10);")
        })
        .count();
    assert_eq!(direct_parks, 7);

    for (start, _) in production.match_indices("ServeRunObservation::ResidentActionWait =>") {
        let tail = &production[start..];
        let end = tail[1..]
            .find("ServeRunObservation::")
            .map(|offset| offset + 1)
            .unwrap_or(tail.len());
        assert!(tail[..end].contains("scheduler.park_for_io_public(10);"));
    }
    assert_eq!(production.matches("ResidentActionWait").count(), 12);
}
