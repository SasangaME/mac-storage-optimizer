//! Core layer of Mac Storage Optimizer.
//!
//! This crate has no UI code and no AI code. The `cli` and `app`
//! crates use it only through its public API.

pub mod classifier;
pub mod cleaner;
pub mod duplicates;
pub mod index;
pub mod permissions;
pub mod protected;
pub mod scanner;
pub mod units;
