//! Fleet Core: one program that observes, plans, applies and restores.
//!
//! `model` holds every decision and has no file, network or clock access.
//! Everything else is an edge that feeds it validated values.

pub mod contract;
pub mod error;
pub mod model;
pub mod version;
