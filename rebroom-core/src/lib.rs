// SPDX-License-Identifier: GPL-3.0-or-later
//! rebroom-core — engine library: scanning, safe actions, dedup, platform integration.
//!
//! This crate has no terminal dependency. A GUI front-end (Phase 7) can call
//! the same API. User-facing strings come from `locales/<lang>.toml` (`t!`/`tf!`, see `i18n`).

pub mod actions;
pub mod disk_map;
pub mod dupes;
pub mod fsx;
pub mod i18n;
pub mod model;
pub mod platform;
pub mod procs;
pub mod scan;
pub mod scan_cache;
pub mod undo;

// Core types used by all front-ends.
pub use model::{Action, Cat, Ctx, Item, Shared, Status, NCAT};
pub use fsx::{age_days, disk_free, human, log_path};
