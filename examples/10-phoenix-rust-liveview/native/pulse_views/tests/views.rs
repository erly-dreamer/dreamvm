//! Rust-side checks of the view code. These run with plain `cargo test`:
//! `Template::render_html` renders a template to HTML without a VM.

use dreamvm_liveview::prelude::*;
use pulse_views::components::{ServiceRow, filter_by_status};
use pulse_views::dashboard_view::{Dashboard, PulseDashboard};

const EDGE: [i64; 8] = [180, 480, 220, 205, 190, 230, 210, 260];

fn html<A: ComponentAssigns>(assigns: &A) -> String {
    A::template()
        .render_html(assigns, &ProjectionBudget::default())
        .expect("template renders")
}

#[test]
fn a_row_escapes_the_service_name() {
    let row = ServiceRow::new("edge", "<edge & auth>", &EDGE).unwrap();
    let html = html(&row);
    assert!(
        html.contains("<td class=\"name\">&lt;edge &amp; auth&gt;</td>"),
        "{html}"
    );
    assert!(!html.contains("<edge"), "{html}");
}

#[test]
fn p99_is_the_slowest_recent_request_and_sets_the_status() {
    let at_limit = ServiceRow::new("a", "a", &[100, 250]).unwrap();
    assert_eq!(
        (at_limit.p99_ms, at_limit.status.as_str()),
        (250, "healthy")
    );
    let over = ServiceRow::new("b", "b", &[100, 251]).unwrap();
    assert_eq!((over.p99_ms, over.status.as_str()), (251, "degraded"));
}

#[test]
fn each_request_becomes_one_svg_bar_scaled_to_the_chart() {
    let row = ServiceRow::new("edge", "<edge & auth>", &EDGE).unwrap();
    let html = html(&row);
    // The chart is as tall as the slowest request, so the 480 ms bar fills it.
    assert!(html.contains("viewBox=\"0 0 80 480\""), "{html}");
    assert!(
        html.contains(
            "<rect x=\"10\" y=\"0\" width=\"8\" height=\"480\"><title>480 ms</title></rect>"
        ),
        "{html}"
    );
    assert_eq!(html.matches("<rect ").count(), 8);
}

#[test]
fn a_new_sample_replaces_the_oldest_request() {
    let row = ServiceRow::new("edge", "<edge & auth>", &EDGE).unwrap();
    let next = row.with_sample(90).unwrap();
    let latencies: Vec<i64> = next.bars.rows().iter().map(|(_, b)| b.latency_ms).collect();
    assert_eq!(latencies, [480, 220, 205, 190, 230, 210, 260, 90]);
    assert_eq!(next.p99_ms, 480);
}

#[test]
fn the_dashboard_renders_the_rows_it_is_given() {
    let fleet = KeyedRows::new(vec![
        (
            "search".into(),
            ServiceRow::new("search", "search", &[45, 60]).unwrap(),
        ),
        (
            "edge".into(),
            ServiceRow::new("edge", "<edge & auth>", &EDGE).unwrap(),
        ),
    ])
    .unwrap();
    let page = Dashboard {
        round: 3,
        status_filter: "all".into(),
        notice: String::new(),
        rows: fleet.clone(),
        fleet,
    };
    let html = PulseDashboard::template()
        .render_html(&page, &ProjectionBudget::default())
        .unwrap();
    assert!(html.contains("<span id=\"round\">3</span>"), "{html}");
    assert!(
        html.contains("<tr id=\"search\">") && html.contains("<tr id=\"edge\">"),
        "{html}"
    );
}

#[test]
fn filtering_keeps_each_row_key() {
    // Phoenix matches rows by key, so a row that moves from third place to
    // first must keep its own key rather than take the first row's.
    let fleet = KeyedRows::new(vec![
        (
            "checkout".into(),
            ServiceRow::new("checkout", "checkout-api", &[120]).unwrap(),
        ),
        (
            "search".into(),
            ServiceRow::new("search", "search", &[45]).unwrap(),
        ),
        (
            "edge".into(),
            ServiceRow::new("edge", "<edge & auth>", &EDGE).unwrap(),
        ),
    ])
    .unwrap();
    let degraded = filter_by_status(&fleet, "degraded").unwrap();
    let [(key, row)] = degraded.rows() else {
        panic!("expected only the edge row");
    };
    assert!(*key == RowKey::from("edge"));
    assert_eq!(row.id, "edge");
}
