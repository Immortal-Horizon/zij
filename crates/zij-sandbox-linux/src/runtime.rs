use std::path::PathBuf;

/// Linux worker host metadata for the portable worker protocol.
///
/// Network policy is deliberately not enforced by this adapter. Bubblewrap
/// workers share the host network namespace, so loopback and public traffic
/// remain available and any restriction belongs to the host firewall or a
/// separately configured network namespace.
#[cfg(target_os = "linux")]
pub struct LinuxWorkerRuntimeHost;

#[cfg(target_os = "linux")]
impl zij_tools::worker_runtime::WorkerRuntimeHost for LinuxWorkerRuntimeHost {
    fn prepare_broker_network(&self) -> Result<(), String> {
        Ok(())
    }

    fn worker_workspace_root(&self) -> Option<PathBuf> {
        Some(
            std::env::var_os("NEURUST_WORKSPACE_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/workspace")),
        )
    }

    fn use_direct_workspace_paths(&self) -> bool {
        true
    }

    fn use_direct_network(&self) -> bool {
        true
    }
}
