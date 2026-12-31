//! Linux worker runtime support for Zij Agent’s portable sandbox service.
//!
//! Bubblewrap namespace setup, cgroup v2 worker leases, and the Linux runtime
//! host for Zij Agent's portable sandbox service.

#[cfg(target_os = "linux")]
mod synthetic_root;
#[cfg(target_os = "linux")]
pub use synthetic_root::{LinuxNsBackend, default_registry};

#[allow(unsafe_code)]
#[cfg(target_os = "linux")]
mod runtime;

#[cfg(target_os = "linux")]
pub use runtime::LinuxWorkerRuntimeHost;

/// Directory where Linux workers receive approved executable descriptors.
pub const EXECUTABLES_DIRECTORY: &str = "/run/agent/executables";
