//! FreeBSD and OpenBSD worker sandbox backends.
//!
//! Engine policy stays in `zij-engine`; these modules own the native
//! capability-mode worker launch and the Neurust sandbox backend adapters.

#![cfg(any(target_os = "freebsd", target_os = "openbsd"))]

/// Runtime host for Zij Agent's offline FreeBSD Capsicum and OpenBSD workers.
pub struct BsdWorkerRuntimeHost;

impl zij_tools::worker_runtime::WorkerRuntimeHost for BsdWorkerRuntimeHost {
    fn prepare_broker_network(&self) -> Result<(), String> {
        Err("Zij Agent's BSD worker profiles do not provide brokered egress".into())
    }

    fn worker_workspace_root(&self) -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from("/workspace"))
    }
}

#[cfg(target_os = "freebsd")]
#[allow(unsafe_code)]
pub mod freebsd_worker;
#[cfg(target_os = "openbsd")]
#[allow(unsafe_code)]
pub mod openbsd_worker;

#[cfg(target_os = "openbsd")]
mod openbsd_policy;

const FILESYSTEM_WORKERS: &[&str] = &[
    zij_tools::worker::READ,
    zij_tools::worker::GLOB,
    zij_tools::worker::GREP,
    zij_tools::worker::WRITE,
    zij_tools::worker::EDIT,
    zij_tools::worker::PATCH,
];

/// Whether a tool is supported by the BSD filesystem-only worker profiles.
#[must_use]
pub fn is_bsd_filesystem_tool(name: &str) -> bool {
    FILESYSTEM_WORKERS.contains(&name)
}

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
