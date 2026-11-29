//! Focused unit tests for `LazyHTML` HTML5 parsing, serialization, and CSS selectors.

use super::parser::{ParseLimits, parse_document, parse_fragment};
use super::selector::{MatchMemo, SelectorList};
use super::{LazyHtmlDoc, NodeId, NodeKind};

fn query_tags_and_texts(
    doc: &LazyHtmlDoc,
    roots: &[NodeId],
    selector: &str,
) -> Vec<(String, String)> {
    let sel = SelectorList::parse(selector).expect("valid selector");
    let mut memo = MatchMemo::default();
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for &root in roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if let NodeKind::Element { tag, .. } = &doc.node(id).kind
                && sel.matches(doc, id, &mut memo)
            {
                out.push((tag.clone(), doc.collect_text(&[id], None)));
            }
            for &c in doc.node(id).children.iter().rev() {
                stack.push(c);
            }
        }
    }
    out
}

#[test]
fn document_adds_implicit_html_head_and_body() {
    let (doc, roots) = parse_document("<div>Hello world!</div>", ParseLimits::default()).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(
        doc.serialize_html(&roots, false),
        "<html><head></head><body><div>Hello world!</div></body></html>"
    );
}

#[test]
fn fragment_preserves_top_level_nodes_and_skip_whitespace() {
    let html = "<p>\n  <span> Hello </span>\n  <span> world </span>\n</p>\n";
    let (doc, roots) = parse_fragment(html, ParseLimits::default()).unwrap();
    assert_eq!(
        doc.serialize_html(&roots, true),
        "<p><span> Hello </span><span> world </span></p>"
    );
}

#[test]
fn template_and_svg_raw_text_escape_rules_match_lazy_html() {
    let (doc, roots) = parse_fragment(
        "<template><span>inside</span></template>",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(
        doc.serialize_html(&roots, false),
        "<template><span>inside</span></template>"
    );
    assert_eq!(doc.collect_text(&roots, None), "inside");
    assert!(doc.node(roots[0]).children.is_empty());

    // HTML <script> is unescaped, while <svg><script> IS escaped (CVE-2026-92106).
    let (doc2, roots2) = parse_fragment(
        "<script>1 < 2</script><svg viewBox=\"0 0 10 10\"><script>1 < 2</script></svg>",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(
        doc2.serialize_html(&roots2, false),
        "<script>1 < 2</script><svg viewBox=\"0 0 10 10\"><script>1 &lt; 2</script></svg>"
    );
}

#[test]
fn liveview_css_selectors_combinators_and_pseudo_classes() {
    let html = r#"
    <div id="lv-root" class="container main">
      <form id="profile-form" phx-change="validate">
        <input id="user.email" name="user[email]" type="email" value="dev@example.com" required />
        <input id="bio" name="user[bio]" value="hi" disabled />
        <fieldset disabled>
          <legend><input id="in-legend" name="leg" value="ok" /></legend>
          <input id="in-fieldset" name="fs" value="blocked" />
        </fieldset>
        <input type="checkbox" name="opt_in" checked />
        <select name="role">
          <option value="viewer">Viewer</option>
          <option value="admin" selected>Admin</option>
        </select>
        <button type="submit">Save Changes</button>
      </form>
      <form phx-change="orphan"></form>
      <ul class="items">
        <li data-kind="alpha-one">First</li>
        <li data-kind="alpha-two" class="active">Second</li>
        <li data-kind="beta">Third</li>
        <li></li>
      </ul>
    </div>
    "#;
    let (doc, roots) = parse_document(html, ParseLimits::default()).unwrap();

    // LiveView missing-form-id check selector from Phoenix.LiveViewTest.DOM
    let orphan = query_tags_and_texts(
        &doc,
        &roots,
        r#"form:not([id])[phx-change]:not([phx-ignore-missing-id]):not([phx-auto-recover="ignore"])"#,
    );
    assert_eq!(orphan.len(), 1);

    // Escaped dots in ID (`DOM.css_escape("user.email")`)
    let escaped = query_tags_and_texts(&doc, &roots, r"#user\.email");
    assert_eq!(escaped.len(), 1);

    // Attribute operators: ~=, |=, ^=, $=, *=
    assert_eq!(query_tags_and_texts(&doc, &roots, "[class~=main]").len(), 1);
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "[data-kind|=alpha]").len(),
        2
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "[data-kind^=alpha]").len(),
        2
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "[data-kind$=two]").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "[data-kind*=pha-]").len(),
        2
    );

    // Structural & combinators: >, +, ~, :nth-child, :empty, :has, :is
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "ul.items > li:nth-child(odd)"),
        vec![
            ("li".to_owned(), "First".to_owned()),
            ("li".to_owned(), "Third".to_owned()),
        ]
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li.active + li"),
        vec![("li".to_owned(), "Third".to_owned())]
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li.active ~ li").len(),
        2
    );
    assert_eq!(query_tags_and_texts(&doc, &roots, "ul > li:empty").len(), 1);
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "form:has(> select > option:checked)").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, ":is(button, select)").len(),
        2
    );

    // Form state: :disabled / :enabled (including fieldset first-legend rule!), :checked, :selected
    assert_eq!(query_tags_and_texts(&doc, &roots, "#bio:disabled").len(), 1);
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "#in-fieldset:disabled").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "#in-legend:enabled").len(),
        1
    );
    assert_eq!(query_tags_and_texts(&doc, &roots, ":checked").len(), 2);
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "option:selected"),
        vec![("option".to_owned(), "Admin".to_owned())]
    );

    // :lexbor-contains and :fl-contains
    assert_eq!(
        query_tags_and_texts(&doc, &roots, r#"button:lexbor-contains("Save")"#),
        vec![("button".to_owned(), "Save Changes".to_owned())]
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, r#"li:fl-contains("Sec")"#),
        vec![("li".to_owned(), "Second".to_owned())]
    );

    // Invalid selectors rejected
    assert!(SelectorList::parse("").is_err());
    assert!(SelectorList::parse("div >").is_err());
    assert!(SelectorList::parse("div::before").is_err());
}

