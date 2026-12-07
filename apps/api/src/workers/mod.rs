//! Background workers (settlement watcher, demo bootstrapper, circular auto-rebalancer, 7-day TTL sweeper).

pub mod auto_rebalancer;
pub mod demo_bootstrapper;
mod demo_fixtures;
pub mod settlement_watcher;
pub mod ttl_sweeper;
