//! Durable per-user plugin Worker lifecycle.

mod state;
mod supervisor;

pub use state::WorkerDefinition;
pub use supervisor::{WorkerLimits, WorkerSupervisor};

#[cfg(test)]
pub(crate) use state::{RuntimeState, StateStore};
#[cfg(test)]
pub(crate) use supervisor::observed_process_for_test;
