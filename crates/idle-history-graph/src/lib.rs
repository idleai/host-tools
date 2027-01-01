//! Portable activity ordering, causal lanes and retained graph routes.
//!
//! Native history queries and browser clients share these indexed algorithms.
//! Callers supply recorded relationships and consume abstract rows and lanes.

mod layout;
pub mod live;

// Select the browser backend for the index's transitive dependency.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use getrandom as _;