#[test]
fn css_path_and_parse_limits_work() {
    let (doc, roots) = parse_fragment(
        "<main><span>first</span><span>second</span></main>",
        ParseLimits::default(),
    )
    .unwrap();
    let spans = doc.node(roots[0]).children.clone();
    assert_eq!(
        doc.build_css_paths(&spans),
        vec![
            "main:nth-child(1) > span:nth-child(1)".to_owned(),
            "main:nth-child(1) > span:nth-child(2)".to_owned(),
        ]
    );

    let err_depth = parse_fragment(
        "<div><span><b>deep</b></span></div>",
        ParseLimits {
            max_depth: Some(2),
            ..ParseLimits::default()
        },
    )
    .unwrap_err();
    assert!(err_depth.contains(":max_depth (2)"), "{err_depth}");

    let err_attrs = parse_fragment(
        "<div a=\"1\" b=\"2\" c=\"3\"></div>",
        ParseLimits {
            max_attributes: Some(2),
            ..ParseLimits::default()
        },
    )
    .unwrap_err();
    assert!(err_attrs.contains(":max_attributes (2)"), "{err_attrs}");
}

#[test]
fn utf8_multibyte_after_bang_and_raw_close_never_panics_and_deep_selectors_reject() {
    let (doc1, r1) = parse_fragment("<!éééé><p>ok</p>", ParseLimits::default()).unwrap();
    assert!(doc1.serialize_html(&r1, false).contains("<p>ok</p>"));

    let (doc2, r2) = parse_fragment(
        "<script>let s = \"</😀😀\";</script><style>/* </ééé */</style>",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(r2.len(), 2);
    assert!(doc2.serialize_html(&r2, false).contains("</😀😀"));

    // Nested `:has()` is disallowed by CSS Selectors Level 4, and deep `:not(...)` / long chains reject cleanly.
    assert!(super::selector::SelectorList::parse("div:has(span:has(b))").is_err());
    let deep_not = format!("div{}{}", ":not(".repeat(40), "span)".repeat(40));
    assert!(super::selector::SelectorList::parse(&deep_not).is_err());
    let long_chain = vec!["div"; 80].join(" > ");
    assert!(super::selector::SelectorList::parse(&long_chain).is_err());
    assert!(super::selector::SelectorList::parse("li:nth-child(2n+1é of .x)").is_err());
}

/// Runs `work` on a helper thread and reports whether it finished within `limit`.
///
/// The exponential and quadratic inputs below take minutes or longer without the
/// fix and milliseconds with it, so the bound separates the two without timing
/// precision.
fn finishes_within(limit: std::time::Duration, work: impl FnOnce() + Send + 'static) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        work();
        let _ = tx.send(());
    });
    rx.recv_timeout(limit).is_ok()
}

