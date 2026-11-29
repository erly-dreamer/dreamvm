//! `PulseDashboard`: a live service-health page written as a Rust LiveView.
//!
//! Phoenix runs the page: it owns the socket, keeps these assigns, and sends
//! the browser only what changed. Rust decides what the page shows.

use dreamvm_liveview::prelude::*;

use crate::components::{ServiceRow, filter_by_status};
use crate::telemetry_service::{CollectorRequest, FleetReport, Telemetry};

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
#[derive(LiveEvent)]
pub enum DashboardInfo {
    Sample { service: String, latency_ms: i64 },
}

/// What to do once the collector answers.
#[derive(LiveEvent)]
pub enum AfterReport {
    Mounted,
    Refreshed,
}

pub struct PulseDashboard;

impl LiveView for PulseDashboard {
    const NAME: &'static str = "pulse_dashboard";
    type Assigns = Dashboard;
    type Event = DashboardEvent;
    type Info = DashboardInfo;
    type Host = Telemetry;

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

    // Step 1: ask the collector for the current measurements.
    fn mount(
        _params: Payload<'_>,
        _session: Payload<'_>,
        _connect: Payload<'_>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::host(
            CollectorRequest::Current,
            AfterReport::Mounted,
        ))
    }

    fn handle_event(
        event: DashboardEvent,
        mut page: Dashboard,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        match event {
            // Step 2: filter the rows already on the page.
            DashboardEvent::Filter { status } => {
                if !["all", "healthy", "degraded"].contains(&status.as_str()) {
                    return Err(ViewError::InvalidField);
                }
                page.rows = filter_by_status(&page.fleet, &status)?;
                page.status_filter = status;
                Ok(ViewAction::ready(page))
            }
            // Step 3: ask the collector to close this round.
            DashboardEvent::Refresh => {
                let request = CollectorRequest::NextRound;
                Ok(ViewAction::host(request, AfterReport::Refreshed))
            }
        }
    }

    // Step 4: another process sent a new latency sample.
    fn handle_info(
        info: DashboardInfo,
        mut page: Dashboard,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let DashboardInfo::Sample {
            service,
            latency_ms,
        } = info;
        // A latency below zero is a broken measurement; leave the page as is.
        if latency_ms < 0 {
            return Ok(ViewAction::ready(page));
        }
        let mut fleet = page.fleet.rows().to_vec();
        let Some((_, row)) = fleet.iter_mut().find(|(_, row)| row.id == service) else {
            return Ok(ViewAction::ready(page)); // not a service on this page
        };
        *row = row.with_sample(latency_ms)?;
        let update = [
            ("service", service.into()),
            ("status", row.status.clone().into()),
            ("p99_ms", row.p99_ms.into()),
        ];
        page.fleet = KeyedRows::new(fleet)?;
        page.rows = filter_by_status(&page.fleet, &page.status_filter)?;
        let ready = ViewReady::new(page).push_event("pulse-updated", update)?;
        Ok(ViewAction::Ready(ready))
    }

    // Steps 1 and 3 finish here, once the collector has answered.
    fn resume_host(
        next: AfterReport,
        reply: Result<FleetReport, HostError>,
        original: Option<Dashboard>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewReady<Dashboard>, ViewError> {
        let page = match (reply, original) {
            (Ok(report), original) => {
                let status_filter = original.map_or("all".into(), |page| page.status_filter);
                Dashboard {
                    round: report.round,
                    rows: filter_by_status(&report.services, &status_filter)?,
                    fleet: report.services,
                    status_filter,
                    notice: String::new(),
                }
            }
            // A failed refresh keeps the current page and says why.
            (Err(error), Some(mut page)) => {
                page.notice = format!("Telemetry collector unavailable ({error:?})");
                page
            }
            // With no page to keep, the mount fails and Phoenix shows its error page.
            (Err(_), None) => return Err(ViewError::HostUnavailable),
        };
        let round = page.round;
        Ok(match next {
            AfterReport::Mounted => ViewReady::new(page),
            // Answer the browser's submit with the round it now shows.
            AfterReport::Refreshed => {
                ViewReady::new(page).reply(vec![("round".into(), round.into())])
            }
        })
    }
}
