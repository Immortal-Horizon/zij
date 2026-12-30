//! Backend-agnostic sandbox plans and execution contracts.
//!
//! Layers describe intent, `SandboxComposer` resolves a deterministic plan, and
//! platform crates enforce that plan. The core crate deliberately contains no
//! operating-system `unsafe` code.

mod layers;
mod noop;
mod types;

pub use layers::*;
pub use noop::*;
pub use types::*;

// The legacy worker admission helpers remain public while execution surfaces
// migrate to the composable plan API.
#[doc(hidden)]
pub mod sandbox_fd_manifest;
#[doc(hidden)]
pub mod worker_sandbox;
