//! The built-in tools.
//!
//! Each module is one tool. They implement Neurust's [`Tool`] trait, and the
//! runtime registers them with its tool registry.
//!
//! The protocol itself, the trait, the context a tool runs in, and the helpers
//! every path-taking tool shares, lives in Neurust and is re-exported here so a
//! tool file reads as one thing.
//!
//! [`Tool`]: neurust_core::tool::Tool

pub mod browser;
pub mod context_bundle;
pub mod edit;
pub mod formatter;
pub mod glob;
pub mod grep;
pub mod lsp;
pub mod patch;
pub mod question;
pub mod read;
pub mod sandbox;
pub mod shell;
pub mod skill;
pub mod task;
pub mod todo;
pub mod webfetch;
pub mod websearch;
#[cfg(unix)]
pub(crate) mod workspace_fs;
#[cfg(windows)]
#[path = "workspace_fs_windows.rs"]
pub(crate) mod workspace_fs;
mod workspace_walk;
pub mod write;

/// Creates the descriptor-backed, read-only workspace capability used when
/// loading project instructions into a session prompt.
#[cfg(any(unix, windows))]
pub fn open_read_only_workspace_fs(
    root: &std::path::Path,
) -> std::io::Result<std::sync::Arc<dyn neurust_core::tool::WorkspaceFs>> {
    workspace_fs::open_read_only_workspace_fs(root)
}

/// Creates a workspace filesystem capability rooted at the host-supplied path.
/// The host's operating-system sandbox must enforce confinement to that root;
/// this capability additionally enforces tool-level workspace rights.
#[cfg(windows)]
pub fn open_workspace_fs(
    root: &std::path::Path,
    workspace_origin: &std::path::Path,
    access: neurust_core::tool::worker::WorkspaceAccess,
    target: Option<neurust_core::tool::WorkspacePath>,
    sensitive_read_paths: Vec<neurust_core::tool::WorkspacePath>,
    external_roots: Vec<neurust_core::tool::worker::ExternalWorkspaceRoot>,
    allow_hardlink_writes: bool,
) -> std::io::Result<std::sync::Arc<dyn neurust_core::tool::WorkspaceFs>> {
    workspace_fs::open_workspace_fs(
        root,
        workspace_origin,
        access,
        target,
        sensitive_read_paths,
        external_roots,
        allow_hardlink_writes,
    )
}

/// A separately admitted filesystem root supplied as an already-opened
/// descriptor. The descriptor must refer to the exact file or directory named
/// by `root`; its OS rights must be no broader than the worker's admitted access.
#[cfg(unix)]
pub struct OpenedWorkspaceRoot {
    pub descriptor: std::fs::File,
    pub root: neurust_core::tool::worker::ExternalWorkspaceRoot,
}

/// Filesystem rights and policy installed in a worker's workspace capability.
#[cfg(unix)]
pub struct WorkspaceFsGrant {
    pub access: neurust_core::tool::worker::WorkspaceAccess,
    pub target: Option<neurust_core::tool::WorkspacePath>,
    pub sensitive_read_paths: Vec<neurust_core::tool::WorkspacePath>,
    pub external_roots: Vec<OpenedWorkspaceRoot>,
    pub allow_hardlink_writes: bool,
}

/// Builds a workspace filesystem capability from a directory descriptor that
/// a trusted sandbox launcher opened before restricting the worker.
///
/// The descriptor is the authority for filesystem operations; `visible_root`
/// and `workspace_origin` are used only to interpret absolute symlinks and
/// diagnostics. Symlinks outside the workspace remain denied unless a matching
/// opened root is supplied to [`workspace_fs_from_open_roots`]. A `None` access
/// level must be represented by omitting the filesystem capability entirely.
#[cfg(unix)]
pub fn workspace_fs_from_open_root(
    root: std::fs::File,
    visible_root: &std::path::Path,
    workspace_origin: &std::path::Path,
    access: neurust_core::tool::worker::WorkspaceAccess,
    target: Option<neurust_core::tool::WorkspacePath>,
    sensitive_read_paths: Vec<neurust_core::tool::WorkspacePath>,
) -> std::io::Result<std::sync::Arc<dyn neurust_core::tool::WorkspaceFs>> {
    workspace_fs_from_open_roots(
        root,
        visible_root,
        workspace_origin,
        access,
        target,
        sensitive_read_paths,
        Vec::new(),
    )
}

