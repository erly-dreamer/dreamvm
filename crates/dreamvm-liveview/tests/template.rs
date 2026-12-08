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
    assert_eq!(template.statics(), &["<p>", ": ", "</p>"]);
    assert_eq!(template.slot_count() + 1, template.statics().len());
    assert_eq!(template.slots()[0].field, "label");
    assert_eq!(template.slots()[1].field, "count");
    let assigns = Counter {
        count: 42,
        label: "<Rust & 'Phoenix'> café".into(),
        enabled: true,
    };
    assert_eq!(
        text((template.slots()[0].render)(&assigns, &ProjectionBudget::default()).unwrap()),
        "&lt;Rust &amp; &#39;Phoenix&#39;&gt; café"
    );
    assert_eq!(
        text((template.slots()[1].render)(&assigns, &ProjectionBudget::default()).unwrap()),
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
    assert_eq!(first.fingerprint(), same.fingerprint());
    assert_ne!(first.fingerprint(), different.fingerprint());
}

#[test]
fn literal_template_has_one_static_and_no_dynamic_slots() {
    let template = heex!(Counter, "<p>ready</p>");
    assert_eq!(template.statics(), &["<p>ready</p>"]);
    assert_eq!(template.slot_count(), 0);
}

fn text(value: Dynamic) -> String {
    value.as_text().expect("text dynamic").to_owned()
}

