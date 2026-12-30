//! Windows AppContainer worker plumbing.
//!
//! Zij Agent's engine owns admission policy and tool routing. This crate owns
//! Windows-specific launch controls, inherited-pipe transport, and the
//! brokered `WorkspaceFs` adapter used by admitted workers.

#![cfg(windows)]

#[allow(unsafe_code)]
#[doc(hidden)]
pub mod windows_worker;
pub mod worker_pipe_mux;
mod workspace_broker;

pub use workspace_broker::WindowsWorkerRuntimeHost;

/// Plan backend used until Windows filesystem isolation is designed. It is
/// deliberately explicit about the missing guarantee instead of pretending
/// that AppContainer is active.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsNoopBackend;

impl zij_sandbox::SandboxBackend for WindowsNoopBackend {
    fn capabilities(&self) -> zij_sandbox::BackendCapabilities {
        zij_sandbox::BackendCapabilities { name: "noop".into(), synthetic_root: false, pid_isolation: false, resource_limits: false, deficiency_note: Some("Sandboxed filesystem isolation is a known deficiency on Windows and will be addressed in a future release; running via noop backend.".into()) }
    }
    fn validate(&self, plan: &zij_sandbox::SandboxPlan) -> Result<(), zij_sandbox::SandboxError> {
        zij_sandbox::NoopBackend.validate(plan)
    }
    fn spawn(
        &self,
        plan: &zij_sandbox::SandboxPlan,
        stdio: zij_sandbox::StdioConfig,
    ) -> Result<zij_sandbox::SandboxedChild, zij_sandbox::SandboxError> {
        zij_sandbox::NoopBackend.spawn(plan, stdio)
    }
}
