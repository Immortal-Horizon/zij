//! Zij Agent's daemon-side runtime and lifecycle engine.
//!
//! The daemon owns authenticated user hosts, workspace runtimes, scheduling,
//! execution admission, and recovery. Clients reach it through
//! `zij-protocol` and `zij-client`; CLI parsing and output formatting
//! live in the executable and application-client crates.

mod agent_profiles;
pub mod chatgpt_auth;
pub mod chatgpt_oauth;
#[doc(hidden)]
pub mod checkpoint_worker;
mod checkpoints;
pub mod credential_broker;
mod credential_broker_resolution;
mod session_state;
mod session_wire;
// Native IPC/process setup is audited here; tests also follow the daemon wire layout.
#[allow(unsafe_code, clippy::items_after_test_module)]
pub mod daemon;
pub mod local_models;
pub mod mcp_oauth;
pub mod mcp_oauth_discovery;
pub mod mcp_oauth_profile;
mod noop_executor;
pub mod project_init;
pub mod provider_health;
pub mod run_service;
pub mod runtime;
pub mod sandbox_runner;
pub mod scheduled_tasks;
mod shell_policy;
mod tool_output_store;
/// Contracts used by the one-shot Servo browser worker.
pub use zij_browser as browser;
#[cfg(any(unix, test))]
mod system_daemon;

#[cfg(target_os = "linux")]
mod execution_service;
#[cfg(target_os = "linux")]
pub use zij_sandbox_linux::LinuxWorkerRuntimeHost;
