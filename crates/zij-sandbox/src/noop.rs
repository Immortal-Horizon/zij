use crate::{
    BackendCapabilities, SandboxBackend, SandboxError, SandboxMode, SandboxPlan, SandboxedChild,
    StdioConfig,
};
use std::process::Command;

#[derive(Clone, Copy, Debug, Default)]
pub struct NoopBackend;

impl SandboxBackend for NoopBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities { name: "noop".into(), synthetic_root: false, pid_isolation: false, resource_limits: false, deficiency_note: Some("sandbox filesystem isolation is inactive; processes run with host filesystem access".into()) }
    }
    fn validate(&self, plan: &SandboxPlan) -> Result<(), SandboxError> {
        if plan.mode == SandboxMode::Enforce {
            return Err(SandboxError::BackendUnavailable("noop backend cannot satisfy sandbox.mode = enforce; set sandbox.mode = off explicitly".into()));
        }
        if !plan.program.is_absolute() {
            return Err(SandboxError::Invalid("noop program must be an absolute host path".into()));
        }
        Ok(())
    }
    fn spawn(
        &self,
        plan: &SandboxPlan,
        stdio: StdioConfig,
    ) -> Result<SandboxedChild, SandboxError> {
        self.validate(plan)?;
        let mut command = Command::new(&plan.program);
        command.args(&plan.args).current_dir(&plan.workdir).envs(&plan.env);
        stdio.apply(&mut command);
        command
            .spawn()
            .map(|child| SandboxedChild::with_timeout(child, plan.limits.timeout))
            .map_err(|error| SandboxError::Spawn(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PathMapper, ResourceLimits, SandboxPlan};
    use std::collections::BTreeMap;
    #[test]
    fn noop_filters_sandbox_only_by_composer_contract() {
        let plan = SandboxPlan {
            mode: SandboxMode::Off,
            backend_name: "noop".into(),
            program: if cfg!(windows) {
                "C:\\Windows\\System32\\cmd.exe".into()
            } else {
                "/bin/sh".into()
            },
            args: vec![],
            workdir: std::env::current_dir().unwrap(),
            mounts: vec![],
            env: BTreeMap::from([(String::from("ZIJ_TEST"), String::from("ok"))]),
            limits: ResourceLimits::default(),
            path_mapper: PathMapper::identity(),
            warnings: vec![],
        };
        assert!(NoopBackend.validate(&plan).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn noop_enforces_process_timeout() {
        let plan = SandboxPlan {
            mode: SandboxMode::Off,
            backend_name: "noop".into(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 1".into()],
            workdir: std::env::current_dir().unwrap(),
            mounts: vec![],
            env: BTreeMap::new(),
            limits: ResourceLimits {
                timeout: Some(std::time::Duration::from_millis(20)),
                ..Default::default()
            },
            path_mapper: PathMapper::identity(),
            warnings: vec![],
        };
        let mut child = NoopBackend.spawn(&plan, StdioConfig::Inherit).unwrap();
        let error = child.wait().expect_err("timeout should terminate the process");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }
}
