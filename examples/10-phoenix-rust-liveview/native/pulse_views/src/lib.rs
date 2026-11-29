//! Rust views for the Pulse Phoenix application.
//!
//! `dreamvm run`, `dreamvm dev`, and `dreamvm test` build this crate and load
//! it into the VM before Mix starts. Phoenix then finds the dashboard by the
//! name `pulse_dashboard`, which the router passes in the LiveView session.
#![forbid(unsafe_code)]

pub mod components;
pub mod dashboard_view;
pub mod telemetry_service;

dreamvm_liveview::register_live_view!(dashboard_view::PulseDashboard);
