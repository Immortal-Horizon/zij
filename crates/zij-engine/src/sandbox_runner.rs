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
    default_limits: zij_sandbox::ResourceLimits,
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
        Ok(Self {
            registry,
            composer,
            backend_name,
            default_limits: zij_sandbox::ResourceLimits::default(),
        })
    }

    #[must_use]
    pub fn with_default_limits(mut self, limits: zij_sandbox::ResourceLimits) -> Self {
        self.default_limits = limits;
        self
    }

    pub fn plan(&self, spec: SandboxSpec) -> Result<SandboxPlan, SandboxError> {
        let backend_name = self.selected_backend_name(spec.mode);
        self.composer.resolve(self.apply_defaults(spec), backend_name)
    }

    /// Resolve a tool-specific plan by adding a declarative layer to the
    /// workspace's shared base composition. Built-in tools and extensions use
    /// this same path; the backend remains unaware of the tool identity.
    pub fn plan_with_layer(
        &self,
        spec: SandboxSpec,
        layer: impl zij_sandbox::SandboxLayer + 'static,
    ) -> Result<SandboxPlan, SandboxError> {
        let backend_name = self.selected_backend_name(spec.mode);
        self.composer.clone().with_layer(layer).resolve(self.apply_defaults(spec), backend_name)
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
        let backend = self.registry.get(&plan.backend_name).ok_or_else(|| {
            SandboxError::BackendUnavailable(format!(
                "sandbox backend `{}` is not registered",
                plan.backend_name
            ))
        })?;
        backend.validate(&plan)?;
        let child = backend.spawn(&plan, stdio)?;
        Ok((plan, child))
    }

    /// Resolve and spawn a process with one tool-specific layer. This is the
    /// common entry point for workers whose filesystem profile differs from
    /// the session's ordinary workspace profile (for example, the browser).
    pub fn spawn_with_layer(
        &self,
        spec: SandboxSpec,
        layer: impl zij_sandbox::SandboxLayer + 'static,
        stdio: StdioConfig,
    ) -> Result<(SandboxPlan, SandboxedChild), SandboxError> {
        let plan = self.plan_with_layer(spec, layer)?;
        let backend = self.registry.get(&plan.backend_name).ok_or_else(|| {
            SandboxError::BackendUnavailable(format!(
                "sandbox backend `{}` is not registered",
                plan.backend_name
            ))
        })?;
        backend.validate(&plan)?;
        let child = backend.spawn(&plan, stdio)?;
        Ok((plan, child))
    }

    pub fn spawn_with_layers(
        &self,
        spec: SandboxSpec,
        layers: Vec<Box<dyn zij_sandbox::SandboxLayer>>,
        stdio: StdioConfig,
    ) -> Result<(SandboxPlan, SandboxedChild), SandboxError> {
        let mut composer = self.composer.clone();
        for layer in layers {
            composer.push_shared_layer(Arc::from(layer));
        }
        let backend_name = self.selected_backend_name(spec.mode);
        let plan = composer.resolve(self.apply_defaults(spec), backend_name.clone())?;
        let backend = self.registry.get(&backend_name).ok_or_else(|| {
            SandboxError::BackendUnavailable(format!(
                "sandbox backend `{}` is not registered",
                backend_name
            ))
        })?;
        backend.validate(&plan)?;
        let child = backend.spawn(&plan, stdio)?;
        Ok((plan, child))
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    fn apply_defaults(&self, mut spec: SandboxSpec) -> SandboxSpec {
        if spec.limits.memory_bytes.is_none() {
            spec.limits.memory_bytes = self.default_limits.memory_bytes;
        }
        if spec.limits.process_count.is_none() {
            spec.limits.process_count = self.default_limits.process_count;
        }
        if spec.limits.timeout == zij_sandbox::ResourceLimits::default().timeout {
            spec.limits.timeout = self.default_limits.timeout;
        }
        if spec.limits.output_bytes == zij_sandbox::ResourceLimits::default().output_bytes {
            spec.limits.output_bytes = self.default_limits.output_bytes;
        }
        spec
    }

    fn selected_backend_name(&self, mode: SandboxMode) -> String {
        if mode == SandboxMode::Off { "noop".to_owned() } else { self.backend_name.clone() }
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
        zij_sandbox_linux::default_registry()
    }
    #[cfg(target_os = "windows")]
    {
        let mut registry = BackendRegistry::with_noop();
        registry.register("noop", Arc::new(zij_sandbox_windows::WindowsNoopBackend));
        registry
    }
    #[cfg(any(target_os = "freebsd", target_os = "openbsd"))]
    {
        let mut registry = BackendRegistry::with_noop();
        registry.register("noop", Arc::new(zij_sandbox_bsd::BsdNoopBackend));
        registry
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

    #[test]
    fn configured_limits_fill_missing_plan_values_without_overriding_explicit_values() {
        let runner = SandboxRunner::new(SandboxMode::Off, None, SandboxComposer::new())
            .unwrap()
            .with_default_limits(zij_sandbox::ResourceLimits {
                memory_bytes: Some(64 * 1024 * 1024),
                process_count: Some(8),
                timeout: Some(std::time::Duration::from_secs(10)),
                output_bytes: Some(1024),
            });
        let plan = runner
            .plan(SandboxSpec { mode: SandboxMode::Off, ..SandboxSpec::new("/bin/sh", "/") })
            .unwrap();
        assert_eq!(plan.limits.memory_bytes, Some(64 * 1024 * 1024));
        assert_eq!(plan.limits.process_count, Some(8));
        assert_eq!(plan.limits.timeout, Some(std::time::Duration::from_secs(10)));
        let explicit = runner
            .plan(SandboxSpec {
                mode: SandboxMode::Off,
                limits: zij_sandbox::ResourceLimits {
                    memory_bytes: Some(128 * 1024 * 1024),
                    ..Default::default()
                },
                ..SandboxSpec::new("/bin/sh", "/")
            })
            .unwrap();
        assert_eq!(explicit.limits.memory_bytes, Some(128 * 1024 * 1024));
    }

    #[test]
    fn off_plan_uses_noop_even_when_runner_was_configured_for_enforce() {
        let runner =
            SandboxRunner::new(SandboxMode::Enforce, Some("noop"), SandboxComposer::new()).unwrap();
        let plan = runner
            .plan(SandboxSpec { mode: SandboxMode::Off, ..SandboxSpec::new("/bin/sh", "/") })
            .unwrap();
        assert_eq!(plan.backend_name, "noop");
    }
}
