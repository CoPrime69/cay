//! Router (L0 and the L2 client), planner, grammar builder, scheduler and locks, ModelManager, GPU priority queue, executor, classifier, provenance, cards and memory. Platform-free: builds and tests anywhere against the `cay-platform` fakes.

pub mod classifier;
pub mod exec;
pub mod ext;
pub mod gpu;
pub mod grammar;
pub mod input;
pub mod know;
pub mod llm;
pub mod memory;
pub mod model;
pub mod perception;
pub mod planner;
pub mod prompt;
pub mod router;
pub mod sched;
pub mod screen;
pub mod skills;
pub mod speech;
