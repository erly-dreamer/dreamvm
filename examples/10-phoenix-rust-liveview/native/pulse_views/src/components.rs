//! The two building blocks of the dashboard table: one row per service and
//! one SVG bar per recent request.

use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

/// A service counts as degraded once its p99 latency passes this limit.
pub const DEGRADED_ABOVE_MS: i64 = 250;
/// How many recent requests each row keeps and draws.
pub const RECENT_REQUESTS: usize = 8;

/// One table row. `KeyedRows<ServiceRow>` gives every row a stable key, so
/// Phoenix only sends the rows that changed.
#[derive(Assigns, Encode, Decode, Clone, Debug)]
pub struct ServiceRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub p99_ms: i64,
    pub chart: ViewBox,
    pub bars: KeyedRows<LatencyBar>,
}

impl ComponentAssigns for ServiceRow {
    fn template() -> &'static Template<Self> {
        heex!(
            ServiceRow,
            r#"<tr id={@id}>
                 <td class="name">{@name}</td>
                 <td class={@status}>{@status}</td>
                 <td class="p99">{@p99_ms}</td>
                 <td><svg viewBox={@chart} width="96" height="24">{@bars}</svg></td>
               </tr>"#
        )
    }
}

/// One bar of a row's sparkline. `heex_svg!` checks this fragment as SVG,
/// so only SVG elements and finite numbers are accepted.
#[derive(Assigns, Encode, Decode, Clone, Debug)]
pub struct LatencyBar {
    pub latency_ms: i64,
    pub label: String,
    pub x: SvgNumber,
    pub y: SvgNumber,
    pub height: SvgNumber,
}

impl ComponentAssigns for LatencyBar {
    fn template() -> &'static Template<Self> {
        heex_svg!(
            LatencyBar,
            r#"<rect x={@x} y={@y} width="8" height={@height}><title>{@label}</title></rect>"#
        )
    }
}

impl ServiceRow {
    /// Build a row from the latest request latencies, oldest first.
    ///
    /// With eight samples, the 99th percentile is simply the slowest request.
    pub fn new(id: &str, name: &str, latencies_ms: &[i64]) -> Result<Self, ViewError> {
        let recent = &latencies_ms[latencies_ms.len().saturating_sub(RECENT_REQUESTS)..];
        let p99_ms = recent.iter().copied().max().unwrap_or(0);
        let status = if p99_ms > DEGRADED_ABOVE_MS {
            "degraded"
        } else {
            "healthy"
        };
        // The chart is at least 300 ms tall, and grows to fit the slowest bar.
        let top = p99_ms.max(300) as f64;
        let bars = recent.iter().enumerate().map(|(i, &ms)| {
            let bar = LatencyBar {
                latency_ms: ms,
                label: format!("{ms} ms"),
                x: SvgNumber::new(i as f64 * 10.0)?,
                y: SvgNumber::new(top - ms as f64)?,
                height: SvgNumber::new(ms as f64)?,
            };
            Ok((RowKey::from(i as i64), bar))
        });
        Ok(ServiceRow {
            id: id.to_owned(),
            name: name.to_owned(),
            status: status.to_owned(),
            p99_ms,
            chart: ViewBox {
                x: SvgNumber::new(0.0)?,
                y: SvgNumber::new(0.0)?,
                width: SvgNumber::new(RECENT_REQUESTS as f64 * 10.0)?,
                height: SvgNumber::new(top)?,
            },
            bars: KeyedRows::new(bars.collect::<Result<_, ViewError>>()?)?,
        })
    }

    /// This row with one more request latency appended.
    pub fn with_sample(&self, latency_ms: i64) -> Result<Self, ViewError> {
        let mut latencies: Vec<i64> = self.bars.rows().iter().map(|(_, b)| b.latency_ms).collect();
        latencies.push(latency_ms);
        Self::new(&self.id, &self.name, &latencies)
    }
}

/// The rows of `fleet` whose status is `status`, or all of them for `"all"`.
pub fn filter_by_status(
    fleet: &KeyedRows<ServiceRow>,
    status: &str,
) -> Result<KeyedRows<ServiceRow>, ViewError> {
    let rows = fleet.rows().iter();
    let matching = rows.filter(|(_, row)| status == "all" || row.status == status);
    KeyedRows::new(matching.cloned().collect())
}
