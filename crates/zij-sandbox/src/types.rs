use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    #[default]
    Enforce,
    Off,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountAccess {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MountSource {
    HostBind { path: PathBuf },
    Tmpfs { max_size_bytes: Option<u64> },
    Proc,
    DevMinimal { include_shm: bool },
    EtcMinimal { extra_host_files: Vec<PathBuf> },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MountSpec {
    pub source: MountSource,
    pub target: PathBuf,
    pub access: MountAccess,
    #[serde(default)]
    pub optional: bool,
    pub origin: String,
}

impl MountSpec {
    pub fn host_bind(
        path: impl Into<PathBuf>,
        target: impl Into<PathBuf>,
        access: MountAccess,
        origin: impl Into<String>,
    ) -> Self {
        Self {
            source: MountSource::HostBind { path: path.into() },
            target: target.into(),
            access,
            optional: false,
            origin: origin.into(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TopicalGrant {
    pub name: String,
    pub host_path: PathBuf,
    #[serde(default)]
    pub guest_path: Option<PathBuf>,
    pub access: MountAccess,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EnvDirective {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub sandbox_only: bool,
    pub origin: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub memory_bytes: Option<u64>,
    pub process_count: Option<u32>,
    pub timeout: Option<Duration>,
    pub output_bytes: Option<usize>,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_bytes: None,
            process_count: None,
            timeout: Some(Duration::from_secs(60)),
            output_bytes: Some(16 * 1024 * 1024),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SandboxSpec {
    pub mode: SandboxMode,
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub workdir: PathBuf,
    #[serde(default)]
    pub env: Vec<EnvDirective>,
    #[serde(default)]
    pub workspace_roots: Vec<PathBuf>,
    /// Whether the shared workspace layer should expose the configured
    /// workspace to this process. Browser and other workspace-free workers
    /// explicitly disable this while retaining the common base composition.
    #[serde(default = "default_workspace_mount")]
    pub mount_workspace: bool,
    #[serde(default)]
    pub topical_grants: Vec<TopicalGrant>,
    #[serde(default)]
    pub layer_names: Vec<String>,
    #[serde(default)]
    pub limits: ResourceLimits,
}

impl SandboxSpec {
    pub fn new(program: impl Into<PathBuf>, workdir: impl Into<PathBuf>) -> Self {
        Self {
            mode: SandboxMode::Enforce,
            program: program.into(),
            args: Vec::new(),
            workdir: workdir.into(),
            env: Vec::new(),
            workspace_roots: Vec::new(),
            mount_workspace: true,
            topical_grants: Vec::new(),
            layer_names: Vec::new(),
            limits: ResourceLimits::default(),
        }
    }
}

fn default_workspace_mount() -> bool {
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PathMapper {
    pub host_root: Option<PathBuf>,
    pub guest_root: PathBuf,
    pub identity: bool,
}

impl PathMapper {
    pub fn identity() -> Self {
        Self { host_root: None, guest_root: PathBuf::from("/workspace"), identity: true }
    }
    pub fn workspace(host_root: impl Into<PathBuf>, guest_root: impl Into<PathBuf>) -> Self {
        Self { host_root: Some(host_root.into()), guest_root: guest_root.into(), identity: false }
    }
    pub fn to_guest(&self, host: &Path) -> Option<PathBuf> {
        if self.identity {
            return Some(host.to_path_buf());
        }
        let root = self.host_root.as_ref()?;
        let relative = host.strip_prefix(root).ok()?;
        Some(self.guest_root.join(relative))
    }
    pub fn to_host(&self, guest: &Path) -> Option<PathBuf> {
        if self.identity {
            return Some(guest.to_path_buf());
        }
        let relative = guest.strip_prefix(&self.guest_root).ok()?;
        Some(self.host_root.as_ref()?.join(relative))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SandboxPlan {
    pub mode: SandboxMode,
    pub backend_name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub mounts: Vec<MountSpec>,
    pub env: BTreeMap<String, String>,
    pub limits: ResourceLimits,
    pub path_mapper: PathMapper,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BackendCapabilities {
    pub name: String,
    pub synthetic_root: bool,
    pub pid_isolation: bool,
    pub resource_limits: bool,
    pub deficiency_note: Option<String>,
}

#[derive(Debug)]
pub enum SandboxError {
    Invalid(String),
    Conflict(String),
    BackendUnavailable(String),
    Spawn(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(v) => write!(f, "invalid sandbox plan: {v}"),
            Self::Conflict(v) => write!(f, "sandbox layer conflict: {v}"),
            Self::BackendUnavailable(v) => write!(f, "sandbox backend unavailable: {v}"),
            Self::Spawn(v) => write!(f, "sandbox spawn failed: {v}"),
        }
    }
}
impl std::error::Error for SandboxError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StdioConfig {
    Inherit,
    Capture,
}

impl StdioConfig {
    pub(crate) fn apply(self, command: &mut Command) {
        match self {
            Self::Inherit => {}
            Self::Capture => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
        }
    }
}

pub struct SandboxedChild {
    child: Child,
    started_at: std::time::Instant,
    timeout: Option<Duration>,
}
impl SandboxedChild {
    pub fn new(child: Child) -> Self {
        Self { child, started_at: std::time::Instant::now(), timeout: None }
    }
    pub fn with_timeout(child: Child, timeout: Option<Duration>) -> Self {
        Self { child, started_at: std::time::Instant::now(), timeout }
    }
    pub fn id(&self) -> u32 {
        self.child.id()
    }
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        if self.timeout_reached() {
            let _ = self.child.kill();
            let _ = self.child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "sandbox process exceeded its configured timeout",
            ));
        }
        self.child.try_wait()
    }
    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill()
    }
    pub fn into_inner(self) -> Child {
        self.child
    }
    fn timeout_reached(&self) -> bool {
        self.timeout.is_some_and(|timeout| self.started_at.elapsed() >= timeout)
    }
}

pub trait SandboxBackend: Send + Sync {
    fn capabilities(&self) -> BackendCapabilities;
    fn validate(&self, plan: &SandboxPlan) -> Result<(), SandboxError>;
    fn spawn(&self, plan: &SandboxPlan, stdio: StdioConfig)
    -> Result<SandboxedChild, SandboxError>;
}

#[derive(Default)]
pub struct BackendRegistry {
    backends: BTreeMap<String, Arc<dyn SandboxBackend>>,
}
impl BackendRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&mut self, name: impl Into<String>, backend: Arc<dyn SandboxBackend>) {
        self.backends.insert(name.into(), backend);
    }
    pub fn get(&self, name: &str) -> Option<Arc<dyn SandboxBackend>> {
        self.backends.get(name).cloned()
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.backends.keys().map(String::as_str)
    }
    pub fn with_noop() -> Self {
        let mut registry = Self::new();
        registry.register("noop", Arc::new(crate::NoopBackend));
        registry
    }
}

pub(crate) fn normalize_guest_path(path: &Path) -> Result<PathBuf, SandboxError> {
    // Guest paths always use POSIX spelling even when the host is Windows.
    if !path.is_absolute() && !path.to_string_lossy().starts_with('/') {
        return Err(SandboxError::Invalid(format!(
            "guest path must be absolute: {}",
            path.display()
        )));
    }
    let mut normalized = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Prefix(_) => {
                return Err(SandboxError::Invalid(format!(
                    "guest path has a host prefix: {}",
                    path.display()
                )));
            }
        }
    }
    Ok(normalized)
}
