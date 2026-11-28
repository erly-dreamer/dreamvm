//! Focused unit tests for `LazyHTML` HTML5 parsing, serialization, and CSS selectors.

use super::parser::{ParseLimits, parse_document, parse_fragment};
use super::selector::SelectorList;
use super::{LazyHtmlDoc, NodeId, NodeKind};

fn query_tags_and_texts(
    doc: &LazyHtmlDoc,
    roots: &[NodeId],
    selector: &str,
) -> Vec<(String, String)> {
    let sel = SelectorList::parse(selector).expect("valid selector");
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for &root in roots {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if let NodeKind::Element { tag, .. } = &doc.node(id).kind
                && sel.matches(doc, id)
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
