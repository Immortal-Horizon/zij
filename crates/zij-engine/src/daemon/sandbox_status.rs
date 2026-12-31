//! Verified worker controls and platform profile notices.

pub(super) async fn verify_worker_backend() -> Result<(), String> {
    let runner = crate::sandbox_runner::SandboxRunner::new(
        zij_sandbox::SandboxMode::Enforce,
        None,
        zij_sandbox::SandboxComposer::new(),
    )
    .map_err(|error| error.to_string())?;
    let capabilities = runner.capabilities().map_err(|error| error.to_string())?;
    if capabilities.synthetic_root {
        Ok(())
    } else {
        Err(capabilities.deficiency_note.unwrap_or_else(|| {
            format!(
                "sandbox backend `{}` did not provide a verified execution profile",
                capabilities.name
            )
        }))
    }
}

pub(super) fn worker_sandbox_warning() -> Option<&'static str> {
    #[cfg(target_os = "freebsd")]
    {
        Some(
            "FreeBSD is using the limited Capsicum-only profile: read, glob, grep, write, edit, and patch workers are confined to one workspace capability; hard-link writes require approval. Scheduled runs are limited to those filesystem tools. Worker-created network sockets are not blocked, brokered egress is unavailable, and per-worker PID ceilings are unavailable.",
        )
    }
    #[cfg(target_os = "openbsd")]
    {
        Some(
            "OpenBSD pledge/unveil supports workspace-only read, glob, grep, write, edit, and patch workers, including scheduled filesystem-only tasks. Hard-linked writes require approval. Network and process creation are blocked; memory is bounded with per-process RLIMIT_DATA and RLIMIT_STACK. Other worker types fail closed.",
        )
    }
    #[cfg(windows)]
    {
        Some(
            "Sandboxed filesystem isolation is a known deficiency on Windows and will be addressed in a future release; running via noop backend.",
        )
    }
    #[cfg(not(any(windows, target_os = "freebsd", target_os = "openbsd")))]
    {
        #[cfg(target_os = "linux")]
        {
            None
        }
        #[cfg(not(target_os = "linux"))]
        {
            Some(
                "No verified platform sandbox backend is available; use sandbox.mode = \"off\" explicitly.",
            )
        }
    }
}
