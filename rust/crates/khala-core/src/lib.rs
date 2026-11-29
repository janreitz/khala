//! Khala's core: filesystem index, fuzzy matching, ranking, configuration and
//! actions. No UI and no windowing; both frontends build on `khala-app`,
//! which builds on this crate.
//!
//! Each module documents the C++ code it ports (`src/...` in the repository
//! root) and any deliberate deviations from it.

// Phase 0: the interfaces are stubs (todo!()), so some fields are never
// read yet. Remove once the Phase 1/2 implementations land.
#![allow(dead_code)]

pub mod actions;
pub mod apps;
pub mod config;
pub mod frecency;
pub mod fuzzy;
pub mod git;
pub mod grep;
pub mod highlight;
pub mod history;
pub mod index;
pub mod indexer;
pub mod keys;
pub mod packed;
pub mod platform;
pub mod ranker;
pub mod slot;
pub mod sources;
pub mod symbols;
