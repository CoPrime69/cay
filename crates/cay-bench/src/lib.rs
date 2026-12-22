//! The bench runner's library: evaluation metrics and the `eval-text`, `eval`, `eval-router`, `router-assets`,
//! `personal` and `size` commands.
//! Text is normalised with `cay_core::router::normalise`, the rules router's own definition. Never
//! shipped.

#[cfg(windows)]
pub mod clicks;
pub mod dataset;
pub mod eval;
pub mod eval_router;
pub mod eval_text;
pub mod metrics;
#[cfg(windows)]
pub mod page;
pub mod personal;
pub mod retrieval;
#[cfg(windows)]
pub mod s28;
pub mod size;
