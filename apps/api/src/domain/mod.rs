//! Pure domain layer for KagiDrop MVP.
//!
//! Strictly free of external I/O crates (`sqlx`, `reqwest`, `aws-sdk-s3`, `axum`, `tokio::fs`)
//! per `AD-1` hexagonal architecture boundaries.

pub mod error;
pub mod models;
pub mod ports;
