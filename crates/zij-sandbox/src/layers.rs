use crate::{
    EnvDirective, MountAccess, MountSource, MountSpec, PathMapper, ResourceLimits, SandboxError,
    SandboxMode, SandboxPlan, SandboxSpec, TopicalGrant, normalize_guest_path,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct ComposeContext {
    pub spec: SandboxSpec,
}

pub trait SandboxLayer: Send + Sync {
    fn name(&self) -> &str;
    fn stage(&self) -> LayerStage;
    fn apply(
        &self,
        ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError>;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
#[repr(u8)]
pub enum LayerStage {
    BaseOs = 10,
    Toolchain = 20,
    Workspace = 30,
    Scratch = 40,
    TopicalGrant = 50,
    #[default]
    Extension = 60,
    Tool = 70,
    PolicyCeiling = 90,
}

pub struct SandboxPlanBuilder {
    spec: SandboxSpec,
    mounts: Vec<MountSpec>,
    env: BTreeMap<String, (String, bool, String)>,
    warnings: Vec<String>,
    limits: ResourceLimits,
    path_mapper: Option<PathMapper>,
}
impl SandboxPlanBuilder {
    pub fn new(spec: SandboxSpec) -> Self {
        let limits = spec.limits;
        Self {
            spec,
            mounts: Vec::new(),
            env: BTreeMap::new(),
            warnings: Vec::new(),
            limits,
            path_mapper: None,
        }
    }
    pub fn add_mount(&mut self, mut mount: MountSpec) -> Result<(), SandboxError> {
        mount.target = normalize_guest_path(&mount.target)?;
        if let Some(existing) = self.mounts.iter_mut().find(|item| item.target == mount.target) {
            if existing.source == mount.source && existing.access == mount.access {
                return Ok(());
            }
            match (existing.access, mount.access) {
                (MountAccess::ReadWrite, MountAccess::ReadOnly) => {
                    self.warnings.push(format!(
                        "{} narrowed {} to read-only",
                        mount.origin,
                        existing.target.display()
                    ));
                    *existing = mount;
                }
                (MountAccess::ReadOnly, MountAccess::ReadWrite) => {
                    self.warnings.push(format!(
                        "{} cannot widen read-only mount {}",
                        mount.origin,
                        existing.target.display()
                    ));
                }
                _ => {
                    return Err(SandboxError::Conflict(format!(
                        "conflicting mounts at {} from {} and {}",
                        existing.target.display(),
                        existing.origin,
                        mount.origin
                    )));
                }
            }
        } else {
            self.mounts.push(mount);
        }
        Ok(())
    }
    pub fn add_env(&mut self, directive: EnvDirective) {
        self.env.insert(
            directive.key.clone(),
            (directive.value, directive.sandbox_only, directive.origin),
        );
    }
    pub fn warning(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
    pub fn set_limits(&mut self, limits: ResourceLimits) {
        self.limits = limits;
    }
    pub fn set_path_mapper(&mut self, mapper: PathMapper) {
        self.path_mapper = Some(mapper);
    }
    fn finish(self, backend_name: String) -> SandboxPlan {
        let env = self
            .env
            .into_iter()
            .filter(|(_, (_, sandbox_only, _))| {
                self.spec.mode == SandboxMode::Enforce || !*sandbox_only
            })
            .map(|(key, (value, _, _))| (key, value))
            .collect();
        SandboxPlan {
            mode: self.spec.mode,
            backend_name,
            program: self.spec.program,
            args: self.spec.args,
            workdir: self.spec.workdir,
            mounts: self.mounts,
            env,
            limits: self.limits,
            path_mapper: self.path_mapper.unwrap_or_else(PathMapper::identity),
            warnings: self.warnings,
        }
    }
}

#[derive(Clone)]
pub struct SandboxComposer {
    layers: Vec<Arc<dyn SandboxLayer>>,
}
impl Default for SandboxComposer {
    fn default() -> Self {
        Self::new()
    }
}
impl SandboxComposer {
    pub fn new() -> Self {
        Self { layers: Vec::new() }
    }
    #[must_use]
    pub fn with_layer(mut self, layer: impl SandboxLayer + 'static) -> Self {
        self.layers.push(Arc::new(layer));
        self
    }
    pub fn push_layer(&mut self, layer: impl SandboxLayer + 'static) {
        self.layers.push(Arc::new(layer));
    }

    pub fn push_shared_layer(&mut self, layer: Arc<dyn SandboxLayer>) {
        self.layers.push(layer);
    }
    pub fn resolve(
        &self,
        spec: SandboxSpec,
        backend_name: impl Into<String>,
    ) -> Result<SandboxPlan, SandboxError> {
        let mut layers = self.layers.clone();
        layers.sort_by_key(|layer| layer.stage());
        let ctx = ComposeContext { spec: spec.clone() };
        let mut builder = SandboxPlanBuilder::new(spec);
        for layer in layers {
            layer.apply(&ctx, &mut builder)?;
        }
        Ok(builder.finish(backend_name.into()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct BaseOsLayer {
    pub include_shm: bool,
}
impl SandboxLayer for BaseOsLayer {
    fn name(&self) -> &str {
        "base_os"
    }
    fn stage(&self) -> LayerStage {
        LayerStage::BaseOs
    }
    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        for path in ["/usr", "/bin", "/sbin", "/lib", "/lib64"] {
            builder.add_mount(MountSpec {
                source: MountSource::HostBind { path: PathBuf::from(path) },
                target: PathBuf::from(path),
                access: MountAccess::ReadOnly,
                optional: true,
                origin: self.name().into(),
            })?;
        }
        builder.add_mount(MountSpec {
            source: MountSource::EtcMinimal { extra_host_files: Vec::new() },
            target: PathBuf::from("/etc"),
            access: MountAccess::ReadOnly,
            optional: false,
            origin: self.name().into(),
        })?;
        builder.add_mount(MountSpec {
            source: MountSource::DevMinimal { include_shm: self.include_shm },
            target: PathBuf::from("/dev"),
            access: MountAccess::ReadWrite,
            optional: false,
            origin: self.name().into(),
        })?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WorkspaceLayer {
    pub roots: Vec<PathBuf>,
    pub access: MountAccess,
}
impl WorkspaceLayer {
    pub fn new(root: impl Into<PathBuf>, access: MountAccess) -> Self {
        Self { roots: vec![root.into()], access }
    }
}
impl SandboxLayer for WorkspaceLayer {
    fn name(&self) -> &str {
        "workspace"
    }
    fn stage(&self) -> LayerStage {
        LayerStage::Workspace
    }
    fn apply(
        &self,
        ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        if !ctx.spec.mount_workspace {
            return Ok(());
        }
        if self.roots.is_empty() {
            return Err(SandboxError::Invalid("workspace layer requires at least one root".into()));
        }
        for (index, root) in self.roots.iter().enumerate() {
            let guest = if self.roots.len() == 1 {
                PathBuf::from("/workspace")
            } else {
                PathBuf::from("/workspace").join(slug(root, index))
            };
            builder.add_mount(MountSpec::host_bind(
                root.clone(),
                guest.clone(),
                self.access,
                self.name(),
            ))?;
            if index == 0 {
                builder.set_path_mapper(PathMapper::workspace(root.clone(), guest));
            }
        }
        Ok(())
    }
}
fn slug(path: &Path, index: usize) -> String {
    let raw = path.file_name().and_then(|v| v.to_str()).unwrap_or("root");
    let clean = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect::<String>();
    format!("{clean}-{index}")
}

#[derive(Clone, Debug, Default)]
pub struct ScratchLayer {
    pub tmpfs_size: Option<u64>,
}
impl SandboxLayer for ScratchLayer {
    fn name(&self) -> &str {
        "scratch"
    }
    fn stage(&self) -> LayerStage {
        LayerStage::Scratch
    }
    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        for target in ["/tmp", "/var/tmp"] {
            builder.add_mount(MountSpec {
                source: MountSource::Tmpfs { max_size_bytes: self.tmpfs_size },
                target: PathBuf::from(target),
                access: MountAccess::ReadWrite,
                optional: false,
                origin: self.name().into(),
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ToolchainLayer {
    pub profile: String,
    pub paths: Vec<PathBuf>,
}

/// Browser-specific filesystem additions. Network policy remains owned by the
/// host OS; this layer only provides an ephemeral profile and shared-memory
/// mount plus optional read-only font/certificate roots.
#[derive(Clone, Debug, Default)]
pub struct BrowserLayer {
    pub profile_dir: Option<PathBuf>,
    pub font_dirs: Vec<PathBuf>,
    pub certificate_dirs: Vec<PathBuf>,
}

impl SandboxLayer for BrowserLayer {
    fn name(&self) -> &str {
        "browser"
    }

    fn stage(&self) -> LayerStage {
        LayerStage::Tool
    }

    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        builder.add_mount(MountSpec {
            source: MountSource::Tmpfs { max_size_bytes: Some(256 * 1024 * 1024) },
            target: PathBuf::from("/dev/shm"),
            access: MountAccess::ReadWrite,
            optional: false,
            origin: self.name().into(),
        })?;
        if let Some(profile_dir) = &self.profile_dir {
            builder.add_mount(MountSpec::host_bind(
                profile_dir,
                "/tmp/browser-profile",
                MountAccess::ReadWrite,
                self.name(),
            ))?;
        } else {
            builder.add_mount(MountSpec {
                source: MountSource::Tmpfs { max_size_bytes: Some(512 * 1024 * 1024) },
                target: PathBuf::from("/tmp/browser-profile"),
                access: MountAccess::ReadWrite,
                optional: false,
                origin: self.name().into(),
            })?;
        }
        for path in self.font_dirs.iter().chain(&self.certificate_dirs) {
            let target = path.clone();
            builder.add_mount(MountSpec {
                source: MountSource::HostBind { path: path.clone() },
                target,
                access: MountAccess::ReadOnly,
                optional: true,
                origin: self.name().into(),
            })?;
        }
        Ok(())
    }
}
impl ToolchainLayer {
    pub fn profile(profile: impl Into<String>) -> Self {
        Self { profile: profile.into(), paths: Vec::new() }
    }
}
impl SandboxLayer for ToolchainLayer {
    fn name(&self) -> &str {
        &self.profile
    }
    fn stage(&self) -> LayerStage {
        LayerStage::Toolchain
    }
    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        let mut paths = self.paths.clone();
        if paths.is_empty() {
            paths = match self.profile.as_str() {
                "rust" => vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")],
                "node" | "python" | "go" | "c" | "git" => {
                    vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")]
                }
                "nix" => vec![PathBuf::from("/nix/store")],
                _ => Vec::new(),
            };
        }
        for path in paths {
            builder.add_mount(MountSpec {
                source: MountSource::HostBind { path: path.clone() },
                target: path,
                access: MountAccess::ReadOnly,
                optional: true,
                origin: self.name().into(),
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct TopicalGrantLayer {
    pub grants: Vec<TopicalGrant>,
}
impl SandboxLayer for TopicalGrantLayer {
    fn name(&self) -> &str {
        "topical_grants"
    }
    fn stage(&self) -> LayerStage {
        LayerStage::TopicalGrant
    }
    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        for grant in &self.grants {
            let guest = grant
                .guest_path
                .clone()
                .unwrap_or_else(|| PathBuf::from("/grants").join(&grant.name));
            builder.add_mount(MountSpec::host_bind(
                grant.host_path.clone(),
                guest,
                grant.access,
                self.name(),
            ))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct DeclarativeLayer {
    pub id: String,
    pub stage: LayerStage,
    pub mounts: Vec<MountSpec>,
    pub env: Vec<EnvDirective>,
}
impl SandboxLayer for DeclarativeLayer {
    fn name(&self) -> &str {
        &self.id
    }
    fn stage(&self) -> LayerStage {
        self.stage
    }
    fn apply(
        &self,
        _ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        for mount in &self.mounts {
            builder.add_mount(mount.clone())?;
        }
        for env in &self.env {
            builder.add_env(env.clone());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct PolicyCeilingLayer {
    pub max_memory_bytes: Option<u64>,
    pub max_process_count: Option<u32>,
    pub require_enforce: bool,
}
impl SandboxLayer for PolicyCeilingLayer {
    fn name(&self) -> &str {
        "policy_ceiling"
    }
    fn stage(&self) -> LayerStage {
        LayerStage::PolicyCeiling
    }
    fn apply(
        &self,
        ctx: &ComposeContext,
        builder: &mut SandboxPlanBuilder,
    ) -> Result<(), SandboxError> {
        if self.require_enforce && ctx.spec.mode == SandboxMode::Off {
            return Err(SandboxError::Invalid(
                "administrator policy requires sandbox.mode = enforce".into(),
            ));
        }
        let mut limits = ctx.spec.limits;
        if let Some(max) = self.max_memory_bytes
            && limits.memory_bytes.is_some_and(|value| value > max)
        {
            limits.memory_bytes = Some(max);
            builder.warning(format!("memory limit capped at {max} bytes"));
        }
        if let Some(max) = self.max_process_count
            && limits.process_count.is_some_and(|value| value > max)
        {
            limits.process_count = Some(max);
            builder.warning(format!("process limit capped at {max}"));
        }
        builder.set_limits(limits);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn layers_are_ordered_and_map_workspace() {
        let root = PathBuf::from("/tmp/project");
        let spec = SandboxSpec::new("/bin/sh", "/workspace");
        let plan = SandboxComposer::new()
            .with_layer(BaseOsLayer::default())
            .with_layer(WorkspaceLayer::new(root.clone(), MountAccess::ReadWrite))
            .with_layer(ScratchLayer::default())
            .resolve(spec, "noop")
            .unwrap();
        assert!(plan.mounts.iter().any(|m| m.target == std::path::Path::new("/workspace")));
        assert_eq!(
            plan.path_mapper.to_guest(&root.join("src/main.rs")),
            Some(PathBuf::from("/workspace/src/main.rs"))
        );
    }

    #[test]
    fn workspace_layer_can_be_disabled_for_workspace_free_workers() {
        let plan = SandboxComposer::new()
            .with_layer(WorkspaceLayer::new("/tmp/project", MountAccess::ReadWrite))
            .with_layer(BrowserLayer::default())
            .resolve(
                SandboxSpec { mount_workspace: false, ..SandboxSpec::new("/bin/sh", "/tmp") },
                "linux-ns",
            )
            .unwrap();
        assert!(!plan.mounts.iter().any(|mount| mount.target == Path::new("/workspace")));
        assert!(plan.mounts.iter().any(|mount| mount.target == Path::new("/dev/shm")));
    }
    #[test]
    fn conflicting_same_target_is_rejected() {
        let mut builder = SandboxPlanBuilder::new(SandboxSpec::new("/bin/sh", "/"));
        builder.add_mount(MountSpec::host_bind("/a", "/x", MountAccess::ReadOnly, "a")).unwrap();
        assert!(
            builder
                .add_mount(MountSpec::host_bind("/b", "/x", MountAccess::ReadWrite, "b"))
                .is_ok()
        );
        assert!(builder.warnings.iter().any(|w| w.contains("cannot widen")));
    }
    #[test]
    fn ceiling_rejects_off() {
        let spec = SandboxSpec { mode: SandboxMode::Off, ..SandboxSpec::new("/bin/sh", "/") };
        let result = SandboxComposer::new()
            .with_layer(PolicyCeilingLayer {
                max_memory_bytes: None,
                max_process_count: None,
                require_enforce: true,
            })
            .resolve(spec, "noop");
        assert!(result.is_err());
    }

    #[test]
    fn off_mode_filters_sandbox_only_environment_directives() {
        let mut layer = DeclarativeLayer {
            id: "tool".into(),
            stage: LayerStage::Tool,
            mounts: Vec::new(),
            env: vec![
                EnvDirective {
                    key: "HOST_OK".into(),
                    value: "yes".into(),
                    sandbox_only: false,
                    origin: "tool".into(),
                },
                EnvDirective {
                    key: "GUEST_ONLY".into(),
                    value: "yes".into(),
                    sandbox_only: true,
                    origin: "tool".into(),
                },
            ],
        };
        let plan = SandboxComposer::new()
            .with_layer(layer.clone())
            .resolve(
                SandboxSpec { mode: SandboxMode::Off, ..SandboxSpec::new("/bin/sh", "/") },
                "noop",
            )
            .unwrap();
        assert_eq!(plan.env.get("HOST_OK"), Some(&"yes".to_owned()));
        assert!(!plan.env.contains_key("GUEST_ONLY"));
        layer.stage = LayerStage::Tool;
        let plan = SandboxComposer::new()
            .with_layer(layer)
            .resolve(SandboxSpec::new("/bin/sh", "/"), "linux-ns")
            .unwrap();
        assert!(plan.env.contains_key("GUEST_ONLY"));
    }

    #[test]
    fn browser_layer_adds_ephemeral_profile_and_shared_memory() {
        let plan = SandboxComposer::new()
            .with_layer(BaseOsLayer::default())
            .with_layer(BrowserLayer::default())
            .resolve(SandboxSpec::new("/bin/sh", "/"), "linux-ns")
            .unwrap();
        assert!(plan.mounts.iter().any(|mount| mount.target == Path::new("/dev/shm")));
        assert!(plan.mounts.iter().any(|mount| mount.target == Path::new("/tmp/browser-profile")));
    }

    #[test]
    fn topical_grants_and_limits_are_composed_without_widening_policy() {
        let grant = TopicalGrant {
            name: "sdk".into(),
            host_path: PathBuf::from("/opt/sdk"),
            guest_path: Some(PathBuf::from("/grants/sdk")),
            access: MountAccess::ReadOnly,
        };
        let spec = SandboxSpec {
            limits: ResourceLimits {
                memory_bytes: Some(1024 * 1024 * 1024),
                process_count: Some(128),
                ..Default::default()
            },
            topical_grants: vec![grant.clone()],
            ..SandboxSpec::new("/bin/sh", "/workspace")
        };
        let plan = SandboxComposer::new()
            .with_layer(WorkspaceLayer::new("/work", MountAccess::ReadWrite))
            .with_layer(TopicalGrantLayer { grants: vec![grant] })
            .with_layer(PolicyCeilingLayer {
                max_memory_bytes: Some(512 * 1024 * 1024),
                max_process_count: Some(32),
                require_enforce: false,
            })
            .resolve(spec, "linux-ns")
            .unwrap();
        assert_eq!(plan.limits.memory_bytes, Some(512 * 1024 * 1024));
        assert_eq!(plan.limits.process_count, Some(32));
        assert!(plan.warnings.iter().any(|warning| warning.contains("memory limit capped")));
        assert!(plan.mounts.iter().any(|mount| {
            mount.target == Path::new("/grants/sdk") && mount.access == MountAccess::ReadOnly
        }));
    }

    #[test]
    fn path_mapper_rejects_paths_outside_the_workspace_root() {
        let mapper = PathMapper::workspace("/work", "/workspace");
        assert_eq!(
            mapper.to_guest(Path::new("/work/src/lib.rs")),
            Some(PathBuf::from("/workspace/src/lib.rs"))
        );
        assert_eq!(mapper.to_guest(Path::new("/other/file")), None);
        assert_eq!(
            mapper.to_host(Path::new("/workspace/src/lib.rs")),
            Some(PathBuf::from("/work/src/lib.rs"))
        );
        assert_eq!(mapper.to_host(Path::new("/tmp/file")), None);
    }
}