/// Builds a workspace filesystem capability from a workspace descriptor and
/// separately opened roots. Each root keeps its own origin, alias and file or
/// directory scope. Exact-file roots allow in-place writes but not rename or
/// unlink; directory roots allow access only below their admitted alias.
#[cfg(unix)]
pub fn workspace_fs_from_open_roots(
    root: std::fs::File,
    visible_root: &std::path::Path,
    workspace_origin: &std::path::Path,
    access: neurust_core::tool::worker::WorkspaceAccess,
    target: Option<neurust_core::tool::WorkspacePath>,
    sensitive_read_paths: Vec<neurust_core::tool::WorkspacePath>,
    external_roots: Vec<OpenedWorkspaceRoot>,
) -> std::io::Result<std::sync::Arc<dyn neurust_core::tool::WorkspaceFs>> {
    workspace_fs_from_open_roots_with_policy(
        root,
        visible_root,
        workspace_origin,
        WorkspaceFsGrant {
            access,
            target,
            sensitive_read_paths,
            external_roots,
            allow_hardlink_writes: false,
        },
    )
}

/// Builds a descriptor-backed workspace capability with an explicit
/// hard-link write decision. The default constructor denies in-place writes to
/// multiply linked exact-file roots.
#[cfg(unix)]
pub fn workspace_fs_from_open_roots_with_policy(
    root: std::fs::File,
    visible_root: &std::path::Path,
    workspace_origin: &std::path::Path,
    grant: WorkspaceFsGrant,
) -> std::io::Result<std::sync::Arc<dyn neurust_core::tool::WorkspaceFs>> {
    let WorkspaceFsGrant {
        access,
        target,
        sensitive_read_paths,
        external_roots,
        allow_hardlink_writes,
    } = grant;
    let rights = match (access, target) {
        (neurust_core::tool::worker::WorkspaceAccess::None, _) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "workspace access is disabled",
            ));
        }
        (neurust_core::tool::worker::WorkspaceAccess::ReadOnly, None) => {
            workspace_fs::Rights::ReadOnly
        }
        (neurust_core::tool::worker::WorkspaceAccess::ReadWrite, None) => {
            workspace_fs::Rights::ReadWrite
        }
        (neurust_core::tool::worker::WorkspaceAccess::TargetWrite, Some(target)) => {
            workspace_fs::Rights::TargetWrite(target)
        }
        (neurust_core::tool::worker::WorkspaceAccess::TargetWrite, None) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "target-write access requires a target path",
            ));
        }
        (_, Some(_)) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a target path is valid only for target-write access",
            ));
        }
    };

    workspace_fs::from_open_roots_policy(
        root,
        visible_root,
        workspace_origin,
        rights,
        sensitive_read_paths,
        external_roots,
        allow_hardlink_writes,
    )
}

pub use neurust_core::tool::{
    Attachment, AttachmentKind, CappedBuffer, ToolContext, ToolOutput, collect_capped,
    display_path, normalize, object_schema, ok, path_resource, required_param, resolve_path,
};

/// Zij's product-level tool contract. The Neurust SDK separates model-facing
/// behavior from host policy and execution; this trait lets Zij keep those
/// product-owned decisions next to each tool and translates them into an SDK
/// [`neurust_core::tool::ToolRegistration`] at the toolbox boundary.
pub trait ZijToolDefinition: Send + Sync + std::any::Any {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn schema(&self) -> serde_json::Value;
    fn execute<'a>(
        &'a self,
        ctx: &'a ToolContext,
        input: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'a, neurust_core::Result<ToolOutput>>;

