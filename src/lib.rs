//! Fleet Core: one program that observes, plans, applies and restores.
//!
//! `model` holds every decision and has no file, network or clock access.
//! Everything else is an edge that feeds it validated values.

pub mod add;
pub mod apply;
pub mod attention;
pub mod computer;
pub mod config;
pub mod contract;
pub mod crash;
pub mod disk;
pub mod docker;
pub mod error;
pub mod explain;
pub mod failure;
pub mod git;
pub mod hands;
pub mod inspect;
pub mod inventory;
mod kept;
pub mod link;
pub mod look;
pub mod measure;
pub mod merged;
pub mod model;
pub mod monitor;
pub mod operate;
pub mod operations;
pub mod overview;
pub mod pair;
pub mod placed;
pub mod plan;
pub mod plist;
pub mod processes;
pub mod products;
pub mod projects;
pub mod remote;
pub mod review;
pub mod rollback;
pub mod services;
pub mod share;
pub mod snapshots;
mod ssh;
pub mod status;
pub mod store;
pub mod sync;
pub mod syncs;
pub mod tool;
pub mod tools;
pub mod version;
pub mod worker;
pub mod worktrees;
