//! Namespace composition is checked before native descriptor publication.
#![forbid(unsafe_code)]

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::__private::{ContentContext, render_content, render_text};
use dreamvm_liveview::RenderField;
use dreamvm_liveview::prelude::*;
use std::time::Duration;

#[derive(Assigns, Encode, Clone)]
struct Svg {
    label: String,
    destination: InternalRoute,
}
impl ComponentAssigns for Svg {
    fn template() -> &'static Template<Self> {
        heex_svg!(
            Self,
            "<g><a href={@destination}><title>{@label}</title><circle r=\"4\"/></a></g>"
        )
    }
}
#[derive(Assigns, Clone)]
struct Html {
    label: String,
}
impl ComponentAssigns for Html {
    fn template() -> &'static Template<Self> {
        heex!(Self, "<div>{@label}</div>")
    }
}
#[derive(Assigns)]
struct Composition {
    html: Option<Component<Html>>,
    svg: Component<Svg>,
    rows: KeyedRows<Svg>,
    label: String,
}
fn svg() -> Svg {
    Svg {
        label: "<unsafe & escaped>".into(),
        destination: InternalRoute::parse("/selected?q=1&other=2").unwrap(),
    }
}
#[test]
fn compiled_slots_enforce_context_through_components_options_and_rows() {
    let a = Composition {
        html: Some(Component::new(Html {
            label: "safe".into(),
        })),
        svg: Component::new(svg()),
        rows: KeyedRows::new(vec![(1.into(), svg())]).unwrap(),
        label: "<&>".into(),
    };
    let good = heex!(
        Composition,
        "<main>{@html}<svg>{@svg}{@rows}<title>{@label}</title></svg></main>"
    );
    for slot in good.slots() {
        (slot.render)(&a, &ProjectionBudget::default()).unwrap();
    }
    let rendered_html = good.render_html(&a, &ProjectionBudget::default()).unwrap();
    assert!(rendered_html.contains("<div>safe</div>"));
    assert!(rendered_html.contains("&lt;unsafe &amp; escaped&gt;"));
    assert!(rendered_html.contains("<title>&lt;&amp;&gt;</title>"));
    let bad = heex!(
        Composition,
        "<main>{@svg}{@rows}<svg>{@html}<title>{@rows}</title><desc>{@svg}</desc></svg></main>"
    );
    for slot in bad.slots() {
        assert!(matches!(
            (slot.render)(&a, &ProjectionBudget::default()),
            Err(ViewError::InvalidContext)
        ));
    }
    let absent = Composition {
        html: None,
        rows: KeyedRows::empty(),
        ..a
    };
    // None clears safely, but an empty keyed collection retains its template context.
    assert!(
        (bad.slots()[2].render)(&absent, &ProjectionBudget::default())
            .unwrap()
            .is_empty_content()
    );
    for index in [1, 3] {
        assert!(matches!(
            (bad.slots()[index].render)(&absent, &ProjectionBudget::default()),
            Err(ViewError::InvalidContext)
        ));
    }
    // A fragment containing only a slot still inherits SVG at its outer edge.
    let fragment = heex_svg!(Composition, "{@svg}{@rows}");
    for slot in fragment.slots() {
        (slot.render)(&absent, &ProjectionBudget::default()).unwrap();
    }
    assert_ne!(
        heex!(Composition, "{@svg}").fingerprint(),
        heex_svg!(Composition, "{@svg}").fingerprint()
    );
    assert_ne!(
        heex!(Composition, "static").fingerprint(),
        heex_svg!(Composition, "static").fingerprint()
    );
}

