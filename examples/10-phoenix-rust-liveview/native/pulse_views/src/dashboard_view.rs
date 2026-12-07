//! `PulseDashboard`: a live service-health page written as a Rust LiveView.
//!
//! Phoenix runs the page: it owns the socket, keeps these assigns, and sends
//! the browser only what changed. Rust decides what the page shows.

use std::time::Duration;

use dreamvm::bif::BifCallError;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

use crate::components::{ServiceRow, filter_by_status};
use crate::telemetry_service::{CollectorRequest, FleetReport};

/// Phoenix's message bus, callable from Rust. `process` runs each call on the
/// LiveView's own process, so that process becomes the subscriber.
#[beam_module("Elixir.Phoenix.PubSub")]
mod pubsub {
    /// `Phoenix.PubSub.subscribe(pubsub, topic)`, which returns `:ok`.
    #[import(process)]
    pub fn subscribe(pubsub: Atom, topic: String) -> Atom;
}

/// Everything the page shows. `heex!` checks each `{@field}` against this
/// struct when the crate compiles.
#[derive(Assigns)]
pub struct Dashboard {
    pub round: i64,
    pub status_filter: String,
    pub notice: String,
    /// Every service the collector reported.
    pub fleet: KeyedRows<ServiceRow>,
    /// The services that match `status_filter`.
    pub rows: KeyedRows<ServiceRow>,
}

/// Browser events, named after the variants: `phx-change="filter"` and
/// `phx-submit="refresh"`. Form values arrive as strings.
#[derive(LiveEvent)]
pub enum DashboardEvent {
    Filter { status: String },
    Refresh,
}

/// Messages other BEAM processes send to this LiveView's process, such as
/// `{:sample, %{service: "search", latency_ms: 420}}`.
#[derive(Field)]
pub enum DashboardInfo {
    Sample { service: String, latency_ms: i64 },
}

impl Dashboard {
    fn new(report: FleetReport, status_filter: String) -> Result<Self, ViewError> {
        Ok(Self {
            round: report.round,
            rows: filter_by_status(&report.services, &status_filter)?,
            fleet: report.services,
            status_filter,
            notice: String::new(),
        })
    }
}

/// Like `GenServer.call(:telemetry_collector, request, 500)`.
async fn ask_collector(
    ctx: &mut ViewCtx<'_>,
    request: CollectorRequest,
) -> Result<FleetReport, BifCallError> {
    let timeout = Duration::from_millis(500);
    ctx.call(atom("telemetry_collector"), request, timeout)
        .await
}

pub struct PulseDashboard;

impl LiveView for PulseDashboard {
    const NAME: &'static str = "pulse_dashboard";
    type Assigns = Dashboard;
    type Event = DashboardEvent;
    type Info = DashboardInfo;

    fn template() -> &'static Template<Dashboard> {
        heex!(
            Dashboard,
            r#"<main id="pulse">
                 <h1>Service pulse</h1>
                 <form id="filter" phx-change="filter">
                   <label>Show
                     <select name="status">
                       <option value="all">all services</option>
                       <option value="healthy">healthy</option>
                       <option value="degraded">degraded</option>
                     </select>
                   </label>
                 </form>
                 <form id="refresh" phx-submit="refresh"><button>Refresh</button></form>
                 <p>Round <span id="round">{@round}</span>, showing <span id="filter-label">{@status_filter}</span>.</p>
                 <p id="notice">{@notice}</p>
                 <table>
                   <thead><tr><th>Service</th><th>Status</th><th>p99 ms</th><th>Last 8 requests</th></tr></thead>
                   <tbody id="services">{@rows}</tbody>
                 </table>
               </main>"#
        )
    }

    // Step 1: subscribe to samples and ask the collector for measurements.
    // Phoenix mounts a page twice: once for the plain HTTP response, then
    // again when the browser's WebSocket connects. Only the second one stays
    // around to receive messages.
    fn mount(
        _params: Payload<'_>,
        _session: Payload<'_>,
        _connect: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Dashboard>, ViewError> {
        Ok(ctx.async_step(|ctx| {
            Box::pin(async move {
                if ctx.connected() {
                    let samples = "samples".to_owned();
                    pubsub::subscribe(ctx, atom("Elixir.Pulse.PubSub"), samples).await?;
                }
                // With no collector there is no page to show: `?` fails the
                // mount, and Phoenix shows its error page.
                let report = ask_collector(ctx, CollectorRequest::Current).await?;
                Ok(ViewReady::new(Dashboard::new(report, "all".to_owned())?))
            })
        }))
    }

    async fn handle_event(
        event: DashboardEvent,
        mut page: Dashboard,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Dashboard>, LiveViewError> {
        match event {
            // Step 2: filter the rows already on the page.
            DashboardEvent::Filter { status } => {
                if !["all", "healthy", "degraded"].contains(&status.as_str()) {
                    return Err(ViewError::InvalidField.into());
                }
                page.rows = filter_by_status(&page.fleet, &status)?;
                page.status_filter = status;
                Ok(ViewReady::new(page))
            }
            // Step 3: ask the collector to close this round.
            DashboardEvent::Refresh => {
                match ask_collector(ctx, CollectorRequest::NextRound).await {
                    Ok(report) => page = Dashboard::new(report, page.status_filter)?,
                    // A failed refresh keeps the current page and says why.
                    Err(error) => {
                        page.notice = format!("Telemetry collector unavailable ({error})");
                    }
                }
                // Answer the browser's submit with the round it now shows.
                let round = page.round;
                Ok(ViewReady::new(page).reply([("round", round)])?)
            }
        }
    }

    // Step 4: another process broadcast a new latency sample.
    async fn handle_info(
        info: DashboardInfo,
        mut page: Dashboard,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Dashboard>, LiveViewError> {
        let DashboardInfo::Sample {
            service,
            latency_ms,
        } = info;
        // A latency below zero is a broken measurement; leave the page as is.
        if latency_ms < 0 {
            return Ok(ViewReady::new(page));
        }
        let mut fleet = page.fleet.rows().to_vec();
        let Some((_, row)) = fleet.iter_mut().find(|(_, row)| row.id == service) else {
            return Ok(ViewReady::new(page)); // not a service on this page
        };
        *row = row.with_sample(latency_ms)?;
        let update = [
            ("service", Value::from(service)),
            ("status", Value::from(row.status.clone())),
            ("p99_ms", Value::from(row.p99_ms)),
        ];
        page.fleet = KeyedRows::new(fleet)?;
        page.rows = filter_by_status(&page.fleet, &page.status_filter)?;
        Ok(ViewReady::new(page).push_event("pulse-updated", update)?)
    }
}
