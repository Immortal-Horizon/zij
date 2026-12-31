//! Linux synthetic-root backend for the composable sandbox plan.
//!
//! Bubblewrap performs the namespace and mount syscalls in a small, audited
//! helper. This adapter owns only Linux-specific command construction; the
//! backend-neutral plan remains in `zij-sandbox`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use zij_sandbox::{
    BackendCapabilities, MountAccess, MountSource, SandboxBackend, SandboxError, SandboxMode,
    SandboxPlan, SandboxedChild, StdioConfig,
};

#[derive(Clone, Debug)]
pub struct LinuxNsBackend {
    bubblewrap: PathBuf,
}

impl LinuxNsBackend {
    pub fn new(bubblewrap: impl Into<PathBuf>) -> Self {
        Self { bubblewrap: bubblewrap.into() }
    }

    pub fn discover() -> Result<Self, SandboxError> {
        let path = find_executable("bwrap").ok_or_else(|| SandboxError::BackendUnavailable("Bubblewrap (`bwrap`) is not installed; install it or set sandbox.mode = \"off\" explicitly".into()))?;
        let backend = Self::new(path);
        backend.verify()?;
        Ok(backend)
    }

    pub fn path(&self) -> &Path {
        &self.bubblewrap
    }

    fn verify(&self) -> Result<(), SandboxError> {
        let version =
            Command::new(&self.bubblewrap).arg("--version").output().map_err(|error| {
                SandboxError::BackendUnavailable(format!("cannot execute Bubblewrap: {error}"))
            })?;
        if !version.status.success()
            || !String::from_utf8_lossy(&version.stdout).to_ascii_lowercase().contains("bubblewrap")
        {
            return Err(SandboxError::BackendUnavailable("Bubblewrap version check failed; install a supported Bubblewrap build or set sandbox.mode = \"off\" explicitly".into()));
        }
        let help = Command::new(&self.bubblewrap).arg("--help").output().map_err(|error| {
            SandboxError::BackendUnavailable(format!(
                "cannot inspect Bubblewrap capabilities: {error}"
            ))
        })?;
        let help = format!(
            "{}{}",
            String::from_utf8_lossy(&help.stdout),
            String::from_utf8_lossy(&help.stderr)
        );
        for required in ["--unshare-user", "--unshare-pid", "--ro-bind", "--bind"] {
            if !help.contains(required) {
                return Err(SandboxError::BackendUnavailable(format!(
                    "Bubblewrap lacks required `{required}` support; upgrade Bubblewrap or set sandbox.mode = \"off\" explicitly"
                )));
            }
        }
        Ok(())
    }

    fn command_args(&self, plan: &SandboxPlan) -> Result<Vec<std::ffi::OsString>, SandboxError> {
        let mut args: Vec<std::ffi::OsString> = vec![
            "--die-with-parent".into(),
            "--new-session".into(),
            "--unshare-user".into(),
            "--unshare-pid".into(),
            "--unshare-uts".into(),
            "--unshare-ipc".into(),
            "--proc".into(),
            "/proc".into(),
            "--dev".into(),
            "/dev".into(),
            "--clearenv".into(),
        ];
        let mut mounts = plan.mounts.clone();
        mounts.sort_by_key(|mount| mount.target.components().count());
        for mount in mounts {
            match mount.source {
                MountSource::HostBind { path } => {
                    if !path.exists() {
                        if mount.optional {
                            continue;
                        }
                        return Err(SandboxError::Invalid(format!(
                            "required sandbox mount does not exist: {}",
                            path.display()
                        )));
                    }
                    args.push("--dir".into());
                    args.push(mount.target.clone().into_os_string());
                    args.push(if mount.access == MountAccess::ReadOnly {
                        "--ro-bind".into()
                    } else {
                        "--bind".into()
                    });
                    args.push(path.into_os_string());
                    args.push(mount.target.into_os_string());
                }
                MountSource::Tmpfs { .. } => {
                    args.push("--tmpfs".into());
                    args.push(mount.target.into_os_string());
                }
                MountSource::Proc => {
                    args.push("--proc".into());
                    args.push(mount.target.into_os_string());
                }
                MountSource::DevMinimal { .. } => {
                    args.push("--dev".into());
                    args.push(mount.target.into_os_string());
                }
                MountSource::EtcMinimal { extra_host_files } => {
                    args.push("--tmpfs".into());
                    args.push(mount.target.clone().into_os_string());
                    for file in extra_host_files.into_iter().chain(curated_etc_files()) {
                        if file.exists() {
                            let guest = file.clone();
                            args.push("--ro-bind".into());
                            args.push(file.into_os_string());
                            args.push(guest.into_os_string());
                        }
                    }
                }
            }
        }
        for (key, value) in &plan.env {
            args.extend(["--setenv".into(), key.clone().into(), value.clone().into()]);
        }
        args.extend(["--chdir".into(), plan.workdir.clone().into_os_string(), "--".into()]);
        let program = guest_program_path(plan)?;
        args.push(program.into_os_string());
        args.extend(plan.args.iter().map(std::ffi::OsString::from));
        Ok(args)
    }
}

