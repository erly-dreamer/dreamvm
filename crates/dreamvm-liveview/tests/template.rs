//! Checked template splitting, escaping and typed assign serialization.
#![forbid(unsafe_code)]

use dreamvm_liveview::{Assigns, Dynamic, ProjectionBudget, Value, heex};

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
        text((template.slots[0].render)(&assigns, &ProjectionBudget::default()).unwrap()),
        "&lt;Rust &amp; &#39;Phoenix&#39;&gt; café"
    );
    assert_eq!(
        text((template.slots[1].render)(&assigns, &ProjectionBudget::default()).unwrap()),
        "42"
    );
    assert_eq!(
        assigns.fields(&ProjectionBudget::default()).unwrap(),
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

fn text(value: Dynamic) -> String {
    value.as_text().expect("text dynamic").to_owned()
}

#[test]
fn contextual_attributes_routes_and_effect_builders_are_bounded() {
    use dreamvm_liveview::{
        InternalRoute, ViewEffects, ViewError, attribute_boolean, attribute_text,
    };
    assert!(InternalRoute::parse("//outside.example/").is_err());
    assert!(InternalRoute::parse("javascript:alert(1)").is_err());
    assert!(InternalRoute::parse("/%2foutside").is_err());
    assert!(InternalRoute::parse("/path?tab=one#section").is_ok());
    assert!(
        attribute_boolean(&false, "disabled", &ProjectionBudget::default())
            .unwrap()
            .is_empty_content()
    );
    assert_eq!(
        text(attribute_text(&false, "aria-checked", &ProjectionBudget::default()).unwrap()),
        " aria-checked=\"false\""
    );
    let mut effects = ViewEffects::default();
    let mut visited = 0usize;
    let endless = std::iter::from_fn(|| {
        visited += 1;
        Some(("x", Value::Integer(1)))
    });
    assert!(matches!(
        effects.push_event("event", endless),
        Err(ViewError::LimitExceeded)
    ));
    assert!(visited < dreamvm_liveview::Limits::default().nodes);
}

#[test]
fn internal_routes_preserve_opaque_query_and_fragment_bytes() {
    use dreamvm_liveview::{InternalRoute, attribute_route};
    for encoded in [
        "/page?key%5Cname=value%5C%22quoted%5C%22&literal=%255C#section%5Ctail",
        "/page?key%5cname=value%5cpath#section%5ctail",
        "/page?q=%23%5C",
        "/page#section?key=%5C",
        "/page?next=https%3A%2F%2Foutside.invalid%2F%5Cpath",
    ] {
        let route = InternalRoute::parse(encoded).unwrap();
        assert_eq!(route.as_str(), encoded);
        for context in ["href", "action"] {
            let attribute = attribute_route(&route, context, &ProjectionBudget::default()).unwrap();
            assert_eq!(
                text(attribute),
                format!(" {context}=\"{}\"", encoded.replace('&', "&amp;"))
            );
        }
    }
    let exact = format!("/?q=%5C{}", "a".repeat(65_536 - 7));
    assert_eq!(exact.len(), 65_536);
    assert!(InternalRoute::parse(&exact).is_ok());
    assert!(InternalRoute::parse(format!("{exact}a")).is_err());
}

#[test]
fn opaque_data_never_relaxes_path_authority_controls_or_escape_validation() {
    use dreamvm_liveview::InternalRoute;
    for input in [
        "//outside.invalid/",
        "https://outside.invalid/",
        "relative",
        "/\\outside",
        "/%5Coutside",
        "/%5coutside",
        "/%2Foutside",
        "/%2foutside",
        "/%3Fkey=%5C",
        "/%23section%5C",
    ] {
        assert!(InternalRoute::parse(input).is_err(), "{input}");
    }
    for prefix in ["/", "/page?key=", "/page?key=value#", "/page#section?key="] {
        for suffix in [
            "\\", " ", "\0", "\r", "\n", "\u{7f}", "%00", "%0d", "%0A", "%1F", "%7f", "%", "%5",
            "%GG",
        ] {
            let input = format!("{prefix}{suffix}");
            assert!(InternalRoute::parse(&input).is_err(), "{input:?}");
        }
    }
    assert!(InternalRoute::from_segments(["name\\part"]).is_err());
    assert!(InternalRoute::from_segments(["?key=\\part"]).is_err());
    assert_eq!(
        InternalRoute::parse("/page?literal=%255C")
            .unwrap()
            .as_str(),
        "/page?literal=%255C"
    );
}
