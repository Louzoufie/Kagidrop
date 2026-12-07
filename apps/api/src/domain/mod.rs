//! Pure domain layer for KagiDrop MVP.
//!
//! Strictly free of external I/O crates (`sqlx`, `reqwest`, `aws-sdk-s3`, `axum`, `tokio::fs`)
//! per `AD-1` hexagonal architecture boundaries.

pub mod anti_bomb;
pub mod attest;
pub mod crypto;
pub mod error;
pub mod models;
pub mod ports;
pub mod pricing;
pub mod rebalance;