    fn permission_action(&self) -> &'static str {
        self.name()
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn guidance(&self) -> &'static str {
        ""
    }
    fn permission_resources(&self, _ctx: &ToolContext, _input: &serde_json::Value) -> Vec<String> {
        Vec::new()
    }
    fn task_resources(&self, ctx: &ToolContext, input: &serde_json::Value) -> Vec<String> {
        self.permission_resources(ctx, input)
    }
    fn command_invocation(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> Option<neurust_core::permission::CommandInvocation> {
        None
    }
    fn network_access(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> neurust_core::tool::NetworkAccess {
        neurust_core::tool::NetworkAccess::None
    }
    fn egress_policy_scope(&self) -> neurust_core::tool::EgressPolicyScope {
        neurust_core::tool::EgressPolicyScope::Call
    }
    fn boundary_path(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> Option<std::path::PathBuf> {
        None
    }
    fn boundary_paths(
        &self,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        self.boundary_path(ctx, input).into_iter().collect()
    }
    fn workspace_write_paths(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn may_write_workspace(&self, _input: &serde_json::Value) -> bool {
        false
    }
    fn workspace_fs_access(
        &self,
        _input: &serde_json::Value,
    ) -> Option<neurust_core::tool::WorkspaceFsAccess> {
        None
    }
    fn workspace_read_paths(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn can_read_spilled_attachments(&self) -> bool {
        false
    }
    fn escalation_checks(
        &self,
        _ctx: &ToolContext,
        _input: &serde_json::Value,
    ) -> Vec<(String, Vec<String>)> {
        Vec::new()
    }

    fn worker_spec(&self) -> Option<neurust_core::tool::worker::WorkerSpec> {
        None
    }
    fn worker_input(
        &self,
        input: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        Ok(input.clone())
    }
    fn container_run_request(
        &self,
        _input: &serde_json::Value,
    ) -> Option<std::result::Result<neurust_core::tool::ContainerRunRequest, String>> {
        None
    }
    fn prepare_worker<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        _input: &'a serde_json::Value,
        _capabilities: &'a neurust_core::tool::ToolExecutionCapabilities,
    ) -> futures_util::future::BoxFuture<'a, neurust_core::Result<Option<ToolOutput>>> {
        Box::pin(async { Ok(None) })
    }
    fn runs_in_daemon(&self) -> bool {
        false
    }
    fn runs_in_daemon_for_input(&self, input: &serde_json::Value) -> bool {
        let _ = input;
        self.runs_in_daemon()
    }
    fn capabilities(&self) -> Vec<neurust_core::tool::ToolCapability> {
        Vec::new()
    }
}

struct ProductToolApi(std::sync::Arc<dyn ZijToolDefinition>);
impl neurust_core::tool::Tool for ProductToolApi {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn description(&self) -> &'static str {
        self.0.description()
    }
    fn schema(&self) -> serde_json::Value {
        self.0.schema()
    }
    fn execute<'a>(
        &'a self,
        ctx: &'a ToolContext,
        input: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'a, neurust_core::Result<ToolOutput>> {
        self.0.execute(ctx, input)
    }
}

pub fn registration(
    tool: std::sync::Arc<dyn ZijToolDefinition>,
) -> std::sync::Arc<neurust_core::tool::ToolRegistration> {
    use neurust_core::tool::ToolRegistration;
    let product_tool = tool;
    let sdk_tool: std::sync::Arc<dyn neurust_core::tool::Tool> =
        std::sync::Arc::new(ProductToolApi(product_tool.clone()));
    let mut registration = ToolRegistration::new(sdk_tool)
        .with_policy(std::sync::Arc::new(ProductPolicy(product_tool.clone())))
        .with_execution(std::sync::Arc::new(ProductExecution(product_tool.clone())));
    for capability in product_tool.capabilities() {
        registration = registration.with_capability(capability);
    }
    std::sync::Arc::new(registration)
}

