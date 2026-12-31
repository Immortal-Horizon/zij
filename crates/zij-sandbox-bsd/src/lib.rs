//! BSD sandbox backend placeholder.
//!
//! Native Capsicum, pledge/unveil, and jail execution are intentionally on
//! hold. The engine uses the noop backend with an explicit deficiency report
//! until a dedicated BSD design is approved.

#![cfg(any(target_os = "freebsd", target_os = "openbsd"))]

/// BSD plan backend while native jail/Capsicum composition is on hold.
#[derive(Clone, Copy, Debug, Default)]
pub struct BsdNoopBackend;

impl zij_sandbox::SandboxBackend for BsdNoopBackend {
    fn capabilities(&self) -> zij_sandbox::BackendCapabilities {
        zij_sandbox::BackendCapabilities {
            name: "noop".into(),
            synthetic_root: false,
            pid_isolation: false,
            resource_limits: false,
            deficiency_note: Some(
                "Native BSD/jail sandbox backend is currently on hold; running via noop backend."
                    .into(),
            ),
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