#[test]
fn descendant_chain_over_deep_nesting_matches_in_polynomial_time() {
    let html = format!("{}{}", "<div>".repeat(50), "</div>".repeat(50));
    let selector = format!(".missing{}", " div".repeat(20));
    let finished = finishes_within(std::time::Duration::from_secs(10), move || {
        let (doc, roots) = parse_fragment(&html, ParseLimits::default()).unwrap();
        assert!(query_tags_and_texts(&doc, &roots, &selector).is_empty());
    });
    assert!(finished, "descendant matching revisited (node, step) pairs");

    let (doc, roots) = parse_fragment(
        "<div class=\"a\"><div><div class=\"b\"><span>hit</span></div></div></div>",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(
        query_tags_and_texts(&doc, &roots, ".a div .b span").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, ".b div .a span").len(),
        0
    );
}

#[test]
fn nth_child_formula_is_total_at_i64_extremes() {
    let (doc, roots) =
        parse_fragment("<ul><li>1</li><li>2</li></ul>", ParseLimits::default()).unwrap();
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li:nth-child(n-9223372036854775807)").len(),
        2
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li:nth-child(n-9223372036854775808)").len(),
        2
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li:nth-child(-n+9223372036854775807)").len(),
        2
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "li:nth-child(-9223372036854775808n+1)").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(
            &doc,
            &roots,
            "li:nth-last-child(9223372036854775807n-9223372036854775807)"
        )
        .len(),
        0
    );
}

#[test]
fn unterminated_raw_text_end_tag_candidates_scan_linearly() {
    let input = format!("<script>{}", "</script ".repeat(1_000_000));
    let expected_len = input.len() - "<script>".len();
    let finished = finishes_within(std::time::Duration::from_secs(10), move || {
        let (doc, roots) = parse_fragment(&input, ParseLimits::default()).unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(doc.collect_text(&roots, None).len(), expected_len);
    });
    assert!(
        finished,
        "each unclosed end-tag candidate rescanned the buffer"
    );
}