// Public custom rendering can forward opaque values, but cannot erase their context.
#[derive(Assigns)]
struct Forwarded {
    svg: Component<Svg>,
}
impl RenderField for Forwarded {
    fn render(&self, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        self.svg.render(b)
    }
}
#[test]
fn opaque_forwarded_content_and_scalar_text_keep_the_same_boundary_and_budget() {
    let value = Forwarded {
        svg: Component::new(svg()),
    };
    assert!(matches!(
        render_text(&value, &ProjectionBudget::default()),
        Err(ViewError::InvalidContext)
    ));
    assert!(matches!(
        render_content(
            &value,
            ContentContext::TextOnly,
            &ProjectionBudget::default()
        ),
        Err(ViewError::InvalidContext)
    ));
    render_content(&value, ContentContext::Svg, &ProjectionBudget::default()).unwrap();
    let present = Some(Component::new(svg()));
    assert!(matches!(
        render_text(&present, &ProjectionBudget::default()),
        Err(ViewError::InvalidContext)
    ));
    render_content(&present, ContentContext::Svg, &ProjectionBudget::default()).unwrap();
    for context in [
        ContentContext::Html,
        ContentContext::Svg,
        ContentContext::TextOnly,
    ] {
        assert_eq!(
            render_content(&"<&>".to_string(), context, &ProjectionBudget::default())
                .unwrap()
                .as_text(),
            Some("&lt;&amp;&gt;")
        );
    }
    let budget = ProjectionBudget::new(Limits {
        bytes: 250,
        ..Limits::default()
    });
    let rows = KeyedRows::new(vec![(1.into(), svg()), (2.into(), svg())]).unwrap();
    assert!(matches!(
        render_content(&rows, ContentContext::Svg, &budget),
        Err(ViewError::LimitExceeded)
    ));
}

#[derive(Assigns, Encode)]
struct Page {
    label: String,
    child: Component<Svg>,
}
#[derive(LiveEvent)]
enum Event {
    Noop,
}
struct InvalidChild;
struct InvalidRoot;
macro_rules! view {
    ($name:ident, $key:literal, $template:expr) => {
        impl LiveView for $name {
            const NAME: &'static str = $key;
            type Assigns = Page;
            type Event = Event;
            type Info = Event;
            type Host = NoHost;
            fn template() -> &'static Template<Page> {
                $template
            }
            fn mount(
                _: Payload<'_>,
                _: Payload<'_>,
                _: Payload<'_>,
                _: &ViewCtx<'_>,
            ) -> Result<ViewAction<Self>, ViewError> {
                Ok(ViewAction::ready(Page {
                    label: "prepared before invalid child".into(),
                    child: Component::new(svg()),
                }))
            }
            fn handle_event(
                _: Event,
                page: Page,
                _: &ViewCtx<'_>,
            ) -> Result<ViewAction<Self>, ViewError> {
                Ok(ViewAction::ready(page))
            }
        }
        register_live_view!($name);
    };
}
view!(
    InvalidChild,
    "svg_invalid_child",
    heex!(
        Page,
        "<main>{@label}<svg><title>{@child}</title></svg></main>"
    )
);
view!(
    InvalidRoot,
    "svg_invalid_root",
    heex_svg!(Page, "<g><circle r=\"2\"/></g>")
);
#[beam_module("dreamvm_liveview")]
mod native {
    #[import]
    pub(super) fn template(key: String) -> OwnedTerm;
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Page, track: bool) -> Vec<OwnedTerm>;
}
#[test]
fn actual_native_render_refuses_wrong_context_and_all_static_svg_view_roots() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let timeout = Duration::from_secs(10);
    assert!(native::template_blocking(vm.node(), "svg_invalid_child".into(), timeout).is_ok());
    assert!(native::template_blocking(vm.node(), "svg_invalid_root".into(), timeout).is_err());
    for key in ["svg_invalid_child", "svg_invalid_root"] {
        for track in [false, true] {
            assert!(
                native::render_dynamics_blocking(
                    vm.node(),
                    key.into(),
                    Page {
                        label: "prepared before invalid child".into(),
                        child: Component::new(svg())
                    },
                    track,
                    timeout
                )
                .is_err()
            );
        }
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
