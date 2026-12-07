//! `TelemetryCollector`: a Rust service that owns the latency measurements.
//!
//! It runs as an ordinary registered BEAM process named `telemetry_collector`.
//! The Elixir supervision tree starts it, and the dashboard calls it the same
//! way Elixir code calls a `GenServer`.

use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

use crate::components::{RECENT_REQUESTS, ServiceRow};

/// The questions a dashboard can ask the collector.
#[derive(Encode, Decode, Request, Clone, Copy)]
#[reply(FleetReport)]
pub enum CollectorRequest {
    /// The latest measurements, without changing anything.
    Current,
    /// Close the current measurement round and report the next one.
    NextRound,
}

/// The collector's answer: one ready-to-render row per service.
#[derive(Assigns, Encode, Decode, Clone, Debug)]
pub struct FleetReport {
    pub round: i64,
    pub services: KeyedRows<ServiceRow>,
}

/// Recorded request latencies (ms) for three services. Each round shows the
/// next window of eight requests, so refreshing changes the numbers.
const FLEET: [(&str, &str, [i64; 12]); 3] = [
    (
        "checkout",
        "checkout-api",
        [120, 95, 140, 110, 105, 130, 98, 115, 310, 290, 125, 100],
    ),
    (
        "search",
        "search",
        [45, 60, 52, 48, 70, 55, 62, 58, 50, 47, 66, 53],
    ),
    (
        "edge",
        "<edge & auth>",
        [180, 480, 220, 205, 190, 230, 210, 260, 120, 115, 140, 130],
    ),
];

pub struct TelemetryCollector {
    round: i64,
}

impl TelemetryCollector {
    fn report(&self) -> FleetReport {
        let start = (self.round - 1) as usize;
        let rows = FLEET.iter().map(|(id, name, history)| {
            let window: Vec<i64> = (0..RECENT_REQUESTS)
                .map(|i| history[(start + i) % history.len()])
                .collect();
            let row = ServiceRow::new(id, name, &window).expect("recorded latencies are finite");
            (RowKey::from(*id), row)
        });
        FleetReport {
            round: self.round,
            services: KeyedRows::new(rows.collect()).expect("three services with distinct ids"),
        }
    }
}

impl TypedGenServer for TelemetryCollector {
    type Calls = CollectorRequest;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<CollectorRequest> for TelemetryCollector {
    fn handle_call(
        &mut self,
        request: CollectorRequest,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<FleetReport, Self> {
        if let CollectorRequest::NextRound = request {
            self.round += 1;
        }
        TypedCallReply::Reply(self.report())
    }
}

fn start_collector(_args: &Vec<OwnedTerm>) -> ServiceSpec {
    ServiceSpec::typed(|| TelemetryCollector { round: 1 })
}

// Elixir starts this with `DreamVM.Native.spawn_link(:telemetry_collector, [], :telemetry_collector)`.
dreamvm::register_service!("telemetry_collector", start_collector);
