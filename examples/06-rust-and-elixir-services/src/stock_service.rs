//! The inventory cache: a Rust service that the Elixir application starts and
//! supervises.
//!
//! Elixir reaches it with `GenServer.call(:inventory_cache, request)`. Each
//! request below is a Rust type whose Elixir shape is shown in its comment.

use std::collections::HashMap;

use dreamvm::introspection::DynInspect;
use dreamvm::prelude::*;
use dreamvm::resources::Resource;

use crate::catalog_resource::CatalogIndex;

/// `{:reserve, sku, quantity}`: hold stock for an order.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(Reservation)]
pub struct Reserve {
    pub sku: String,
    pub quantity: u32,
}

/// `{:reserved, remaining}`, `{:out_of_stock, available}`, or `:unknown_sku`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum Reservation {
    Reserved(u32),
    OutOfStock(u32),
    UnknownSku,
}

/// `{:price, sku}`: look up a unit price in the shared catalog.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(UnitPrice)]
pub struct Price {
    pub sku: String,
}

/// `{:unit_price, cents}` or `:unknown_sku`.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub enum UnitPrice {
    UnitPrice(i64),
    UnknownSku,
}

/// `:catalog`: share the catalog resource with the caller.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[reply(Resource<CatalogIndex>)]
pub enum ShareCatalog {
    Catalog,
}

/// Units on hand per SKU, the catalog, and the warehouse credentials.
/// `#[derive(Inspect)]` lets `:dreamvm_native.inspect_state/1` show the
/// fields; the API key is shown as `:"$redacted"`.
#[derive(Inspect)]
pub struct InventoryCache {
    available: HashMap<String, u32>,
    reservations: u32,
    #[inspect(skip)]
    catalog: Resource<CatalogIndex>,
    #[inspect(redact)]
    warehouse_api_key: String,
}

/// Builds the cache from the start argument Elixir passes:
/// `{[{sku, units}, ...], warehouse_api_key}`.
fn start(init: &(Vec<(String, u32)>, String)) -> ServiceSpec {
    let (stock, key) = init.clone();
    // The closure runs again for each restart, so it copies what it needs.
    ServiceSpec::typed(move || InventoryCache {
        available: stock.iter().cloned().collect(),
        reservations: 0,
        catalog: Resource::new(CatalogIndex::example()),
        warehouse_api_key: key.clone(),
    })
}

// Lets Elixir start this service with
// `:dreamvm_native.spawn_link(:inventory_cache, init, name)`.
dreamvm::register_service!("inventory_cache", start);

impl TypedGenServer for InventoryCache {
    type Calls = calls![Reserve, Price, ShareCatalog];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn inspect(&self) -> Option<&dyn DynInspect> {
        Some(self)
    }
}

impl HandleCall<Reserve> for InventoryCache {
    fn handle_call(
        &mut self,
        Reserve { sku, quantity }: Reserve,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Reservation, Self> {
        let reply = match self.available.get_mut(&sku) {
            None => Reservation::UnknownSku,
            Some(units) if *units < quantity => Reservation::OutOfStock(*units),
            Some(units) => {
                *units -= quantity;
                self.reservations += 1;
                Reservation::Reserved(*units)
            }
        };
        TypedCallReply::Reply(reply)
    }
}

impl HandleCall<Price> for InventoryCache {
    fn handle_call(
        &mut self,
        Price { sku }: Price,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<UnitPrice, Self> {
        let price = self.catalog.with_value(|catalog| catalog.price_cents(&sku));
        TypedCallReply::Reply(match price {
            Ok(Some(cents)) => UnitPrice::UnitPrice(cents),
            _ => UnitPrice::UnknownSku,
        })
    }
}

impl HandleCall<ShareCatalog> for InventoryCache {
    fn handle_call(
        &mut self,
        _: ShareCatalog,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Resource<CatalogIndex>, Self> {
        // Cloning a handle shares the same catalog; nothing is copied.
        TypedCallReply::Reply(self.catalog.clone())
    }
}