#[test]
fn contextual_attributes_routes_and_effect_builders_are_bounded() {
    use dreamvm_liveview::__private::{attribute_boolean, attribute_text};
    use dreamvm_liveview::{InternalRoute, ViewEffects, ViewError};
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
    use dreamvm_liveview::__private::attribute_route;
    use dreamvm_liveview::InternalRoute;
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

#[test]
fn route_parse_validates_single_cow_representation_and_from_segments_bounds_separators() {
    use dreamvm_liveview::{InternalRoute, ViewError};
    use std::borrow::Cow;

    assert_eq!(
        InternalRoute::parse(Cow::Borrowed("//evil.invalid/hijack")),
        Err(ViewError::InvalidRoute)
    );
    assert_eq!(
        InternalRoute::parse(Cow::Owned("//evil.invalid/hijack".to_owned())),
        Err(ViewError::InvalidRoute)
    );
    assert_eq!(
        InternalRoute::parse(String::from("/owned/ok"))
            .unwrap()
            .as_str(),
        "/owned/ok"
    );

    let mut visited = 0usize;
    let empty_segments = std::iter::from_fn(|| {
        visited += 1;
        if visited > 100_000 { None } else { Some("") }
    });
    assert_eq!(
        InternalRoute::from_segments(empty_segments),
        Err(ViewError::InvalidRoute)
    );
    assert!(
        visited <= 65_537,
        "from_segments must stop at the route length ceiling instead of visiting {visited} segments"
    );

    let exact_seg = "a".repeat(65_535);
    let exact = InternalRoute::from_segments([exact_seg.as_str()]).unwrap();
    assert_eq!(exact.as_str().len(), 65_536);
}

#[test]
fn boolean_attribute_respects_binary_bytes_and_push_event_matches_ready_depth_and_single_borrow() {
    use dreamvm_liveview::__private::attribute_boolean;
    use dreamvm_liveview::{Limits, ViewEffects, ViewError};
    use std::cell::Cell;

    let tight = ProjectionBudget::new(Limits {
        binary_bytes: 4,
        ..Limits::default()
    });
    assert_eq!(
        attribute_boolean(&true, "disabled", &tight).unwrap_err(),
        ViewError::LimitExceeded
    );
    assert!(
        attribute_boolean(&false, "disabled", &tight)
            .unwrap()
            .is_empty_content()
    );
    let exact = ProjectionBudget::new(Limits {
        binary_bytes: 9,
        ..Limits::default()
    });
    assert_eq!(
        text(attribute_boolean(&true, "disabled", &exact).unwrap()),
        " disabled"
    );

    // Build a Value with nesting depth 16: inside a push_event payload container
    // (1 level), total depth is 17 > default depth 16, matching Ready admission.
    let mut depth16 = Value::Integer(1);
    for _ in 0..16 {
        depth16 = Value::List(vec![depth16]);
    }
    let mut effects = ViewEffects::default();
    assert_eq!(
        effects.push_event("deep", [("v", depth16)]),
        Err(ViewError::LimitExceeded)
    );

    let mut depth15 = Value::Integer(1);
    for _ in 0..15 {
        depth15 = Value::List(vec![depth15]);
    }
    let mut ok_effects = ViewEffects::default();
    ok_effects.push_event("ok_depth", [("v", depth15)]).unwrap();

    struct SingleBorrowStr {
        calls: Cell<usize>,
        second: String,
    }
    impl AsRef<str> for SingleBorrowStr {
        fn as_ref(&self) -> &str {
            let n = self.calls.get();
            self.calls.set(n + 1);
            if n == 0 { "ok" } else { &self.second }
        }
    }
    let name = SingleBorrowStr {
        calls: Cell::new(0),
        second: "x".repeat(70_000),
    };
    let key = SingleBorrowStr {
        calls: Cell::new(0),
        second: "y".repeat(70_000),
    };
    let mut single_effects = ViewEffects::default();
    single_effects
        .push_event(&name, [(&key, Value::Integer(7))])
        .unwrap();
    assert_eq!(name.calls.get(), 1, "event name must be borrowed once");
    assert_eq!(key.calls.get(), 1, "payload key must be borrowed once");
}

#[test]
fn optional_attributes_compile_and_render_some_or_none() {
    use dreamvm_liveview::{ExternalUrl, Href, InternalRoute};

    #[derive(Assigns)]
    struct Opts {
        disabled: Option<bool>,
        title: Option<String>,
        link: Option<Href>,
        route: Option<InternalRoute>,
        url: Option<ExternalUrl>,
    }

    let template = heex!(
        Opts,
        r#"<button disabled={@disabled} title={@title}><a href={@link}><a href={@route}><a href={@url}></a></a></a></button>"#
    );
    let budget = ProjectionBudget::default();

    let some_assigns = Opts {
        disabled: Some(true),
        title: Some("hi".into()),
        link: Some(Href::parse("/p").unwrap()),
        route: Some(InternalRoute::parse("/r").unwrap()),
        url: Some(ExternalUrl::parse("https://x.com").unwrap()),
    };
    let disabled = (template.slots()[0].render)(&some_assigns, &budget).unwrap();
    assert_eq!(text(disabled), " disabled");
    let title = (template.slots()[1].render)(&some_assigns, &budget).unwrap();
    assert_eq!(text(title), " title=\"hi\"");

    let none_assigns = Opts {
        disabled: None,
        title: None,
        link: None,
        route: None,
        url: None,
    };
    for slot in template.slots() {
        let d = (slot.render)(&none_assigns, &budget).unwrap();
        assert!(
            d.is_empty_content(),
            "{}: should be empty on None",
            slot.field
        );
    }
}

#[test]
fn time_datetime_attribute_compiles_and_renders() {
    #[derive(Assigns)]
    struct TimeAssigns {
        ts: String,
    }
    let template = heex!(TimeAssigns, r#"<time datetime={@ts}>{@ts}</time>"#);
    let budget = ProjectionBudget::default();
    let assigns = TimeAssigns {
        ts: "2026-12-08T00:00:00Z".into(),
    };
    let rendered = (template.slots()[0].render)(&assigns, &budget).unwrap();
    assert_eq!(text(rendered), " datetime=\"2026-12-08T00:00:00Z\"");

    let html = template.render_html(&assigns, &budget).unwrap();
    assert_eq!(
        html,
        "<time datetime=\"2026-12-08T00:00:00Z\">2026-12-08T00:00:00Z</time>"
    );
}

#[test]
fn option_bool_disabled_omits_on_some_false_and_none() {
    use dreamvm_liveview::__private::presence::Present;

    let budget = ProjectionBudget::default();

    let some_false: Option<bool> = Some(false);
    let d = Present::<dreamvm_liveview::__private::presence::Boolean>::present(
        &some_false,
        "disabled",
        &budget,
    )
    .unwrap();
    assert!(d.is_empty_content(), "Some(false) should omit disabled");

    let some_true: Option<bool> = Some(true);
    let d = Present::<dreamvm_liveview::__private::presence::Boolean>::present(
        &some_true, "disabled", &budget,
    )
    .unwrap();
    assert_eq!(text(d), " disabled");

    let none: Option<bool> = None;
    let d = Present::<dreamvm_liveview::__private::presence::Boolean>::present(
        &none, "disabled", &budget,
    )
    .unwrap();
    assert!(d.is_empty_content(), "None should produce empty dynamic");
}

#[test]
fn option_bool_aria_expanded_renders_false_text() {
    use dreamvm_liveview::__private::presence::Present;

    let budget = ProjectionBudget::default();

    let some_false: Option<bool> = Some(false);
    let d = Present::<dreamvm_liveview::__private::presence::Text>::present(
        &some_false,
        "aria-expanded",
        &budget,
    )
    .unwrap();
    assert_eq!(text(d), " aria-expanded=\"false\"");

    let none: Option<bool> = None;
    let d = Present::<dreamvm_liveview::__private::presence::Text>::present(
        &none,
        "aria-expanded",
        &budget,
    )
    .unwrap();
    assert!(d.is_empty_content(), "None should produce empty dynamic");
}