// Document cases from upstream LazyHTML 0.1.14 `test/lazy_html_test.exs`.
#[test]
fn upstream_document_cases_keep_head_raw_text_in_place() {
    let serialize_roots = |html: &str| {
        let (doc, roots) = parse_document(html, ParseLimits::default()).unwrap();
        roots
            .iter()
            .map(|&root| doc.serialize_html(&[root], false))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        serialize_roots(""),
        ["<html><head></head><body></body></html>"]
    );
    assert_eq!(
        serialize_roots("Hello world"),
        ["<html><head></head><body>Hello world</body></html>"]
    );
    assert_eq!(
        serialize_roots("<body>Hello world</body>"),
        ["<html><head></head><body>Hello world</body></html>"]
    );
    assert_eq!(
        serialize_roots(
            "<!-- Hello -->\n<html><head>\n  <title>Page</title>\n</head>\n<body>\n  \
             <div id=\"root\">\n    Hello world\n  </div>\n</body></html><!-- world -->"
        ),
        [
            "<!-- Hello -->",
            "<html><head>\n  <title>Page</title>\n</head>\n<body>\n  \
             <div id=\"root\">\n    Hello world\n  </div>\n</body></html>",
            "<!-- world -->",
        ]
    );

    let round_trip = "<!-- Top comment --><html><head>\n  <meta charset=\"UTF-8\"/>\n  \
        <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\"/>\n  \
        <title>Page</title>\n</head>\n<body>\n  <div id=\"root\" class=\"layout\">\n    \
        Hello world\n    <!-- Inner comment -->\n    <p>\n      \
        <span data-id=\"1\">Hello</span>\n      <span data-id=\"2\">world</span>\n    </p>\n    \
        <img src=\"/assets/image.jpeg\" alt=\"image\"/>\n    <form>\n      \
        <input class=\"input\" value=\"\" name=\"name\"/>\n    </form>\n    <script>\n      \
        console.log(1 && 2);\n    </script>\n    <style>\n      .parent > .child {\n        \
        &:hover {\n          display: none;\n        }\n      }\n    </style>\n    \
        &amp; &lt; &gt; &quot; &#39; € 🔥 🐈\n    \
        <div class=\"&amp; &lt; &gt; &quot; &#39; € 🔥 🐈\"></div>\n  </div>\n</body></html>";
    let (doc, roots) = parse_document(round_trip, ParseLimits::default()).unwrap();
    assert_eq!(doc.serialize_html(&roots, false), round_trip);

    let (doc, roots) = parse_document(
        "<html>\n  <head><title>Example</title></head>\n  \
         <body><main><p id=\"first\"></p><p id=\"second\"></p></main></body>\n</html>\n",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(
        query_tags_and_texts(&doc, &roots, "title"),
        [("title".to_owned(), "Example".to_owned())]
    );
    let mut paragraphs = Vec::new();
    let mut stack = roots.clone();
    while let Some(id) = stack.pop() {
        if matches!(&doc.node(id).kind, NodeKind::Element { tag, .. } if tag == "p") {
            paragraphs.push(id);
        }
        stack.extend(doc.node(id).children.iter().rev());
    }
    assert_eq!(
        doc.build_css_paths(&paragraphs),
        [
            "html:nth-child(1) > body:nth-child(2) > main:nth-child(1) > p:nth-child(1)",
            "html:nth-child(1) > body:nth-child(2) > main:nth-child(1) > p:nth-child(2)",
        ]
    );

    let html = "<div><span>Hello</span></div>";
    let limited = |max_depth| {
        parse_document(
            html,
            ParseLimits {
                max_depth: Some(max_depth),
                ..ParseLimits::default()
            },
        )
    };
    let (doc, roots) = limited(4).unwrap();
    assert_eq!(
        doc.serialize_html(&roots, false),
        format!("<html><head></head><body>{html}</body></html>")
    );
    assert!(limited(3).unwrap_err().contains(":max_depth (3)"));
}

#[test]
fn registered_nif_surface_matches_lazy_html_0_1_14_exports() {
    let mut registered: Vec<(&str, u32)> =
        inventory::iter::<dreamvm_core_bif::registry::CoreBifRegistration>
            .into_iter()
            .filter(|reg| reg.module == "Elixir.LazyHTML.NIF")
            .map(|reg| (reg.function, reg.arity))
            .collect();
    registered.sort_unstable();
    // `lib/lazy_html/nif.ex` in LazyHTML 0.1.14, excluding `__on_load__/0`.
    let mut exports = vec![
        ("from_document", 5),
        ("from_fragment", 5),
        ("to_html", 2),
        ("to_tree", 3),
        ("from_tree", 1),
        ("query", 2),
        ("filter", 2),
        ("query_by_id", 2),
        ("child_nodes", 1),
        ("parent_node", 1),
        ("nth_child", 1),
        ("css_path", 1),
        ("text", 2),
        ("attribute", 2),
        ("attributes", 1),
        ("tag", 1),
        ("nodes", 1),
        ("num_nodes", 1),
    ];
    exports.sort_unstable();
    assert_eq!(registered, exports);
}

#[test]
fn html_end_tag_before_body_opens_body_so_trailing_comments_reach_the_document() {
    let (doc, roots) = parse_document(
        "<!doctype html><html><head><title>Page</title></head></html><!--tail-->",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(roots.len(), 3, "doctype, html, and the trailing comment");
    assert_eq!(
        doc.serialize_html(&roots, false),
        "<html><head><title>Page</title></head><body></body></html><!--tail-->"
    );
}

#[test]
fn nested_is_descendant_selectors_match_in_polynomial_time() {
    let html = format!("{}{}", "<div>".repeat(50), "</div>".repeat(50));
    let mut selector = ".missing div".to_owned();
    for _ in 0..7 {
        selector = format!(":is({selector}) div");
    }
    let finished = finishes_within(std::time::Duration::from_secs(10), move || {
        let (doc, roots) = parse_fragment(&html, ParseLimits::default()).unwrap();
        assert!(query_tags_and_texts(&doc, &roots, &selector).is_empty());
    });
    assert!(
        finished,
        "nested :is() re-evaluated inner selectors per path"
    );

    let (doc, roots) = parse_fragment(
        "<section class=\"a\"><div><p class=\"b\"><span>hit</span></p></div></section>",
        ParseLimits::default(),
    )
    .unwrap();
    assert_eq!(
        query_tags_and_texts(&doc, &roots, ":is(:is(.a div) .b) span").len(),
        1
    );
    assert_eq!(
        query_tags_and_texts(&doc, &roots, ":is(:is(.b div) .a) span").len(),
        0
    );
}
