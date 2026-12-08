use super::*;
use crate::{Limits, StreamRow, Template, ViewEffects, heex, object_tail_checked};
use dreamvm::__private::core_bif::RegionOwnerBifExt;
use dreamvm::__private::core_heap::RegionOwner;
use dreamvm::__private::core_heap::region::TurnRead;
use dreamvm::__private::core_word::{AtomTable, TAG_CONS, TAG_TUPLE};

#[derive(Assigns)]
struct Row {}

impl StreamRow for Row {
    const TEMPLATE: &'static Template<Self> = heex!(Self, "<li id={@stream_dom_id}>row</li>");
}

#[derive(Assigns)]
struct Page {
    items: crate::LiveStream<Row>,
}

fn effects(nodes: usize, rows: usize) -> ViewEffects {
    ViewEffects {
        budget: ProjectionBudget::new(Limits {
            nodes,
            rows,
            ..Limits::default()
        }),
        ..ViewEffects::default()
    }
}

fn rows(count: usize) -> impl Iterator<Item = (String, Row)> {
    (0..count).map(|id| (format!("row-{id}"), Row {}))
}

// List terminators, scalar values, tuple headers, and cons cells each count as one node.
fn encoded_nodes(read: &TurnRead<'_, '_>, raw: RawWord) -> usize {
    match raw.tag() {
        TAG_CONS => {
            let cons = object_tail_checked(read, &[], raw, TAG_CONS)
                .unwrap()
                .unwrap();
            1 + encoded_nodes(read, cons[0]) + encoded_nodes(read, cons[1])
        }
        TAG_TUPLE => {
            let tuple = object_tail_checked(read, &[], raw, TAG_TUPLE)
                .unwrap()
                .unwrap();
            let arity = RawWord::header_payload(tuple[0].0);
            1 + tuple[1..=arity]
                .iter()
                .map(|&item| encoded_nodes(read, item))
                .sum::<usize>()
        }
        _ => 1,
    }
}

#[test]
fn bulk_stream_uses_exact_node_budget_at_staging_publication_and_encoding() {
    for count in [0, 1, 3] {
        let ceiling = 7 + 4 * count;
        let mut staged = effects(ceiling, 4);
        staged
            .stream(Page::ITEMS, rows(count), StreamInsert::default())
            .unwrap();
        assert_eq!(staged.budget.nodes(1), Err(ViewError::LimitExceeded));
        let mut short = effects(ceiling - 1, 4);
        assert_eq!(
            short.stream(Page::ITEMS, rows(count), StreamInsert::default()),
            Err(ViewError::LimitExceeded)
        );
        assert!(short.streams.is_empty());

        let publication = effects(ceiling, 4).budget;
        admit_stream_op(&staged.streams[0], &publication).unwrap();
        assert_eq!(publication.nodes(1), Err(ViewError::LimitExceeded));
        assert_eq!(
            admit_stream_op(&staged.streams[0], &effects(ceiling - 1, 4).budget),
            Err(ViewError::LimitExceeded)
        );

        let action = ready(
            ViewReady {
                effects: staged,
                ..ViewReady::new(Page {
                    items: crate::LiveStream::new(),
                })
            },
            false,
            (0, 0),
        )
        .unwrap();
        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(256, 64);
        let (raw, overflow) = owner
            .with_bif_ctx(|ctx| encode_action(&mut BifCtxSink::new(ctx, &atoms), &action).unwrap())
            .unwrap();
        assert!(overflow.is_none());
        let read = TurnRead::new(
            [&owner.young[..owner.young_top], &[], &[], &[]],
            &owner.bins,
        );
        let tuple = object_tail_checked(&read, &[], raw, TAG_TUPLE)
            .unwrap()
            .unwrap();
        assert_eq!(RawWord::header_payload(tuple[0].0), 8);
        // The enclosing streams list's final nil is accounted for by :ready.
        assert_eq!(encoded_nodes(&read, tuple[8]) - 1, ceiling);
    }
}

#[test]
fn stream_rows_at_row_limit() {
    let mut effects = effects(128, 4);
    effects
        .stream(Page::ITEMS, rows(4), StreamInsert::default())
        .unwrap();
    assert_eq!(
        effects.stream(Page::ITEMS, rows(5), StreamInsert::default()),
        Err(ViewError::LimitExceeded)
    );
    let budget = ProjectionBudget::new(Limits {
        rows: 3,
        ..Limits::default()
    });
    assert_eq!(
        admit_stream_op(&effects.streams[0], &budget),
        Err(ViewError::LimitExceeded)
    );
}
