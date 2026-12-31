//! Windows sandbox backend.
//!
//! Filesystem isolation is deliberately deferred. The platform uses the core
//! noop backend and reports this deficiency instead of claiming AppContainer
//! confinement.

#![cfg(windows)]

#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsNoopBackend;

impl zij_sandbox::SandboxBackend for WindowsNoopBackend {
    fn capabilities(&self) -> zij_sandbox::BackendCapabilities {
        zij_sandbox::BackendCapabilities {
            name: "noop".into(),
            synthetic_root: false,
            pid_isolation: false,
            resource_limits: false,
            deficiency_note: Some("Sandboxed filesystem isolation is a known deficiency on Windows and will be addressed in a future release; running via noop backend.".into()),
        }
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
