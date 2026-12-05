//! Infrastructure adapters implementing `domain::ports`.

pub mod fnn_rpc;
pub mod http;
pub mod local_store;
pub mod logging;
pub mod r2_store;
pub mod ram_vault;
pub mod sqlite;
