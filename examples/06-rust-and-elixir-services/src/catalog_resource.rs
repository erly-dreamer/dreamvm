//! The product catalog, shared between Rust and Elixir as a resource.
//!
//! A resource is Rust data that BEAM code holds by reference. Elixir sees an
//! opaque reference it can store or send in messages; every holder points at
//! the same Rust value, so the catalog is never copied. The value is freed
//! when the last Rust handle and the last Elixir reference are gone.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm::resources::resource;

/// Prices for every SKU the store sells, plus a count of price lookups.
#[resource(name = "catalog_index")]
pub struct CatalogIndex {
    prices_cents: BTreeMap<String, i64>,
    lookups: AtomicU64,
}

impl CatalogIndex {
    /// The example store's catalog.
    pub fn example() -> Self {
        let prices_cents = [("mug", 1_200), ("poster", 2_500), ("tote", 1_800)]
            .into_iter()
            .map(|(sku, cents)| (sku.to_owned(), cents))
            .collect();
        Self {
            prices_cents,
            lookups: AtomicU64::new(0),
        }
    }

    /// The unit price of `sku`, counting the lookup.
    pub fn price_cents(&self, sku: &str) -> Option<i64> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        self.prices_cents.get(sku).copied()
    }

    /// How many prices have been looked up through any handle.
    pub fn lookups(&self) -> u64 {
        self.lookups.load(Ordering::Relaxed)
    }
}
