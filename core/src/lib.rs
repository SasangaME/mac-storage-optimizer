//! Core layer of Mac Storage Optimizer.
//!
//! This crate has no UI code and no AI code (NFR-7). The `cli` and `app`
//! crates use it only through its public API.

pub mod index;
pub mod scanner;
