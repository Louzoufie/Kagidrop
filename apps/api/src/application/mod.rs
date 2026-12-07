//! Application layer (use-cases, startup config invariants, state coordination).

pub mod config;
pub mod demo_registry;
pub mod drop_service;
pub mod state_coordinator;
pub mod telemetry_service;

pub use telemetry_service::{
    ManualResetResult, RebalanceOutcome, RebalanceTrigger, TelemetryChannelView,
    TelemetryDropSummary, TelemetryKpis, TelemetryNodeView, TelemetryService, TelemetrySnapshot,
    run_guarded_reverse_rebalance,
};