struct ProductPolicy(std::sync::Arc<dyn ZijToolDefinition>);
impl neurust_core::tool::ToolPolicy for ProductPolicy {
    fn permission_action(&self, _tool: &dyn neurust_core::tool::Tool) -> &'static str {
        self.0.permission_action()
    }
    fn requires_permission(&self) -> bool {
        self.0.requires_permission()
    }
    fn guidance(&self) -> &'static str {
        self.0.guidance()
    }
    fn permission_resources(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<String> {
        self.0.permission_resources(ctx, input)
    }
    fn task_resources(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<String> {
        self.0.task_resources(ctx, input)
    }
    fn command_invocation(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Option<neurust_core::permission::CommandInvocation> {
        self.0.command_invocation(ctx, input)
    }
    fn network_access(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> neurust_core::tool::NetworkAccess {
        self.0.network_access(ctx, input)
    }
    fn egress_policy_scope(&self) -> neurust_core::tool::EgressPolicyScope {
        self.0.egress_policy_scope()
    }
    fn boundary_path(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Option<std::path::PathBuf> {
        self.0.boundary_path(ctx, input)
    }
    fn boundary_paths(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        self.0.boundary_paths(ctx, input)
    }
    fn workspace_write_paths(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        self.0.workspace_write_paths(ctx, input)
    }
    fn may_write_workspace(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        input: &serde_json::Value,
    ) -> bool {
        self.0.may_write_workspace(input)
    }
    fn workspace_fs_access(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        input: &serde_json::Value,
    ) -> Option<neurust_core::tool::WorkspaceFsAccess> {
        self.0.workspace_fs_access(input)
    }
    fn workspace_read_paths(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<std::path::PathBuf> {
        self.0.workspace_read_paths(ctx, input)
    }
    fn can_read_spilled_attachments(&self) -> bool {
        self.0.can_read_spilled_attachments()
    }
    fn escalation_checks(
        &self,
        _tool: &dyn neurust_core::tool::Tool,
        ctx: &ToolContext,
        input: &serde_json::Value,
    ) -> Vec<(String, Vec<String>)> {
        self.0.escalation_checks(ctx, input)
    }
}

struct ProductExecution(std::sync::Arc<dyn ZijToolDefinition>);
impl neurust_core::tool::ToolExecution for ProductExecution {
    fn worker_spec(&self) -> Option<neurust_core::tool::worker::WorkerSpec> {
        self.0.worker_spec()
    }
    fn worker_input(
        &self,
        input: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        self.0.worker_input(input)
    }
    fn container_run_request(
        &self,
        input: &serde_json::Value,
    ) -> Option<std::result::Result<neurust_core::tool::ContainerRunRequest, String>> {
        self.0.container_run_request(input)
    }
    fn prepare_worker<'a>(
        &'a self,
        _tool: &'a dyn neurust_core::tool::Tool,
        ctx: &'a ToolContext,
        input: &'a serde_json::Value,
        capabilities: &'a neurust_core::tool::ToolExecutionCapabilities,
    ) -> futures_util::future::BoxFuture<'a, neurust_core::Result<Option<ToolOutput>>> {
        self.0.prepare_worker(ctx, input, capabilities)
    }
    fn runs_in_daemon(&self) -> bool {
        self.0.runs_in_daemon()
    }
    fn runs_in_daemon_for_input(&self, input: &serde_json::Value) -> bool {
        self.0.runs_in_daemon_for_input(input)
    }
}

pub(crate) fn workspace_capability_path(
    ctx: &ToolContext,
    path: &std::path::Path,
    tool: &'static str,
) -> neurust_core::error::Result<neurust_core::tool::WorkspacePath> {
    let relative = path.strip_prefix(&ctx.workspace_root).map_err(|_| {
        neurust_core::error::Error::tool(
            tool,
            format!(
                "{}: path is outside the workspace capability",
                display_path(&ctx.workspace_root, path)
            ),
        )
    })?;
    neurust_core::tool::WorkspacePath::new(relative).map_err(|err| {
        neurust_core::error::Error::tool(
            tool,
            format!("{}: {err}", display_path(&ctx.workspace_root, path)),
        )
    })
}