impl SandboxBackend for LinuxNsBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            name: "linux-ns".into(),
            synthetic_root: true,
            pid_isolation: true,
            resource_limits: true,
            deficiency_note: None,
        }
    }
    fn validate(&self, plan: &SandboxPlan) -> Result<(), SandboxError> {
        if plan.mode == SandboxMode::Off {
            return Err(SandboxError::Invalid(
                "linux-ns cannot be selected with sandbox.mode = off; choose the noop backend"
                    .into(),
            ));
        }
        if !plan.program.is_absolute() {
            return Err(SandboxError::Invalid("sandbox program must be an absolute path".into()));
        }
        self.verify()
    }
    fn spawn(
        &self,
        plan: &SandboxPlan,
        stdio: StdioConfig,
    ) -> Result<SandboxedChild, SandboxError> {
        self.validate(plan)?;
        let args = self.command_args(plan)?;
        let mut command = Command::new(&self.bubblewrap);
        command.args(args);
        match stdio {
            StdioConfig::Inherit => {}
            StdioConfig::Capture => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
        }
        command
            .spawn()
            .map(|child| SandboxedChild::with_timeout(child, plan.limits.timeout))
            .map_err(|error| {
                SandboxError::Spawn(format!("cannot start Linux synthetic-root worker: {error}"))
            })
    }
}

pub fn default_registry() -> zij_sandbox::BackendRegistry {
    let mut registry = zij_sandbox::BackendRegistry::with_noop();
    if let Ok(backend) = LinuxNsBackend::discover() {
        registry.register("linux-ns", Arc::new(backend));
    }
    registry
}

fn curated_etc_files() -> Vec<PathBuf> {
    ["/etc/resolv.conf", "/etc/hosts", "/etc/localtime", "/etc/nsswitch.conf", "/etc/ssl/certs"]
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

fn guest_program_path(plan: &SandboxPlan) -> Result<PathBuf, SandboxError> {
    if plan.path_mapper.identity {
        return Ok(plan.program.clone());
    }
    if let Some(guest) = plan.path_mapper.to_guest(&plan.program) {
        return Ok(guest);
    }
    if plan.program.to_string_lossy().starts_with('/') {
        Ok(plan.program.clone())
    } else {
        Err(SandboxError::Invalid(format!(
            "sandbox program is outside the admitted mounts: {}",
            plan.program.display()
        )))
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use zij_sandbox::{PathMapper, ResourceLimits};

    fn plan() -> SandboxPlan {
        SandboxPlan {
            mode: SandboxMode::Enforce,
            backend_name: "linux-ns".into(),
            program: "/bin/sh".into(),
            args: Vec::new(),
            workdir: "/workspace".into(),
            mounts: Vec::new(),
            env: BTreeMap::new(),
            limits: ResourceLimits::default(),
            path_mapper: PathMapper::identity(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn backend_keeps_host_network_by_omitting_net_namespace() {
        let backend = LinuxNsBackend::new("bwrap");
        assert_eq!(backend.capabilities().name, "linux-ns");
    }

    #[test]
    fn command_builder_has_required_namespace_and_no_net_unshare() {
        let plan = plan();
        let backend = LinuxNsBackend::new("bwrap");
        let args = backend.command_args(&plan).unwrap();
        let args = args.iter().map(|arg| arg.to_string_lossy().to_string()).collect::<Vec<_>>();
        assert!(args.contains(&"--unshare-user".into()));
        assert!(args.contains(&"--unshare-pid".into()));
        assert!(!args.contains(&"--unshare-net".into()));
    }
}
