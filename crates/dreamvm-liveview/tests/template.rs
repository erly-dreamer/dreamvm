//! Checked template splitting, escaping and typed assign serialization.
use dreamvm_liveview::{Assigns, Value, heex};

#[derive(Assigns)]
struct Counter {
    count: i64,
    label: String,
    enabled: bool,
}

#[test]
fn checked_flat_slots_preserve_static_boundaries_and_escape_text() {
    let template = heex!(Counter, "<p>{@label}: {@count}</p>");
    assert_eq!(template.statics, &["<p>", ": ", "</p>"]);
    assert_eq!(template.slots.len() + 1, template.statics.len());
    assert_eq!(template.slots[0].field, "label");
    assert_eq!(template.slots[1].field, "count");
    let assigns = Counter {
        count: 42,
        label: "<Rust & 'Phoenix'> café".into(),
        enabled: true,
    };
    assert_eq!(
        (template.slots[0].render)(&assigns),
        "&lt;Rust &amp; &#39;Phoenix&#39;&gt; café"
    );
    assert_eq!((template.slots[1].render)(&assigns), "42");
    assert_eq!(
        assigns.fields(),
        vec![
            ("count", Value::Integer(42)),
            ("label", Value::Text(assigns.label.clone())),
            ("enabled", Value::Bool(true))
        ]
    );
}

#[test]
fn static_fingerprints_are_deterministic_and_frame_segment_boundaries() {
    let first = heex!(Counter, "<p>{@count}</p>");
    let same = heex!(Counter, "<p>{@count}</p>");
    let different = heex!(Counter, "<span>{@count}</span>");
    assert_eq!(first.fingerprint, same.fingerprint);
    assert_ne!(first.fingerprint, different.fingerprint);
}

#[test]
fn literal_template_has_one_static_and_no_dynamic_slots() {
    let template = heex!(Counter, "<p>ready</p>");
    assert_eq!(template.statics, &["<p>ready</p>"]);
    assert!(template.slots.is_empty());
}
