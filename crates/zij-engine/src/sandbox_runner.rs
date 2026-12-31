//! Thin daemon-side adapter over the composable sandbox plan API.
//!
//! This type owns backend selection and plan composition. Tool-specific code
//! supplies layers; it never reaches into platform launch details.

use std::sync::Arc;
use zij_sandbox::{
    BackendCapabilities, BackendRegistry, SandboxComposer, SandboxError, SandboxMode, SandboxPlan,
    SandboxSpec, SandboxedChild, StdioConfig,
};

pub struct SandboxRunner {
    registry: BackendRegistry,
    composer: SandboxComposer,
    backend_name: String,
}

impl SandboxRunner {
    pub fn new(
        mode: SandboxMode,
        backend: Option<&str>,
        composer: SandboxComposer,
    ) -> Result<Self, SandboxError> {
        let registry = default_registry();
        let backend_name =
            backend.map(str::to_owned).unwrap_or_else(|| default_backend_name(mode).to_owned());
        if registry.get(&backend_name).is_none() {
            return Err(SandboxError::BackendUnavailable(format!(
                "sandbox backend `{backend_name}` is not registered"
            )));
        }
        Ok(Self { registry, composer, backend_name })
    }

    pub fn plan(&self, spec: SandboxSpec) -> Result<SandboxPlan, SandboxError> {
        self.composer.resolve(spec, self.backend_name.clone())
    }

    /// Resolve a tool-specific plan by adding a declarative layer to the
    /// workspace's shared base composition. Built-in tools and extensions use
    /// this same path; the backend remains unaware of the tool identity.
    pub fn plan_with_layer(
        &self,
        spec: SandboxSpec,
        layer: impl zij_sandbox::SandboxLayer + 'static,
    ) -> Result<SandboxPlan, SandboxError> {
        self.composer.clone().with_layer(layer).resolve(spec, self.backend_name.clone())
    }

    pub fn capabilities(&self) -> Result<BackendCapabilities, SandboxError> {
        self.registry.get(&self.backend_name).map(|backend| backend.capabilities()).ok_or_else(
            || {
                SandboxError::BackendUnavailable(format!(
                    "sandbox backend `{}` is not registered",
                    self.backend_name
                ))
            },
        )
    }

    pub fn spawn(
        &self,
        spec: SandboxSpec,
        stdio: StdioConfig,
    ) -> Result<(SandboxPlan, SandboxedChild), SandboxError> {
        let plan = self.plan(spec)?;
        let backend = self.registry.get(&self.backend_name).ok_or_else(|| {
            SandboxError::BackendUnavailable(format!(
                "sandbox backend `{}` is not registered",
                self.backend_name
            ))
        })?;
        backend.validate(&plan)?;
        let child = backend.spawn(&plan, stdio)?;
        Ok((plan, child))
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }
}

fn default_backend_name(mode: SandboxMode) -> &'static str {
    if mode == SandboxMode::Off {
        return "noop";
    }
    #[cfg(target_os = "linux")]
    {
        "linux-ns"
    }
    #[cfg(not(target_os = "linux"))]
    {
        "noop"
    }
}

fn default_registry() -> BackendRegistry {
    #[cfg(target_os = "linux")]
    {
        return zij_sandbox_linux::default_registry();
    }
    #[cfg(target_os = "windows")]
    {
        let mut registry = BackendRegistry::with_noop();
        registry.register("noop", Arc::new(zij_sandbox_windows::WindowsNoopBackend));
        return registry;
    }
    #[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
    {
        let mut registry = BackendRegistry::with_noop();
        registry.register("noop", Arc::new(zij_sandbox_bsd::BsdNoopBackend));
        return registry;
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "freebsd",
        target_os = "openbsd"
    )))]
    {
        BackendRegistry::with_noop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zij_sandbox::{SandboxSpec, ScratchLayer};
    #[test]
    fn off_mode_selects_noop_and_resolves_a_plan() {
        let runner = SandboxRunner::new(
            SandboxMode::Off,
            None,
            SandboxComposer::new().with_layer(ScratchLayer::default()),
        )
        .unwrap();
        let plan = runner
            .plan(SandboxSpec {
                mode: SandboxMode::Off,
                ..SandboxSpec::new(
                    if cfg!(windows) { "C:\\Windows\\System32\\cmd.exe" } else { "/bin/sh" },
                    std::env::current_dir().unwrap(),
                )
            })
            .unwrap();
        assert_eq!(runner.backend_name(), "noop");
        assert_eq!(plan.backend_name, "noop");
    }
}
