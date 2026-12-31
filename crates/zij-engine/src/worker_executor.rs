//! Linux executor for the closed Neurust worker protocol.
//!
//! This module is the only path from an admitted tool call to a supervised
//! worker process. Unsupported hosts keep Neurust's fail-closed compatibility
//! executor.

use futures_util::future::BoxFuture;
use neurust_core::error::Error;
use neurust_core::sandbox::{SandboxAttestation, SandboxControl, SandboxRequirements};
use neurust_core::tool::worker::{
    CapabilityManifest, PROTOCOL_VERSION, WorkerOutcome, WorkerRequest, WorkspaceAccess,
};
use neurust_core::tool::{
    ToolContext, ToolExecutionCapabilities, ToolExecutor, ToolOutput, ToolRegistration,
};
use neurust_worker::{read_response, write_request};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use zij_sandbox::worker_sandbox::ToolExecutionRoute;
use zij_sandbox::worker_sandbox::execution_route;
use zij_sandbox::worker_sandbox::{WorkerLimits, WorkspaceGrant};

pub(crate) struct LinuxSandboxExecutor {
    lsp_workers: Arc<tokio::sync::Mutex<HashMap<String, PersistentLspWorker>>>,
    shell: Option<neurust_shell::Shell>,
    sandbox_runner: Option<Arc<crate::sandbox_runner::SandboxRunner>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) struct LspServerHealth {
    pub session_id: String,
    pub workspace: String,
    pub server: String,
    pub sessions: Vec<String>,
    pub state: String,
    pub requests: u64,
    pub failures: u64,
    pub capabilities: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

struct PersistentLspWorker {
    runner: Option<RunnerLspWorker>,
    health: LspServerHealth,
    sessions: std::collections::HashSet<String>,
}

struct RunnerChild {
    process: Option<std::process::Child>,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
}

impl RunnerChild {
    fn from_std(mut child: std::process::Child) -> Result<Self, String> {
        let stdin = child
            .stdin
            .take()
            .map(tokio::process::ChildStdin::from_std)
            .transpose()
            .map_err(|error| error.to_string())?;
        let stdout = child
            .stdout
            .take()
            .map(tokio::process::ChildStdout::from_std)
            .transpose()
            .map_err(|error| error.to_string())?;
        let stderr = child
            .stderr
            .take()
            .map(tokio::process::ChildStderr::from_std)
            .transpose()
            .map_err(|error| error.to_string())?;
        Ok(Self { process: Some(child), stdin, stdout, stderr })
    }

    async fn wait(&mut self) -> Result<std::process::ExitStatus, String> {
        let mut child =
            self.process.take().ok_or_else(|| "sandbox child was already reaped".to_owned())?;
        tokio::task::spawn_blocking(move || child.wait())
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
    }

    async fn kill(&mut self) -> Result<(), String> {
        if let Some(child) = self.process.as_mut() {
            child.kill().map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

struct RunnerLspWorker {
    child: RunnerChild,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    backend: String,
}

/// Zij Agent's Linux backend binds the generic SDK lease to the daemon-owned
/// permission snapshot and its attested Bubblewrap or Off worker profile.
struct FormatAfterWrite<'a> {
    tool: &'a ToolRegistration,
    context: &'a ToolContext,
    input: &'a Value,
    request: &'a WorkerRequest,
    config: neurust_core::config::FormatterConfig,
    output: ToolOutput,
    deadline: tokio::time::Instant,
}

fn require_checkpoint_hardlink_approval(
    workspace_root: &Path,
    approved_paths: &[String],
) -> Result<(), String> {
    let hardlinks = zij_sandbox::worker_sandbox::workspace_hardlinks(workspace_root)?
        .into_iter()
        .map(|path| {
            path.into_os_string().into_string().map_err(|_| {
                "workspace has a non-UTF-8 hard-linked path; remove it before writing".to_owned()
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !hardlinks.is_empty() && hardlinks.as_slice() != approved_paths {
        let paths = serde_json::to_string(&hardlinks)
            .map_err(|error| format!("cannot encode hard-link warning: {error}"))?;
        return Err(format!(
            "{}{paths}",
            zij_protocol::checkpoints::HARDLINK_OVERRIDE_REQUIRED_PREFIX
        ));
    }
    Ok(())
}

fn require_checkpoint_git_dir_approval(
    workspace_root: &Path,
    approved_git_dir: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    let external = crate::checkpoints::external_git_common_dir(workspace_root)?;
    match (external, approved_git_dir) {
        (Some(path), Some(approved)) if path.to_str() == Some(approved) => Ok(Some(path)),
        (Some(path), _) => {
            let Some(path) = path.to_str() else {
                return Err("external Git directory is not valid UTF-8 and cannot be approved".to_owned());
            };
            let payload = serde_json::to_string(path)
                .map_err(|error| format!("cannot encode Git metadata approval request: {error}"))?;
            Err(format!("{}{payload}", zij_protocol::checkpoints::EXTERNAL_GIT_APPROVAL_REQUIRED_PREFIX))
        }
        (None, Some(_)) => Err(
            "approved external Git directory changed or no longer exists; retry the checkpoint operation"
                .to_owned(),
        ),
        (None, None) => Ok(None),
    }
}

fn checkpoint_approvals(
    operation: &zij_protocol::checkpoints::Operation,
) -> &zij_protocol::checkpoints::WriteApprovals {
    match operation {
        zij_protocol::checkpoints::Operation::Create { approvals, .. }
        | zij_protocol::checkpoints::Operation::List { approvals }
        | zij_protocol::checkpoints::Operation::Apply { approvals, .. } => approvals,
    }
}

impl LinuxSandboxExecutor {
    pub(crate) fn new() -> Self {
        let sandbox_runner = crate::sandbox_runner::SandboxRunner::new(
            zij_sandbox::SandboxMode::Enforce,
            None,
            zij_sandbox::SandboxComposer::new()
                .with_layer(zij_sandbox::BaseOsLayer::default())
                .with_layer(zij_sandbox::ScratchLayer::default()),
        )
        .ok()
        .map(Arc::new);
        Self {
            lsp_workers: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            shell: None,
            sandbox_runner,
        }
    }

    pub(crate) fn with_shell(mut self, shell: neurust_shell::Shell) -> Self {
        self.shell = Some(shell);
        self
    }

    pub(crate) fn with_sandbox_runner(
        mut self,
        runner: Arc<crate::sandbox_runner::SandboxRunner>,
    ) -> Self {
        self.sandbox_runner = Some(runner);
        self
    }

    pub(crate) async fn lsp_health(
        &self,
        workspace: Option<&Path>,
        session_id: Option<&str>,
    ) -> Vec<LspServerHealth> {
        let workers = self.lsp_workers.lock().await;
        workers
            .values()
            .filter(|worker| {
                workspace
                    .is_none_or(|workspace| worker.health.workspace == workspace.to_string_lossy())
                    && session_id.is_none_or(|session| worker.sessions.contains(session))
            })
            .map(|worker| worker.health.clone())
            .collect()
    }

    async fn stop_lsp_workers(&self, session_id: Option<&str>) -> Result<(), String> {
        let mut workers = self.lsp_workers.lock().await;
        let keys = workers.keys().cloned().collect::<Vec<_>>();
        let mut first_error = None;
        for key in keys {
            if let Some(worker) = workers.get_mut(&key) {
                if let Some(session_id) = session_id {
                    worker.sessions.remove(session_id);
                    worker.health.sessions = worker.sessions.iter().cloned().collect();
                    worker.health.sessions.sort();
                    if !worker.sessions.is_empty() {
                        continue;
                    }
                }
                if let Some(mut runner) = worker.runner.take() {
                    if let Err(error) = runner.child.kill().await {
                        first_error.get_or_insert(format!("failed to stop LSP worker: {error}"));
                    }
                    let _ = runner.child.wait().await;
                }
                worker.health.state = "stopped".to_owned();
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(crate) async fn reset_lsp_workers(&self) -> Result<(), String> {
        self.stop_lsp_workers(None).await?;
        self.lsp_workers.lock().await.clear();
        Ok(())
    }

    pub(crate) async fn execute_user_worker_request(
        &self,
        tool: &str,
        request: WorkerRequest,
    ) -> Result<neurust_core::tool::worker::WorkerResponse, String> {
        if tool.is_empty() || request.tool.id.is_empty() {
            return Err("user worker request has no tool identity".to_owned());
        }
        self.execute_user_worker_request_with_runner(tool, request).await
    }
    async fn execute_user_worker_request_with_runner(
        &self,
        tool: &str,
        mut request: WorkerRequest,
    ) -> Result<neurust_core::tool::worker::WorkerResponse, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "sandbox runner is not configured".to_owned())?;
        let root = request
            .capabilities
            .workspace_origin
            .clone()
            .ok_or_else(|| "user worker request has no workspace root".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let pinned = pin_shell_executables(&mut request)?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mode =
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                zij_sandbox::SandboxMode::Off
            } else {
                zij_sandbox::SandboxMode::Enforce
            };
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec![worker_entrypoint(&request.tool.id).into()],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                root.clone()
            } else {
                PathBuf::from("/workspace")
            },
            mount_workspace: false,
            limits: zij_sandbox::ResourceLimits {
                memory_bytes: Some(request.capabilities.memory_bytes),
                process_count: Some(request.capabilities.process_count),
                timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
                output_bytes: Some(request.capabilities.output_bytes as usize),
            },
            ..zij_sandbox::SandboxSpec::new(executable.clone(), root.clone())
        };
        let mut mounts = vec![zij_sandbox::MountSpec::host_bind(
            &executable,
            &executable,
            zij_sandbox::MountAccess::ReadOnly,
            "user-worker",
        )];
        for (index, path) in pinned.iter().enumerate() {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                path,
                PathBuf::from("/zij/bin").join(index.to_string()),
                zij_sandbox::MountAccess::ReadOnly,
                "user-executable",
            ));
            if mode == zij_sandbox::SandboxMode::Enforce {
                mounts.push(zij_sandbox::MountSpec::host_bind(
                    path,
                    path,
                    zij_sandbox::MountAccess::ReadOnly,
                    "user-executable-host-path",
                ));
            }
        }
        for path in &request.capabilities.sensitive_read_paths {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                "/dev/null",
                PathBuf::from("/workspace").join(path),
                zij_sandbox::MountAccess::ReadOnly,
                "secret-mask",
            ));
        }
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(
                root.clone(),
                match request.capabilities.workspace {
                    WorkspaceAccess::ReadOnly => zij_sandbox::MountAccess::ReadOnly,
                    _ => zij_sandbox::MountAccess::ReadWrite,
                },
            )),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "user-worker".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: vec![zij_sandbox::EnvDirective {
                    key: "NEURUST_WORKSPACE_ROOT".into(),
                    value: if mode == zij_sandbox::SandboxMode::Off {
                        root.to_string_lossy().into_owned()
                    } else {
                        "/workspace".into()
                    },
                    sandbox_only: false,
                    origin: "user-worker".into(),
                }],
            }),
        ];
        let (_, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin =
            child.stdin.take().ok_or_else(|| "user worker stdin was not created".to_owned())?;
        let mut stdout =
            child.stdout.take().ok_or_else(|| "user worker stdout was not created".to_owned())?;
        write_request(&mut stdin, &request).await?;
        drop(stdin);
        let response = match tokio::time::timeout(
            Duration::from_millis(request.capabilities.timeout_ms),
            read_response(&mut stdout, &request),
        )
        .await
        {
            Ok(response) => response?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err("user worker timed out".into());
            }
        };
        let status = child.wait().await.map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("user worker exited with status {status}"));
        }
        let _ = tool;
        Ok(response)
    }

    #[cfg(unix)]
    #[allow(unsafe_code)]
    fn current_effective_uid() -> u32 {
        // SAFETY: geteuid takes no pointers and returns the caller's effective UID.
        unsafe { libc::geteuid() }
    }

    #[cfg(unix)]
    pub(crate) fn validate_user_workspace(path: &Path) -> Result<PathBuf, String> {
        Self::validate_user_workspace_owner(path, Self::current_effective_uid())
    }

    #[cfg(unix)]
    fn validate_user_workspace_owner(path: &Path, owner_uid: u32) -> Result<PathBuf, String> {
        use std::os::unix::fs::MetadataExt;

        let canonical = path
            .canonicalize()
            .map_err(|error| format!("cannot resolve user worker workspace: {error}"))?;
        let metadata = std::fs::metadata(&canonical)
            .map_err(|error| format!("cannot inspect user worker workspace: {error}"))?;
        if !metadata.is_dir() || metadata.uid() != owner_uid {
            return Err("user worker workspace must be a directory owned by the helper user".into());
        }
        Ok(canonical)
    }

    pub(crate) async fn run_checkpoint(
        &self,
        workspace_root: &Path,
        operation: zij_protocol::checkpoints::Operation,
    ) -> Result<serde_json::Value, String> {
        const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "verified composable sandbox backend is unavailable".to_owned())?;
        let workspace_root = workspace_root
            .canonicalize()
            .map_err(|error| format!("cannot resolve checkpoint workspace: {error}"))?;
        let approvals = checkpoint_approvals(&operation);
        let external_git_dir = require_checkpoint_git_dir_approval(
            &workspace_root,
            approvals.external_git_dir.as_deref(),
        )?;
        let write_operation =
            !matches!(&operation, zij_protocol::checkpoints::Operation::List { .. });
        if write_operation {
            require_checkpoint_hardlink_approval(&workspace_root, &approvals.hardlink_paths)?;
        }
        self.run_checkpoint_with_runner(
            runner,
            &workspace_root,
            operation,
            write_operation,
            external_git_dir.as_deref(),
            MAX_RESPONSE_BYTES,
        )
        .await
    }
    async fn run_checkpoint_with_runner(
        &self,
        runner: &crate::sandbox_runner::SandboxRunner,
        workspace_root: &Path,
        operation: zij_protocol::checkpoints::Operation,
        write_operation: bool,
        external_git_dir: Option<&Path>,
        max_response_bytes: usize,
    ) -> Result<serde_json::Value, String> {
        let git = zij_sandbox::worker_sandbox::find_executable("git")?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mode = if runner.backend_name() == "noop" {
            zij_sandbox::SandboxMode::Off
        } else {
            zij_sandbox::SandboxMode::Enforce
        };
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec!["__checkpoint_worker".into()],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                workspace_root.to_path_buf()
            } else {
                PathBuf::from("/workspace")
            },
            mount_workspace: false,
            limits: zij_sandbox::ResourceLimits {
                memory_bytes: Some(256 * 1024 * 1024),
                process_count: Some(16),
                timeout: Some(Duration::from_secs(30)),
                output_bytes: Some(max_response_bytes),
            },
            ..zij_sandbox::SandboxSpec::new(executable.clone(), workspace_root)
        };
        let mut mounts = vec![
            zij_sandbox::MountSpec::host_bind(
                &executable,
                &executable,
                zij_sandbox::MountAccess::ReadOnly,
                "checkpoint-worker",
            ),
            zij_sandbox::MountSpec::host_bind(
                &git,
                if mode == zij_sandbox::SandboxMode::Enforce {
                    Path::new("/zij/bin/0")
                } else {
                    &git
                },
                zij_sandbox::MountAccess::ReadOnly,
                "checkpoint-git",
            ),
        ];
        if let Some(git_dir) = external_git_dir {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                git_dir,
                git_dir,
                if write_operation {
                    zij_sandbox::MountAccess::ReadWrite
                } else {
                    zij_sandbox::MountAccess::ReadOnly
                },
                "checkpoint-git-dir",
            ));
        }
        let mut env = vec![
            zij_sandbox::EnvDirective {
                key: "NEURUST_WORKSPACE_ROOT".into(),
                value: if mode == zij_sandbox::SandboxMode::Off {
                    workspace_root.to_string_lossy().into_owned()
                } else {
                    "/workspace".into()
                },
                sandbox_only: false,
                origin: "checkpoint".into(),
            },
            zij_sandbox::EnvDirective {
                key: "ZIJ_CHECKPOINT_GIT".into(),
                value: if mode == zij_sandbox::SandboxMode::Off {
                    git.to_string_lossy().into_owned()
                } else {
                    "/zij/bin/0".into()
                },
                sandbox_only: false,
                origin: "checkpoint".into(),
            },
        ];
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(
                workspace_root.to_path_buf(),
                if write_operation {
                    zij_sandbox::MountAccess::ReadWrite
                } else {
                    zij_sandbox::MountAccess::ReadOnly
                },
            )),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "checkpoint".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: std::mem::take(&mut env),
            }),
        ];
        let (_, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "checkpoint worker stdin was not created".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "checkpoint worker stdout was not created".to_owned())?;
        let request = serde_json::to_vec(&operation).map_err(|error| error.to_string())?;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stdin.write_all(&request).await.map_err(|error| error.to_string())?;
        drop(stdin);
        let mut response = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(30),
            stdout.take((max_response_bytes + 1) as u64).read_to_end(&mut response),
        )
        .await
        .map_err(|_| "checkpoint worker timed out".to_owned())?
        .map_err(|error| error.to_string())?;
        if response.len() > max_response_bytes {
            return Err("checkpoint response exceeds the size limit".into());
        }
        let status = child.wait().await.map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("checkpoint worker exited with {status}"));
        }
        serde_json::from_slice::<Result<serde_json::Value, String>>(&response)
            .map_err(|error| format!("invalid checkpoint worker response: {error}"))?
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn start_mcp_transport(
        &self,
        config: neurust_mcp::McpServerConfig,
        workspace_root: &Path,
        default_timeout: Duration,
    ) -> Result<Box<dyn neurust_mcp::mcp::transport::Transport>, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "verified composable sandbox backend is unavailable".to_owned())?;
        let command = config
            .command
            .as_ref()
            .and_then(|command| command.first())
            .ok_or_else(|| "MCP server command is missing".to_owned())?;
        let program = PathBuf::from(command)
            .canonicalize()
            .map_err(|error| format!("cannot resolve MCP executable: {error}"))?;
        start_mcp_transport_with_runner(
            runner,
            config,
            workspace_root,
            workspace_root,
            default_timeout,
            program,
        )
        .await
    }

    async fn git_status_output(
        &self,
        workspace_root: &Path,
        working_directory: &Path,
    ) -> Option<String> {
        self.git_status_output_with_runner(workspace_root, working_directory).await
    }
    async fn git_status_output_with_runner(
        &self,
        workspace_root: &Path,
        working_directory: &Path,
    ) -> Option<String> {
        const OUTPUT_LIMIT: usize = 1024 * 1024;
        let runner = self.sandbox_runner.as_ref()?;
        let root = workspace_root.canonicalize().ok()?;
        let cwd = working_directory.canonicalize().ok()?;
        let relative = cwd.strip_prefix(&root).ok()?;
        let git = zij_sandbox::worker_sandbox::find_executable("git").ok()?.canonicalize().ok()?;
        let mode = if runner.backend_name() == "noop" {
            zij_sandbox::SandboxMode::Off
        } else {
            zij_sandbox::SandboxMode::Enforce
        };
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: git.clone(),
            args: vec![
                "-C".into(),
                PathBuf::from("/workspace").join(relative).to_string_lossy().into_owned(),
                "-c".into(),
                "core.fsmonitor=false".into(),
                "status".into(),
                "--porcelain=v1".into(),
                "--branch".into(),
                "-z".into(),
                "--untracked-files=normal".into(),
            ],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                cwd.clone()
            } else {
                PathBuf::from("/workspace")
            },
            mount_workspace: false,
            ..zij_sandbox::SandboxSpec::new(git.clone(), cwd)
        };
        let mut mounts = vec![zij_sandbox::MountSpec::host_bind(
            &git,
            "/zij/bin/0",
            zij_sandbox::MountAccess::ReadOnly,
            "git-executable",
        )];
        if mode == zij_sandbox::SandboxMode::Enforce {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                &git,
                &git,
                zij_sandbox::MountAccess::ReadOnly,
                "git-executable-host-path",
            ));
        }
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(root, zij_sandbox::MountAccess::ReadOnly)),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "git-status".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: vec![
                    zij_sandbox::EnvDirective {
                        key: "HOME".into(),
                        value: "/tmp".into(),
                        sandbox_only: false,
                        origin: "git-status".into(),
                    },
                    zij_sandbox::EnvDirective {
                        key: "TMPDIR".into(),
                        value: "/tmp".into(),
                        sandbox_only: false,
                        origin: "git-status".into(),
                    },
                    zij_sandbox::EnvDirective {
                        key: "GIT_CONFIG_NOSYSTEM".into(),
                        value: "1".into(),
                        sandbox_only: false,
                        origin: "git-status".into(),
                    },
                    zij_sandbox::EnvDirective {
                        key: "GIT_CONFIG_GLOBAL".into(),
                        value: "/dev/null".into(),
                        sandbox_only: false,
                        origin: "git-status".into(),
                    },
                    zij_sandbox::EnvDirective {
                        key: "GIT_OPTIONAL_LOCKS".into(),
                        value: "0".into(),
                        sandbox_only: false,
                        origin: "git-status".into(),
                    },
                ],
            }),
        ];
        let (_, child) =
            runner.spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture).ok()?;
        let mut child = RunnerChild::from_std(child.into_inner()).ok()?;
        let mut stdout = child.stdout.take()?;
        let mut output = Vec::with_capacity(16 * 1024);
        let read = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::io::AsyncReadExt::take(&mut stdout, (OUTPUT_LIMIT + 1) as u64)
                .read_to_end(&mut output),
        )
        .await;
        if !matches!(read, Ok(Ok(_))) || output.len() > OUTPUT_LIMIT {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return None;
        }
        let status = child.wait().await.ok()?;
        status.success().then(|| String::from_utf8_lossy(&output).into_owned())
    }

    async fn spawn_lsp_with_runner(
        &self,
        request: &WorkerRequest,
        pinned_executables: &[PathBuf],
    ) -> Result<RunnerLspWorker, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "sandbox runner is not configured".to_owned())?;
        let root = request
            .capabilities
            .workspace_origin
            .as_deref()
            .ok_or_else(|| "LSP request has no workspace identity".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mode =
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                zij_sandbox::SandboxMode::Off
            } else {
                zij_sandbox::SandboxMode::Enforce
            };
        let limits = zij_sandbox::ResourceLimits {
            memory_bytes: Some(request.capabilities.memory_bytes),
            process_count: Some(request.capabilities.process_count),
            timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
            output_bytes: Some(request.capabilities.output_bytes as usize),
        };
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec!["__lsp_worker".into()],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                root.clone()
            } else {
                PathBuf::from("/workspace")
            },
            mount_workspace: false,
            limits,
            ..zij_sandbox::SandboxSpec::new(executable.clone(), root.clone())
        };
        let mut mounts = vec![zij_sandbox::MountSpec::host_bind(
            &executable,
            &executable,
            zij_sandbox::MountAccess::ReadOnly,
            "lsp-worker",
        )];
        for (index, path) in pinned_executables.iter().enumerate() {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                path,
                PathBuf::from("/zij/bin").join(index.to_string()),
                zij_sandbox::MountAccess::ReadOnly,
                "lsp-executable",
            ));
            if mode == zij_sandbox::SandboxMode::Enforce {
                mounts.push(zij_sandbox::MountSpec::host_bind(
                    path,
                    path,
                    zij_sandbox::MountAccess::ReadOnly,
                    "lsp-executable-host-path",
                ));
            }
        }
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(root, zij_sandbox::MountAccess::ReadWrite)),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "lsp".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: vec![zij_sandbox::EnvDirective {
                    key: "NEURUST_WORKSPACE_ROOT".into(),
                    value: if mode == zij_sandbox::SandboxMode::Off {
                        request
                            .capabilities
                            .workspace_origin
                            .as_ref()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        "/workspace".into()
                    },
                    sandbox_only: false,
                    origin: "lsp".into(),
                }],
            }),
        ];
        let (_, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let stdin =
            child.stdin.take().ok_or_else(|| "LSP worker stdin was not created".to_owned())?;
        let stdout =
            child.stdout.take().ok_or_else(|| "LSP worker stdout was not created".to_owned())?;
        Ok(RunnerLspWorker { child, stdin, stdout, backend: runner.backend_name().to_owned() })
    }

    async fn execute_persistent_lsp(
        &self,
        tool_name: &str,
        context: &ToolContext,
        request: WorkerRequest,
        pinned_executables: Vec<PathBuf>,
        capabilities: &ToolExecutionCapabilities,
    ) -> Result<ToolOutput, String> {
        let workspace = context
            .workspace_root
            .canonicalize()
            .map_err(|error| format!("cannot resolve LSP workspace: {error}"))?;
        let profile = serde_json::json!({
            "tool": request.tool.config.clone(),
            "capabilities": request.capabilities.clone(),
            "executables": pinned_executables.clone(),
        });
        let profile = serde_json::to_string(&profile)
            .map_err(|error| format!("cannot fingerprint LSP worker profile: {error}"))?;
        let key = format!("{}|{}|{profile}", workspace.display(), request.tool.id);
        let caller_session_id = request.session_id.clone();
        let lease_session_id = format!("lsp:{}:{}", workspace.display(), request.tool.id);
        let mut worker_request = request.clone();
        worker_request.session_id = lease_session_id.clone();
        let mut workers = self.lsp_workers.lock().await;
        let stale_keys =
            workers.keys().filter(|existing| existing.as_str() != key).cloned().collect::<Vec<_>>();
        for stale_key in stale_keys {
            let mut remove = false;
            if let Some(worker) = workers.get_mut(&stale_key) {
                worker.sessions.remove(&caller_session_id);
                worker.health.sessions = worker.sessions.iter().cloned().collect();
                worker.health.sessions.sort();
                if worker.sessions.is_empty() {
                    remove = true;
                }
            }
            if let Some(worker) = workers.get_mut(&stale_key)
                && let Some(mut runner) = worker.runner.take()
            {
                let _ = runner.child.kill().await;
                let _ = runner.child.wait().await;
            }
            if remove {
                workers.remove(&stale_key);
            }
        }
        let entry = workers.entry(key).or_insert_with(|| PersistentLspWorker {
            runner: None,
            health: LspServerHealth {
                session_id: "shared".to_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                server: request
                    .tool
                    .config
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(tool_name)
                    .to_owned(),
                sessions: Vec::new(),
                state: "starting".to_owned(),
                requests: 0,
                failures: 0,
                capabilities: Value::Null,
                last_error: None,
            },
            sessions: std::collections::HashSet::new(),
        });
        entry.sessions.insert(caller_session_id);
        entry.health.sessions = entry.sessions.iter().cloned().collect();
        entry.health.sessions.sort();
        if entry.runner.is_none() {
            entry.health.state = "starting".to_owned();
            entry.health.last_error = None;
            let limits = WorkerLimits {
                memory_bytes: request.capabilities.memory_bytes,
                process_count: request.capabilities.process_count,
                timeout: Duration::from_millis(request.capabilities.timeout_ms),
                output_bytes: request.capabilities.output_bytes as usize,
            }
            .validate()?;
            let deadline = tokio::time::Instant::now() + limits.timeout;
            match tokio::time::timeout_at(
                deadline,
                self.spawn_lsp_with_runner(&worker_request, &pinned_executables),
            )
            .await
            {
                Ok(Ok(worker)) => {
                    entry.runner = Some(worker);
                    entry.health.state = "ready".to_owned();
                }
                Ok(Err(error)) => {
                    entry.health.state = "failed".to_owned();
                    entry.health.failures += 1;
                    entry.health.last_error = Some(error.clone());
                    return Err(error);
                }
                Err(_) => {
                    let error = "persistent LSP worker timed out during startup".to_owned();
                    entry.health.state = "failed".to_owned();
                    entry.health.failures += 1;
                    entry.health.last_error = Some(error.clone());
                    return Err(error);
                }
            }
        }
        if let Some(worker) = entry.runner.as_mut() {
            entry.health.requests += 1;
            write_request(&mut worker.stdin, &worker_request).await?;
            let response = tokio::time::timeout(
                Duration::from_millis(worker_request.capabilities.timeout_ms),
                read_response(&mut worker.stdout, &worker_request),
            )
            .await
            .map_err(|_| "LSP worker timed out".to_owned())??;
            match response.outcome {
                WorkerOutcome::Completed { output } => {
                    entry.health.state = "ready".to_owned();
                    if let Some(capabilities) = output.metadata.get("capabilities") {
                        entry.health.capabilities = capabilities.clone();
                    }
                    let mut output = output;
                    let backend_id = worker.backend.clone();
                    let attestation = sandbox_attestation_for_runner(&worker_request, &backend_id);
                    attach_verified_controls(&mut output, &attestation);
                    return self
                        .apply_lsp_edit_if_requested(context, request, output, capabilities)
                        .await;
                }
                WorkerOutcome::Failed { kind, message } => {
                    let error = format!("{kind:?}: {message}");
                    entry.health.state = "degraded".to_owned();
                    entry.health.failures += 1;
                    entry.health.last_error = Some(error.clone());
                    return Err(error);
                }
            }
        }
        Err("persistent LSP worker is unavailable".to_owned())
    }

    async fn apply_lsp_edit_if_requested(
        &self,
        context: &ToolContext,
        request: WorkerRequest,
        mut output: ToolOutput,
        capabilities: &ToolExecutionCapabilities,
    ) -> Result<ToolOutput, String> {
        if !request.input.get("apply").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(output);
        }
        let operation = request.input["operation"].as_str().unwrap_or_default();
        if !matches!(operation, "rename" | "code_actions") {
            return Err("LSP edit application is only available for rename and code_actions".into());
        }
        let edit = output
            .metadata
            .get("workspace_edit")
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                if output
                    .metadata
                    .get("workspace_edit_count")
                    .and_then(Value::as_u64)
                    .is_some_and(|count| count > 1)
                {
                    "the language server returned multiple workspace edits; provide action_index"
                        .to_owned()
                } else {
                    "the language server returned no applicable workspace edit".to_owned()
                }
            })?
            .clone();
        let approvals = zij_protocol::checkpoints::WriteApprovals {
            hardlink_paths: capabilities
                .approved_hardlink_paths
                .iter()
                .filter_map(|approval| approval.path.to_str().map(str::to_owned))
                .collect(),
            external_git_dir: None,
        };
        let checkpoint = match self
            .run_checkpoint(
                &context.workspace_root,
                zij_protocol::checkpoints::Operation::Create {
                    name: format!("before-lsp-{operation}"),
                    approvals,
                },
            )
            .await
        {
            Ok(checkpoint) => Some(checkpoint),
            Err(error) if error == "there are no workspace changes to checkpoint" => None,
            Err(error) => return Err(format!("LSP edit checkpoint failed: {error}")),
        };
        let changed =
            zij_tools::lsp_protocol::apply_workspace_edit(&context.workspace_root, &edit)?;
        output.metadata["applied_files"] = serde_json::to_value(
            changed.iter().map(|path| path.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        )
        .map_err(|error| error.to_string())?;
        output.metadata["checkpoint"] = checkpoint.map_or_else(
            || serde_json::json!({"state": "clean_workspace"}),
            |value| serde_json::json!({"state": "saved", "value": value}),
        );
        output.text.push_str("\nApplied through the guarded LSP checkpoint path.");
        Ok(output)
    }

    /// Execute a one-shot worker through the composable sandbox runner. This
    /// is the common path for built-in tools and extension workers; the legacy
    /// brokered launcher below remains only for persistent services while they
    /// are being migrated.
    async fn execute_worker_with_runner(
        &self,
        tool: &ToolRegistration,
        context: &ToolContext,
        request: &WorkerRequest,
        capabilities: &ToolExecutionCapabilities,
        pinned_executables: &[PathBuf],
    ) -> Result<ToolOutput, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "sandbox runner is not configured".to_owned())?;
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot resolve Zij Agent executable: {error}"))?;
        let workspace = if request.capabilities.workspace == WorkspaceAccess::None {
            None
        } else {
            Some(
                context
                    .workspace_root
                    .canonicalize()
                    .map_err(|error| format!("cannot resolve worker workspace: {error}"))?,
            )
        };
        let mode =
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                zij_sandbox::SandboxMode::Off
            } else {
                zij_sandbox::SandboxMode::Enforce
            };
        let host_workdir = workspace
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let guest_workdir = if mode == zij_sandbox::SandboxMode::Off {
            host_workdir.clone()
        } else if workspace.is_some() {
            PathBuf::from("/workspace")
        } else {
            PathBuf::from("/tmp")
        };
        let mut spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec![worker_entrypoint(&request.tool.id).to_owned()],
            workdir: guest_workdir,
            workspace_roots: Vec::new(),
            mount_workspace: false,
            topical_grants: Vec::new(),
            limits: zij_sandbox::ResourceLimits {
                memory_bytes: Some(request.capabilities.memory_bytes),
                process_count: Some(request.capabilities.process_count),
                timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
                output_bytes: Some(request.capabilities.output_bytes as usize),
            },
            ..zij_sandbox::SandboxSpec::new(executable.clone(), host_workdir.clone())
        };
        let mut layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = Vec::new();
        if let Some(root) = &workspace {
            let access = match request.capabilities.workspace {
                WorkspaceAccess::ReadOnly => zij_sandbox::MountAccess::ReadOnly,
                WorkspaceAccess::ReadWrite | WorkspaceAccess::TargetWrite => {
                    zij_sandbox::MountAccess::ReadWrite
                }
                WorkspaceAccess::None => unreachable!(),
            };
            layers.push(Box::new(zij_sandbox::WorkspaceLayer::new(root.clone(), access)));
        }
        let grant = WorkspaceGrant::from_admitted_path_with_executables(
            workspace.as_deref().unwrap_or_else(|| Path::new("/")),
            request.capabilities.workspace,
            &capabilities.approved_external_paths,
            &request.capabilities.sensitive_read_paths,
            pinned_executables,
        )?;
        let mut mounts = Vec::new();
        let external_access = match request.capabilities.workspace {
            WorkspaceAccess::ReadOnly => zij_sandbox::MountAccess::ReadOnly,
            WorkspaceAccess::ReadWrite | WorkspaceAccess::TargetWrite => {
                zij_sandbox::MountAccess::ReadWrite
            }
            WorkspaceAccess::None => zij_sandbox::MountAccess::ReadOnly,
        };
        for external in grant.external_path_grants() {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                external.source_path(),
                external.mount_path(),
                external_access,
                "approved_external_path",
            ));
        }
        for (index, executable_path) in
            grant.executable_grants().iter().map(|grant| grant.path()).enumerate()
        {
            let target = if mode == zij_sandbox::SandboxMode::Enforce {
                PathBuf::from("/zij/bin").join(index.to_string())
            } else {
                executable_path.to_path_buf()
            };
            mounts.push(zij_sandbox::MountSpec::host_bind(
                executable_path,
                target,
                zij_sandbox::MountAccess::ReadOnly,
                "pinned_executable",
            ));
        }
        if mode == zij_sandbox::SandboxMode::Enforce {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                &executable,
                &executable,
                zij_sandbox::MountAccess::ReadOnly,
                "zij-worker-executable",
            ));
            for secret in grant.sensitive_mounts() {
                mounts.push(zij_sandbox::MountSpec::host_bind(
                    "/dev/null",
                    secret.path(),
                    zij_sandbox::MountAccess::ReadOnly,
                    "secret-mask",
                ));
            }
        }
        if !mounts.is_empty() {
            layers.push(Box::new(zij_sandbox::DeclarativeLayer {
                id: "worker-capabilities".to_owned(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: Vec::new(),
            }));
        }
        let workspace_env = if mode == zij_sandbox::SandboxMode::Enforce {
            "/workspace".to_owned()
        } else {
            workspace.as_ref().map_or_else(
                || host_workdir.to_string_lossy().into_owned(),
                |p| p.to_string_lossy().into_owned(),
            )
        };
        layers.push(Box::new(zij_sandbox::DeclarativeLayer {
            id: "worker-environment".to_owned(),
            stage: zij_sandbox::LayerStage::Tool,
            mounts: Vec::new(),
            env: vec![
                zij_sandbox::EnvDirective {
                    key: "NEURUST_WORKSPACE_ROOT".to_owned(),
                    value: workspace_env,
                    sandbox_only: false,
                    origin: "worker-environment".to_owned(),
                },
                zij_sandbox::EnvDirective {
                    key: "ZIJ_SANDBOX_MODE".to_owned(),
                    value: if mode == zij_sandbox::SandboxMode::Off { "off" } else { "enforce" }
                        .to_owned(),
                    sandbox_only: false,
                    origin: "worker-environment".to_owned(),
                },
            ],
        }));
        spec.env = Vec::new();
        let (plan, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin =
            child.stdin.take().ok_or_else(|| "worker stdin was not created".to_owned())?;
        let mut stdout =
            child.stdout.take().ok_or_else(|| "worker stdout was not created".to_owned())?;
        write_request(&mut stdin, request).await?;
        drop(stdin);
        let timeout = request.capabilities.timeout_ms;
        let response = match tokio::time::timeout(
            Duration::from_millis(timeout),
            read_response(&mut stdout, request),
        )
        .await
        {
            Ok(response) => response?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err("sandbox worker timed out".to_owned());
            }
        };
        let status =
            child.wait().await.map_err(|error| format!("cannot reap sandbox worker: {error}"))?;
        if !status.success() {
            return Err(format!("sandbox worker exited with status {status}"));
        }
        match response.outcome {
            WorkerOutcome::Completed { mut output } => {
                let mut metadata = match std::mem::replace(&mut output.metadata, Value::Null) {
                    Value::Object(value) => value,
                    _ => serde_json::Map::new(),
                };
                metadata.insert("sandbox_backend".to_owned(), Value::String(plan.backend_name));
                metadata.insert(
                    "sandbox_mode".to_owned(),
                    serde_json::to_value(plan.mode).unwrap_or(Value::Null),
                );
                metadata.insert(
                    "sandbox_warnings".to_owned(),
                    serde_json::to_value(plan.warnings).unwrap_or(Value::Null),
                );
                output.metadata = Value::Object(metadata);
                Ok(output)
            }
            WorkerOutcome::Failed { kind, message } => Err(format!("{kind:?}: {message}")),
        }
    }

    async fn execute_worker(
        &self,
        tool: Arc<ToolRegistration>,
        context: &ToolContext,
        input: Value,
        capabilities: ToolExecutionCapabilities,
    ) -> Result<ToolOutput, String> {
        zij_sandbox::worker_sandbox::verify_hardlink_write_snapshot(
            tool.as_ref(),
            context,
            &input,
            &capabilities,
        )?;
        if tool.worker_spec().is_some_and(|spec| spec.id == zij_tools::worker::SHELL)
            && input.get("background").and_then(Value::as_bool).unwrap_or(false)
        {
            return self.start_background_shell(tool, context, input, capabilities).await;
        }
        let execution_id = format!("exec_{}", neurust_core::id::ascending());
        let mut request = capabilities.worker_request(
            tool.as_ref(),
            input,
            neurust_core::tool::WorkerCallIdentity {
                execution_id: execution_id.clone(),
                fence_generation: 1,
                session_id: context.session_id.clone(),
                policy_generation: capabilities.policy_generation,
                call_id: context.call_id.clone(),
            },
        )?;
        if request.capabilities.workspace != WorkspaceAccess::None {
            request.capabilities.workspace_origin = Some(
                context
                    .workspace_root
                    .canonicalize()
                    .map_err(|error| format!("cannot resolve worker workspace: {error}"))?,
            );
        }
        let pinned_executables = pin_shell_executables(&mut request)?;
        if request.tool.id == zij_tools::tool::lsp::WORKER_ID {
            return self
                .execute_persistent_lsp(
                    tool.name(),
                    context,
                    request,
                    pinned_executables,
                    &capabilities,
                )
                .await;
        }
        if request.tool.id == zij_tools::tool::browser::WORKER_ID {
            return self.execute_browser_with_runner(request).await;
        }
        let formatter_config = if matches!(
            request.tool.id.as_str(),
            zij_tools::worker::WRITE | zij_tools::worker::EDIT | zij_tools::worker::PATCH
        ) {
            request
                .tool
                .config
                .get("formatter")
                .cloned()
                .and_then(|value| {
                    serde_json::from_value::<neurust_core::config::FormatterConfig>(value).ok()
                })
                .filter(|formatter| !formatter.is_off())
        } else {
            None
        };
        if formatter_config.is_some() {
            request.tool.config["formatter"] =
                serde_json::to_value(neurust_core::config::FormatterConfig::Disabled)
                    .expect("formatter settings serialize");
        }
        let original_input = request.input.clone();
        if self.sandbox_runner.is_none() {
            return Err("verified composable sandbox backend is unavailable".to_owned());
        }
        if let Some(output) = tool.prepare_worker(context, &request.input, &capabilities).await? {
            return Ok(output);
        }
        let output = self
            .execute_worker_with_runner(
                tool.as_ref(),
                context,
                &request,
                &capabilities,
                &pinned_executables,
            )
            .await?;
        let Some(formatter_config) = formatter_config else { return Ok(output) };
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(request.capabilities.timeout_ms);
        return self
            .format_after_write(FormatAfterWrite {
                tool: tool.as_ref(),
                context,
                input: &original_input,
                request: &request,
                config: formatter_config,
                output,
                deadline,
            })
            .await;
    }

    /// Browser workers use the composable runner directly. They deliberately
    /// receive no workspace mount, while the browser layer still supplies its
    /// private profile and shared-memory requirements. Network remains the
    /// host's direct network namespace by design.
    async fn execute_browser_with_runner(
        &self,
        request: WorkerRequest,
    ) -> Result<ToolOutput, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "browser sandbox runner is not configured".to_owned())?;
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot resolve Zij Agent executable: {error}"))?;
        let mode = request.capabilities.sandbox_mode;
        let workdir = if mode == neurust_core::permission::SandboxMode::Off {
            std::env::current_dir()
                .map_err(|error| format!("cannot resolve browser cwd: {error}"))?
        } else {
            PathBuf::from("/tmp/browser-profile")
        };
        let sandbox_mode = if mode == neurust_core::permission::SandboxMode::Off {
            zij_sandbox::SandboxMode::Off
        } else {
            zij_sandbox::SandboxMode::Enforce
        };
        let limits = zij_sandbox::ResourceLimits {
            memory_bytes: Some(request.capabilities.memory_bytes),
            process_count: Some(request.capabilities.process_count),
            timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
            output_bytes: Some(request.capabilities.output_bytes as usize),
        };
        let spec = zij_sandbox::SandboxSpec {
            mode: sandbox_mode,
            program: executable.clone(),
            args: vec!["__browser_worker".to_owned()],
            workdir,
            workspace_roots: Vec::new(),
            mount_workspace: false,
            topical_grants: Vec::new(),
            limits,
            ..zij_sandbox::SandboxSpec::new(executable.clone(), "/tmp")
        };
        let executable_mount = zij_sandbox::DeclarativeLayer {
            id: "browser-executable".to_owned(),
            stage: zij_sandbox::LayerStage::Tool,
            mounts: vec![zij_sandbox::MountSpec::host_bind(
                &executable,
                executable.clone(),
                zij_sandbox::MountAccess::ReadOnly,
                "browser-executable",
            )],
            env: Vec::new(),
        };
        let (_, child) = runner
            .spawn_with_layers(
                spec,
                vec![Box::new(zij_sandbox::BrowserLayer::default()), Box::new(executable_mount)],
                zij_sandbox::StdioConfig::Capture,
            )
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin =
            child.stdin.take().ok_or_else(|| "browser worker stdin was not created".to_owned())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| "browser worker stdout was not created".to_owned())?;
        write_request(&mut stdin, &request).await?;
        drop(stdin);
        let response = read_response(&mut stdout, &request).await?;
        let status =
            child.wait().await.map_err(|error| format!("cannot reap browser worker: {error}"))?;
        if !status.success() {
            return Err(format!("browser worker exited with status {status}"));
        }
        match response.outcome {
            WorkerOutcome::Completed { output } => Ok(output),
            WorkerOutcome::Failed { kind, message } => Err(format!("{kind:?}: {message}")),
        }
    }

    async fn format_after_write(
        &self,
        invocation: FormatAfterWrite<'_>,
    ) -> Result<ToolOutput, String> {
        let FormatAfterWrite { tool, context, input, request, config, mut output, deadline } =
            invocation;
        let workspace_root = context
            .workspace_root
            .canonicalize()
            .map_err(|error| format!("cannot resolve formatter workspace: {error}"))?;
        let mut changed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for candidate in tool.boundary_paths(context, input) {
            let target = match candidate.canonicalize() {
                Ok(target) if target.starts_with(&workspace_root) && target.is_file() => target,
                _ => continue,
            };
            if !seen.insert(target.clone())
                || zij_tools::tool::formatter::for_path(&config, &target).is_none()
            {
                continue;
            }
            use std::io::{Read, Seek, SeekFrom};
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let mut target_file = match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(&target)
            {
                Ok(file) => file,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "cannot pin formatter target");
                    continue;
                }
            };
            let target_metadata = match target_file.metadata() {
                Ok(metadata) if metadata.is_file() => metadata,
                _ => continue,
            };
            if target_metadata.nlink() > 1 && !request.capabilities.allow_hardlink_writes {
                tracing::warn!(target: "zij::sandbox", "formatter target acquired a hard link without an admitted override");
                continue;
            }
            let mut before = Vec::new();
            if let Err(error) = target_file.read_to_end(&mut before) {
                tracing::warn!(target: "zij::sandbox", %error, "cannot snapshot formatter target");
                continue;
            }
            let relative = match target.strip_prefix(&workspace_root) {
                Ok(relative) => relative.to_path_buf(),
                Err(_) => continue,
            };
            let bom = before.starts_with(&zij_tools::util::bom::BYTES);
            let mut formatter_request = WorkerRequest {
                protocol: PROTOCOL_VERSION,
                execution_id: format!("fmt_{}", neurust_core::id::ascending()),
                fence_generation: request.fence_generation,
                session_id: request.session_id.clone(),
                call_id: request.call_id.clone(),
                tool: zij_tools::worker::spec(
                    zij_tools::worker::FORMATTER,
                    serde_json::json!({"config": config}),
                    WorkspaceAccess::TargetWrite,
                    512 * 1024 * 1024,
                    16,
                    2 * 1024 * 1024,
                    30_000,
                    120_000,
                ),
                input: serde_json::json!({
                    "path": relative,
                    "bom": bom,
                }),
                policy_generation: request.policy_generation,
                capabilities: CapabilityManifest {
                    workspace: WorkspaceAccess::TargetWrite,
                    sandbox_mode: request.capabilities.sandbox_mode,
                    network_scope: None,
                    workspace_origin: Some(workspace_root.clone()),
                    external_workspace_roots: Vec::new(),
                    sensitive_read_paths: Vec::new(),
                    allow_hardlink_writes: false,
                    egress: Vec::new(),
                    timeout_ms: request.capabilities.timeout_ms,
                    memory_bytes: request.capabilities.memory_bytes,
                    process_count: request.capabilities.process_count,
                    output_bytes: request.capabilities.output_bytes,
                },
            };
            let pinned_executables = match pin_formatter_executable(
                &mut formatter_request,
                &workspace_root,
            ) {
                Ok(pinned) => pinned,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "formatter executable could not be pinned");
                    continue;
                }
            };
            let (scratch, relative, bom, scratch_target) = match WorkspaceGrant::formatter_scratch(
                &workspace_root,
                &target,
                &pinned_executables,
            ) {
                Ok(grant) => grant,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "formatter scratch setup failed");
                    continue;
                }
            };
            if scratch_target != before {
                tracing::warn!(target: "zij::sandbox", "formatter target changed while its scratch copy was prepared");
                continue;
            }
            formatter_request.input["path"] =
                serde_json::Value::String(relative.to_string_lossy().into_owned());
            formatter_request.input["bom"] = serde_json::Value::Bool(bom);
            let formatter_output = match self
                .run_formatter_worker(
                    formatter_request,
                    &scratch,
                    context,
                    deadline,
                    &pinned_executables,
                )
                .await
            {
                Ok(output) => output,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "formatter worker failed");
                    continue;
                }
            };
            let Some(name) = formatter_output.metadata.get("formatted").and_then(Value::as_str)
            else {
                continue;
            };
            let Some(content) = formatter_output.metadata.get("content").and_then(Value::as_str)
            else {
                continue;
            };
            let path_metadata = match std::fs::metadata(&target) {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "cannot verify formatter target path");
                    continue;
                }
            };
            let current_metadata = match target_file.metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    tracing::warn!(target: "zij::sandbox", %error, "cannot verify pinned formatter target");
                    continue;
                }
            };
            let mut current = Vec::new();
            if target_file.seek(SeekFrom::Start(0)).is_err()
                || target_file.read_to_end(&mut current).is_err()
            {
                continue;
            }
            if current != before
                || path_metadata.dev() != target_metadata.dev()
                || path_metadata.ino() != target_metadata.ino()
                || current_metadata.dev() != target_metadata.dev()
                || current_metadata.ino() != target_metadata.ino()
                || !target.starts_with(&workspace_root)
            {
                tracing::warn!(target: "zij::sandbox", "formatter target changed during the isolated formatting call");
                continue;
            }
            let bytes = content.as_bytes();
            if current.is_empty() && bytes.is_empty() {
                continue;
            }
            if let Err(error) = target_file
                .set_len(0)
                .and_then(|()| target_file.seek(SeekFrom::Start(0)).map(|_| ()))
                .and_then(|()| std::io::Write::write_all(&mut target_file, bytes))
            {
                tracing::warn!(target: "zij::sandbox", %error, "cannot apply formatter output");
                continue;
            }
            changed.push((target, name.to_owned(), content.to_owned()));
        }

        if changed.is_empty() {
            return Ok(output);
        }
        Self::apply_formatter_metadata(&mut output, &changed);
        Ok(output)
    }

    fn apply_formatter_metadata(output: &mut ToolOutput, changed: &[(PathBuf, String, String)]) {
        let mut names = std::collections::BTreeSet::new();
        for (path, name, content) in changed {
            names.insert(name.as_str());
            let normalized = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if output
                .metadata
                .get("absolutePath")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .is_some_and(|candidate| {
                    std::fs::canonicalize(&candidate).unwrap_or(candidate) == normalized
                })
            {
                output.metadata["after"] = Value::String(zij_tools::util::bom::split(content).text);
                output.metadata["formatted"] = Value::String(name.clone());
            }
            if let Some(files) = output.metadata.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    let Some(candidate) = file.get("absolutePath").and_then(Value::as_str) else {
                        continue;
                    };
                    let candidate = PathBuf::from(candidate);
                    if std::fs::canonicalize(&candidate).unwrap_or(candidate) == normalized {
                        file["after"] = Value::String(zij_tools::util::bom::split(content).text);
                        file["formatted"] = Value::String(name.clone());
                    }
                }
            }
        }
        if changed.len() == 1
            && output
                .metadata
                .get("files")
                .and_then(Value::as_array)
                .is_some_and(|files| files.len() == 1)
        {
            output.metadata["after"] =
                Value::String(zij_tools::util::bom::split(&changed[0].2).text);
            output.metadata["formatted"] = Value::String(changed[0].1.clone());
        }
        output.text.push_str(&format!(
            "\nReformatted by {} in an isolated worker.",
            names.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }

    async fn run_formatter_worker(
        &self,
        request: WorkerRequest,
        workspace: &WorkspaceGrant,
        _context: &ToolContext,
        deadline: tokio::time::Instant,
        pinned_executables: &[PathBuf],
    ) -> Result<ToolOutput, String> {
        let root =
            workspace.root().ok_or_else(|| "formatter workspace is unavailable".to_owned())?;
        self.run_formatter_worker_with_runner(request, root, deadline, pinned_executables).await
    }
    async fn run_formatter_worker_with_runner(
        &self,
        request: WorkerRequest,
        workspace_root: &Path,
        deadline: tokio::time::Instant,
        pinned_executables: &[PathBuf],
    ) -> Result<ToolOutput, String> {
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "sandbox runner is not configured".to_owned())?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mode =
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                zij_sandbox::SandboxMode::Off
            } else {
                zij_sandbox::SandboxMode::Enforce
            };
        let mut mounts = vec![zij_sandbox::MountSpec::host_bind(
            &executable,
            &executable,
            zij_sandbox::MountAccess::ReadOnly,
            "formatter-worker",
        )];
        for (index, path) in pinned_executables.iter().enumerate() {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                path,
                PathBuf::from("/zij/bin").join(index.to_string()),
                zij_sandbox::MountAccess::ReadOnly,
                "formatter-executable",
            ));
            if mode == zij_sandbox::SandboxMode::Enforce {
                mounts.push(zij_sandbox::MountSpec::host_bind(
                    path,
                    path,
                    zij_sandbox::MountAccess::ReadOnly,
                    "formatter-executable-host-path",
                ));
            }
        }
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec!["__worker".into()],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                workspace_root.to_path_buf()
            } else {
                PathBuf::from("/workspace")
            },
            mount_workspace: false,
            limits: zij_sandbox::ResourceLimits {
                memory_bytes: Some(request.capabilities.memory_bytes),
                process_count: Some(request.capabilities.process_count),
                timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
                output_bytes: Some(request.capabilities.output_bytes as usize),
            },
            ..zij_sandbox::SandboxSpec::new(executable.clone(), workspace_root.to_path_buf())
        };
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(
                workspace_root.to_path_buf(),
                zij_sandbox::MountAccess::ReadWrite,
            )),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "formatter".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: vec![zij_sandbox::EnvDirective {
                    key: "NEURUST_WORKSPACE_ROOT".into(),
                    value: if mode == zij_sandbox::SandboxMode::Off {
                        workspace_root.to_string_lossy().into_owned()
                    } else {
                        "/workspace".into()
                    },
                    sandbox_only: false,
                    origin: "formatter".into(),
                }],
            }),
        ];
        let (_, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin =
            child.stdin.take().ok_or_else(|| "formatter stdin was not created".to_owned())?;
        let mut stdout =
            child.stdout.take().ok_or_else(|| "formatter stdout was not created".to_owned())?;
        write_request(&mut stdin, &request).await?;
        drop(stdin);
        let response =
            match tokio::time::timeout_at(deadline, read_response(&mut stdout, &request)).await {
                Ok(response) => response?,
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("formatter worker timed out".into());
                }
            };
        let status = child.wait().await.map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("formatter worker exited with status {status}"));
        }
        match response.outcome {
            WorkerOutcome::Completed { output } => Ok(output),
            WorkerOutcome::Failed { kind, message } => Err(format!("{kind:?}: {message}")),
        }
    }

    async fn start_background_shell(
        &self,
        tool: Arc<ToolRegistration>,
        context: &ToolContext,
        input: Value,
        capabilities: ToolExecutionCapabilities,
    ) -> Result<ToolOutput, String> {
        self.start_background_shell_with_runner(tool, context, input, capabilities).await
    }
    async fn start_background_shell_with_runner(
        &self,
        tool: Arc<ToolRegistration>,
        context: &ToolContext,
        input: Value,
        capabilities: ToolExecutionCapabilities,
    ) -> Result<ToolOutput, String> {
        let shell = self
            .shell
            .clone()
            .ok_or_else(|| "background execution needs a daemon shell registry".to_owned())?;
        let execution_id = format!("job_{}", neurust_core::id::ascending());
        let mut request = capabilities.worker_request(
            tool.as_ref(),
            input.clone(),
            neurust_core::tool::WorkerCallIdentity {
                execution_id: execution_id.clone(),
                fence_generation: 1,
                session_id: context.session_id.clone(),
                policy_generation: capabilities.policy_generation,
                call_id: context.call_id.clone(),
            },
        )?;
        let root = context.workspace_root.canonicalize().map_err(|error| error.to_string())?;
        request.capabilities.workspace_origin = Some(root.clone());
        let workdir = tool
            .boundary_path(context, &input)
            .ok_or_else(|| "background shell has no admitted working directory".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let relative =
            workdir.strip_prefix(&root).map_err(|_| "background shell cwd is outside workspace")?;
        let pinned = pin_shell_executables(&mut request)?;
        let runner = self
            .sandbox_runner
            .as_ref()
            .ok_or_else(|| "sandbox runner is not configured".to_owned())?;
        let mode =
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                zij_sandbox::SandboxMode::Off
            } else {
                zij_sandbox::SandboxMode::Enforce
            };
        request.input["cwd"] = Value::String(if mode == zij_sandbox::SandboxMode::Off {
            workdir.to_string_lossy().into_owned()
        } else {
            PathBuf::from("/workspace").join(relative).to_string_lossy().into_owned()
        });
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let spec = zij_sandbox::SandboxSpec {
            mode,
            program: executable.clone(),
            args: vec!["__shell_job".into()],
            workdir: if mode == zij_sandbox::SandboxMode::Off {
                workdir.clone()
            } else {
                PathBuf::from("/workspace").join(relative)
            },
            mount_workspace: false,
            limits: zij_sandbox::ResourceLimits {
                memory_bytes: Some(request.capabilities.memory_bytes),
                process_count: Some(request.capabilities.process_count),
                timeout: Some(Duration::from_millis(request.capabilities.timeout_ms)),
                output_bytes: Some(request.capabilities.output_bytes as usize),
            },
            ..zij_sandbox::SandboxSpec::new(executable.clone(), workdir.clone())
        };
        let mut mounts = vec![zij_sandbox::MountSpec::host_bind(
            &executable,
            &executable,
            zij_sandbox::MountAccess::ReadOnly,
            "shell-worker",
        )];
        for (index, path) in pinned.iter().enumerate() {
            mounts.push(zij_sandbox::MountSpec::host_bind(
                path,
                PathBuf::from("/zij/bin").join(index.to_string()),
                zij_sandbox::MountAccess::ReadOnly,
                "shell-executable",
            ));
            if mode == zij_sandbox::SandboxMode::Enforce {
                mounts.push(zij_sandbox::MountSpec::host_bind(
                    path,
                    path,
                    zij_sandbox::MountAccess::ReadOnly,
                    "shell-executable-host-path",
                ));
            }
        }
        let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
            Box::new(zij_sandbox::WorkspaceLayer::new(
                root,
                match request.capabilities.workspace {
                    WorkspaceAccess::ReadOnly => zij_sandbox::MountAccess::ReadOnly,
                    _ => zij_sandbox::MountAccess::ReadWrite,
                },
            )),
            Box::new(zij_sandbox::DeclarativeLayer {
                id: "shell-job".into(),
                stage: zij_sandbox::LayerStage::Tool,
                mounts,
                env: vec![zij_sandbox::EnvDirective {
                    key: "NEURUST_WORKSPACE_ROOT".into(),
                    value: if mode == zij_sandbox::SandboxMode::Off {
                        request
                            .capabilities
                            .workspace_origin
                            .as_ref()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        "/workspace".into()
                    },
                    sandbox_only: false,
                    origin: "shell-job".into(),
                }],
            }),
        ];
        let (_, child) = runner
            .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
            .map_err(|error| error.to_string())?;
        let mut child = RunnerChild::from_std(child.into_inner())?;
        let mut stdin =
            child.stdin.take().ok_or_else(|| "shell job stdin was not created".to_owned())?;
        write_request(&mut stdin, &request).await?;
        drop(stdin);
        let process = RunnerShellJob { child: Some(child) };
        let command = input.get("command").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| serde_json::json!({"executable": input.get("executable"), "args": input.get("args")}).to_string());
        let wait = input
            .get("timeout")
            .and_then(Value::as_u64)
            .filter(|timeout| *timeout > 0)
            .map(Duration::from_millis);
        let job = shell
            .start_with_process(
                neurust_shell::Start {
                    session_id: context.session_id.clone(),
                    command: command.clone(),
                    workdir,
                    shell_program: String::new(),
                    shell_args: Vec::new(),
                    wait,
                },
                Box::new(process),
            )
            .await?;
        let mut output = ToolOutput {
            text: format!(
                "Started in the background as `{}`.\n\n`{command}` has NOT finished. Its output is being written as it happens. Read it with `shell` using id `{}`.",
                job.id, job.id
            ),
            ..ToolOutput::default()
        };
        output.metadata["sandbox_backend"] = Value::String(runner.backend_name().to_owned());
        Ok(output)
    }
}

/// Verify the controls established by the verified Bubblewrap/cgroup launch
/// before any worker request bytes are sent. Call this only after WorkspaceGrant,
/// the namespace plan, cgroup lease, gated process, and broker path are ready.
fn attach_verified_controls(output: &mut ToolOutput, attestation: &SandboxAttestation) {
    let mut metadata = match std::mem::replace(&mut output.metadata, Value::Null) {
        Value::Object(metadata) => metadata,
        _ => serde_json::Map::new(),
    };
    metadata.insert("verified_controls".to_owned(), attestation.verified_controls_snapshot());
    output.metadata = Value::Object(metadata);
}

fn sandbox_attestation_for_runner(request: &WorkerRequest, backend: &str) -> SandboxAttestation {
    let limits = WorkerLimits {
        memory_bytes: request.capabilities.memory_bytes,
        process_count: request.capabilities.process_count,
        timeout: Duration::from_millis(request.capabilities.timeout_ms),
        output_bytes: request.capabilities.output_bytes as usize,
    };
    let mut attestation =
        linux_lifetime_attestation(&request.capabilities, limits, &BTreeSet::new());
    attestation.backend_id = backend.to_owned();
    attestation
}

fn linux_lifetime_attestation(
    capabilities: &CapabilityManifest,
    limits: WorkerLimits,
    allowed_unavailable_controls: &BTreeSet<SandboxControl>,
) -> SandboxAttestation {
    let mut requirements = SandboxRequirements::for_capabilities(capabilities);
    requirements.allowed_unavailable_controls = allowed_unavailable_controls.clone();
    let network_control = if capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off
    {
        SandboxControl::UnrestrictedNetwork
    } else {
        match capabilities.network_scope {
            Some(neurust_core::permission::NetworkScope::DirectPublic) => {
                SandboxControl::DirectPublicNetwork
            }
            Some(neurust_core::permission::NetworkScope::PrivateOnly) => {
                SandboxControl::PrivateNetwork
            }
            Some(neurust_core::permission::NetworkScope::Unrestricted) => {
                SandboxControl::UnrestrictedNetwork
            }
            None | Some(neurust_core::permission::NetworkScope::BrokeredDestinations) => {
                SandboxControl::NoDirectNetwork
            }
        }
    };
    let mut controls = requirements.controls.clone();
    for unavailable in allowed_unavailable_controls {
        controls.remove(unavailable);
    }
    if allowed_unavailable_controls.contains(&SandboxControl::DirectPublicNetwork)
        || allowed_unavailable_controls.contains(&SandboxControl::PrivateNetwork)
    {
        controls.remove(&network_control);
        controls.insert(SandboxControl::UnrestrictedNetwork);
    }
    let mut attestation = SandboxAttestation::new(
        "linux.cgroup-v2-worker",
        controls,
        &requirements,
        limits.memory_bytes,
        limits.process_count,
        limits.timeout.as_millis().try_into().unwrap_or(u64::MAX),
        limits.output_bytes.try_into().unwrap_or(u32::MAX),
    );
    attestation.unavailable_controls = allowed_unavailable_controls.clone();
    attestation
}

/// Verify the exact call fence after broker activation and before dispatch.
#[cfg(target_os = "linux")]
async fn start_mcp_transport_with_runner(
    runner: &crate::sandbox_runner::SandboxRunner,
    config: neurust_mcp::McpServerConfig,
    workspace_root: &Path,
    host_cwd: &Path,
    default_timeout: Duration,
    program: PathBuf,
) -> Result<Box<dyn neurust_mcp::mcp::transport::Transport>, String> {
    let root = workspace_root.canonicalize().map_err(|error| error.to_string())?;
    let relative = host_cwd.strip_prefix(&root).map_err(|_| "MCP cwd is outside workspace")?;
    let mode = if runner.backend_name() == "noop" {
        zij_sandbox::SandboxMode::Off
    } else {
        zij_sandbox::SandboxMode::Enforce
    };
    let spec = zij_sandbox::SandboxSpec {
        mode,
        program: program.clone(),
        args: config
            .command
            .as_ref()
            .map(|command| command.iter().skip(1).cloned().collect())
            .unwrap_or_default(),
        workdir: if mode == zij_sandbox::SandboxMode::Off {
            host_cwd.to_path_buf()
        } else {
            PathBuf::from("/workspace").join(relative)
        },
        mount_workspace: false,
        limits: zij_sandbox::ResourceLimits {
            memory_bytes: config.memory_bytes,
            process_count: config.process_count,
            timeout: Some(Duration::from_millis(
                config.timeout_ms.unwrap_or(default_timeout.as_millis() as u64),
            )),
            output_bytes: Some(4 * 1024 * 1024),
        },
        ..zij_sandbox::SandboxSpec::new(program.clone(), host_cwd.to_path_buf())
    };
    let mounts = vec![zij_sandbox::MountSpec::host_bind(
        &program,
        &program,
        zij_sandbox::MountAccess::ReadOnly,
        "mcp-executable",
    )];
    let env = config
        .environment
        .into_iter()
        .map(|(key, value)| zij_sandbox::EnvDirective {
            key,
            value,
            sandbox_only: false,
            origin: "mcp-environment".into(),
        })
        .collect();
    let layers: Vec<Box<dyn zij_sandbox::SandboxLayer>> = vec![
        Box::new(zij_sandbox::WorkspaceLayer::new(root, zij_sandbox::MountAccess::ReadWrite)),
        Box::new(zij_sandbox::DeclarativeLayer {
            id: "mcp".into(),
            stage: zij_sandbox::LayerStage::Tool,
            mounts,
            env,
        }),
    ];
    let (_, child) = runner
        .spawn_with_layers(spec, layers, zij_sandbox::StdioConfig::Capture)
        .map_err(|error| error.to_string())?;
    let mut child = RunnerChild::from_std(child.into_inner())?;
    let stdin = child.stdin.take().ok_or_else(|| "MCP server stdin was not piped".to_owned())?;
    let stdout = child.stdout.take().ok_or_else(|| "MCP server stdout was not piped".to_owned())?;
    tokio::spawn(async move {
        if let Err(error) = child.wait().await {
            tracing::debug!(target: "zij::mcp", %error, "MCP server exited");
        }
    });
    Ok(Box::new(neurust_mcp::mcp::transport::StdioTransport::from_streams(
        stdout,
        stdin,
        config.command.unwrap_or_default().join(" "),
    )))
}

impl neurust_core::vcs::RepoStateProvider for LinuxSandboxExecutor {
    fn snapshot<'a>(
        &'a self,
        start: &'a Path,
        stop: &'a Path,
    ) -> BoxFuture<'a, neurust_core::vcs::RepoState> {
        Box::pin(async move {
            let status = self.git_status_output(stop, start).await;
            neurust_core::vcs::from_porcelain_v1_status_output(status.as_deref())
        })
    }
}

fn pin_shell_executables(
    request: &mut neurust_core::tool::worker::WorkerRequest,
) -> Result<Vec<PathBuf>, String> {
    if request.tool.id == zij_tools::tool::lsp::WORKER_ID {
        let executable = request
            .tool
            .config
            .get("executable")
            .and_then(Value::as_str)
            .ok_or_else(|| "LSP worker executable is missing".to_owned())?;
        let host_path = PathBuf::from(executable);
        if !host_path.is_absolute() {
            return Err("LSP server executable must be an absolute path".into());
        }
        let canonical = host_path
            .canonicalize()
            .map_err(|error| format!("cannot resolve LSP server executable: {error}"))?;
        if canonical != host_path || !canonical.is_file() {
            return Err("LSP server executable is not a canonical file".into());
        }
        if request.capabilities.sandbox_mode != neurust_core::permission::SandboxMode::Off {
            let mount = Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY).join("0");
            request.tool.config["executable"] = Value::String(mount.to_string_lossy().into_owned());
            return Ok(vec![canonical]);
        }
        return Ok(Vec::new());
    }
    if request.tool.id != zij_tools::worker::SHELL {
        return Ok(Vec::new());
    }
    let mut config = serde_json::from_value::<neurust_shell::ShellConfig>(
        request.tool.config.get("config").cloned().ok_or("shell worker config is missing")?,
    )
    .map_err(|error| format!("invalid shell worker config: {error}"))?;

    let mut pinned = Vec::new();
    if let Some(value) = request.input.get("executable") {
        let executable =
            value.as_str().ok_or_else(|| "shell executable must be an absolute path".to_owned())?;
        let host_path = PathBuf::from(executable);
        if !host_path.is_absolute() {
            return Err("shell executable must be an absolute path".to_owned());
        }
        let canonical = host_path
            .canonicalize()
            .map_err(|error| format!("cannot resolve shell executable {executable}: {error}"))?;
        if canonical != host_path {
            return Err("shell executable must use its canonical absolute path".to_owned());
        }
        if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
            request.input["executable"] =
                serde_json::Value::String(canonical.to_string_lossy().into_owned());
        } else {
            let mount =
                Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY).join(pinned.len().to_string());
            pinned.push(canonical);
            request.input["executable"] =
                serde_json::Value::String(mount.to_string_lossy().into_owned());
        }
    }

    if let Some(configured) = config.path.as_deref() {
        let path = Path::new(configured);
        if path.is_absolute() {
            let canonical = path.canonicalize().map_err(|error| {
                format!("cannot resolve configured shell {}: {error}", path.display())
            })?;
            if request.capabilities.sandbox_mode == neurust_core::permission::SandboxMode::Off {
                config.path = Some(canonical.to_string_lossy().into_owned());
            } else {
                let mount = Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY)
                    .join(pinned.len().to_string());
                pinned.push(canonical);
                config.path = Some(mount.to_string_lossy().into_owned());
            }
        } else if path.components().count() != 1
            || path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(
                "configured shell must be an absolute path or a runtime executable name".into()
            );
        }
    }
    request.tool.config = serde_json::json!({"config": config});
    Ok(pinned)
}

fn worker_entrypoint(worker_id: &str) -> &'static str {
    match worker_id {
        zij_tools::tool::browser::WORKER_ID => "__browser_worker",
        zij_tools::tool::lsp::WORKER_ID => "__lsp_worker",
        _ => "__worker",
    }
}

fn pin_formatter_executable(
    request: &mut WorkerRequest,
    workspace_root: &Path,
) -> Result<Vec<PathBuf>, String> {
    if request.tool.id != zij_tools::worker::FORMATTER {
        return Err("formatter executable pinning requires a formatter worker".to_owned());
    }
    let mut config = serde_json::from_value::<neurust_core::config::FormatterConfig>(
        request.tool.config.get("config").cloned().ok_or("formatter config is missing")?,
    )
    .map_err(|error| format!("invalid formatter worker config: {error}"))?;
    let relative = request
        .input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "formatter worker target is missing".to_owned())?;
    let target = workspace_root.join(relative);
    let Some(plan) = zij_tools::tool::formatter::for_path(&config, &target) else {
        return Ok(Vec::new());
    };
    let Some(entry) = config.entry(plan.name) else { return Ok(Vec::new()) };
    let Some(command) = entry.command.as_ref() else { return Ok(Vec::new()) };
    let Some(program) = command.first() else {
        return Err("configured formatter command is empty".to_owned());
    };
    let program_path = Path::new(program);
    let candidate = if program_path.is_absolute() {
        program_path.to_path_buf()
    } else if program_path.components().count() > 1 {
        workspace_root.join(program_path)
    } else {
        let search_path = entry
            .environment
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok())
            .ok_or_else(|| "configured formatter PATH is unavailable".to_owned())?;
        std::env::split_paths(&search_path)
            .map(|directory| directory.join(program_path))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| format!("cannot find configured formatter executable {program}"))?
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|error| format!("cannot resolve configured formatter executable: {error}"))?;
    if !program_path.is_absolute()
        && program_path.components().count() > 1
        && !canonical.starts_with(workspace_root)
    {
        return Err("relative formatter executable resolves outside the workspace".to_owned());
    }
    let mount = Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY).join("0");
    if let neurust_core::config::FormatterConfig::Named(ref mut entries) = config {
        let command = entries
            .get_mut(plan.name)
            .and_then(|entry| entry.command.as_mut())
            .ok_or_else(|| "configured formatter command disappeared".to_owned())?;
        let program = command
            .first_mut()
            .ok_or_else(|| "configured formatter command is empty".to_owned())?;
        *program = mount.to_string_lossy().into_owned();
    }
    request.tool.config = serde_json::json!({"config": config});
    Ok(vec![canonical])
}

struct RunnerShellJob {
    child: Option<RunnerChild>,
}

impl neurust_shell::BackgroundProcess for RunnerShellJob {
    fn take_stdout(&mut self) -> Option<Box<dyn AsyncRead + Send + Unpin>> {
        self.child.as_mut()?.stdout.take().map(|pipe| Box::new(pipe) as _)
    }

    fn take_stderr(&mut self) -> Option<Box<dyn AsyncRead + Send + Unpin>> {
        self.child.as_mut()?.stderr.take().map(|pipe| Box::new(pipe) as _)
    }

    fn wait(&mut self) -> BoxFuture<'_, Result<Option<i32>, String>> {
        Box::pin(async move {
            let Some(mut child) = self.child.take() else { return Ok(None) };
            child.wait().await.map(|status| status.code())
        })
    }

    fn terminate(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if let Some(child) = self.child.as_mut() {
                child.kill().await?;
            }
            Ok(())
        })
    }
}

impl ToolExecutor for LinuxSandboxExecutor {
    fn execute<'a>(
        &'a self,
        tool: Arc<ToolRegistration>,
        context: &'a ToolContext,
        input: Value,
        capabilities: ToolExecutionCapabilities,
    ) -> BoxFuture<'a, neurust_core::Result<ToolOutput>> {
        Box::pin(async move {
            match execution_route(tool.as_ref(), &input) {
                ToolExecutionRoute::DaemonService => {
                    return tool.execute(context, input, capabilities).await;
                }
                ToolExecutionRoute::Reject => {
                    return Err(Error::tool(
                        tool.name(),
                        "has no verified isolated worker contract",
                    ));
                }
                ToolExecutionRoute::Worker => {}
            }
            self.execute_worker(tool.clone(), context, input, capabilities)
                .await
                .map_err(|error| Error::tool(tool.name(), error))
        })
    }

    fn close_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, neurust_core::Result<()>> {
        Box::pin(async move {
            self.stop_lsp_workers(Some(session_id))
                .await
                .map_err(|error| Error::tool("sandbox", error))
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, neurust_core::Result<()>> {
        Box::pin(async move {
            self.stop_lsp_workers(None).await.map_err(|error| Error::tool("sandbox", error))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn user_worker_accepts_only_a_directory_owned_by_its_effective_user() {
        use std::os::unix::fs::MetadataExt;

        let directory = tempfile::tempdir().expect("workspace fixture");
        let metadata = std::fs::metadata(directory.path()).expect("workspace metadata");
        let owner = metadata.uid();

        assert_eq!(
            LinuxSandboxExecutor::validate_user_workspace_owner(directory.path(), owner)
                .expect("owned workspace"),
            directory.path().canonicalize().expect("canonical workspace")
        );
        assert!(
            LinuxSandboxExecutor::validate_user_workspace_owner(
                directory.path(),
                owner.wrapping_add(1)
            )
            .unwrap_err()
            .contains("owned by the helper user")
        );

        let file = directory.path().join("file");
        std::fs::write(&file, "file").expect("workspace file");
        assert!(LinuxSandboxExecutor::validate_user_workspace_owner(&file, owner).is_err());
    }

    #[cfg(target_os = "linux")]
    fn assert_git_command_succeeds(mut command: std::process::Command) {
        let output = command.output().expect("start Git fixture command");
        assert!(
            output.status.success(),
            "Git fixture command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires verified Bubblewrap and delegated cgroup v2 controllers"]
    async fn sandboxed_repo_context_cannot_read_external_worktree_gitdir() {
        let directory = tempfile::tempdir().expect("temporary root");
        let workspace = directory.path().join("workspace");
        let mut initialize = std::process::Command::new("git");
        initialize.args(["init", "--quiet", "--initial-branch=inside-workspace"]);
        initialize.arg(&workspace);
        assert_git_command_succeeds(initialize);

        let mut commit = std::process::Command::new("git");
        commit.arg("-C").arg(&workspace).args([
            "-c",
            "user.name=Zij Agent test",
            "-c",
            "user.email=zij@example.invalid",
            "commit",
            "--allow-empty",
            "--message=base",
        ]);
        assert_git_command_succeeds(commit);
        std::fs::write(workspace.join("change.txt"), "untracked\n")
            .expect("create untracked workspace file");

        let executor = LinuxSandboxExecutor::new();
        let inside =
            neurust_core::vcs::RepoStateProvider::snapshot(&executor, &workspace, &workspace).await;
        assert!(inside.is_repo);
        assert_eq!(inside.branch.as_deref(), Some("inside-workspace"));
        assert_eq!(inside.changed_total, 1);

        let common_repo = directory.path().join("common-repo");
        let mut initialize_common = std::process::Command::new("git");
        initialize_common.args(["init", "--quiet", "--initial-branch=main"]);
        initialize_common.arg(&common_repo);
        assert_git_command_succeeds(initialize_common);

        let mut commit_common = std::process::Command::new("git");
        commit_common.arg("-C").arg(&common_repo).args([
            "-c",
            "user.name=Zij Agent test",
            "-c",
            "user.email=zij@example.invalid",
            "commit",
            "--allow-empty",
            "--message=base",
        ]);
        assert_git_command_succeeds(commit_common);

        let external_worktree = directory.path().join("external-worktree");
        let mut add_worktree = std::process::Command::new("git");
        add_worktree
            .arg("-C")
            .arg(&common_repo)
            .args(["worktree", "add", "--quiet", "-b", "external-worktree"])
            .arg(&external_worktree);
        assert_git_command_succeeds(add_worktree);

        let external = neurust_core::vcs::RepoStateProvider::snapshot(
            &executor,
            &external_worktree,
            &external_worktree,
        )
        .await;
        assert!(!external.is_repo, "external Git metadata must stay outside the sandbox");
        assert!(external.summary(5).is_none());
    }

    fn shell_request(
        input: Value,
        path: Option<String>,
    ) -> neurust_core::tool::worker::WorkerRequest {
        use neurust_core::tool::worker::{
            CapabilityManifest, DefaultResourceLimits, PROTOCOL_VERSION, WorkerRequest, WorkerSpec,
            WorkspaceAccess,
        };
        WorkerRequest {
            protocol: PROTOCOL_VERSION,
            execution_id: "exec_pin".into(),
            fence_generation: 1,
            session_id: "ses_pin".into(),
            call_id: "call_pin".into(),
            tool: WorkerSpec::new(
                zij_tools::worker::SHELL,
                serde_json::json!({
                    "config": neurust_shell::ShellConfig { path, ..Default::default() }
                }),
                WorkspaceAccess::ReadWrite,
                DefaultResourceLimits {
                    memory_bytes: 4 * 1024 * 1024 * 1024,
                    process_count: 128,
                    output_bytes: 1024 * 1024,
                },
                120_000,
                600_000,
            ),
            input,
            policy_generation: 1,
            capabilities: CapabilityManifest {
                workspace: WorkspaceAccess::ReadWrite,
                sandbox_mode: neurust_core::permission::SandboxMode::Secure,
                network_scope: None,
                workspace_origin: None,
                external_workspace_roots: Vec::new(),
                sensitive_read_paths: Vec::new(),
                allow_hardlink_writes: false,
                egress: Vec::new(),
                timeout_ms: 30_000,
                memory_bytes: 256 * 1024 * 1024,
                process_count: 1,
                output_bytes: 64 * 1024,
            },
        }
    }

    #[test]
    fn shell_executables_are_rewritten_to_host_owned_paths() {
        let executable = std::env::current_exe()
            .expect("test executable")
            .canonicalize()
            .expect("canonical test executable");
        let mut request = shell_request(
            serde_json::json!({"executable": executable.to_string_lossy(), "args": []}),
            None,
        );

        let pinned = pin_shell_executables(&mut request).expect("canonical executable is pinned");
        assert_eq!(pinned, [executable]);
        assert_eq!(
            request.input["executable"],
            Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY)
                .join("0")
                .to_string_lossy()
                .as_ref()
        );
    }

    #[test]
    fn shell_rejects_noncanonical_or_relative_structured_executables() {
        let mut relative =
            shell_request(serde_json::json!({"executable": "git", "args": []}), None);
        assert!(pin_shell_executables(&mut relative).unwrap_err().contains("absolute path"));

        let executable = std::env::current_exe().expect("test executable");
        let parent = executable.parent().expect("test executable directory");
        let noncanonical = parent
            .join("..")
            .join(parent.file_name().expect("executable directory name"))
            .join(executable.file_name().expect("test executable name"));
        let mut request = shell_request(
            serde_json::json!({"executable": noncanonical.to_string_lossy(), "args": []}),
            None,
        );
        assert!(pin_shell_executables(&mut request).unwrap_err().contains("canonical"));
    }

    #[test]
    #[test]
    fn configured_formatter_executables_are_pinned_and_rewritten() {
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::write(workspace.path().join("rustfmt.toml"), "").expect("formatter marker");
        std::fs::write(workspace.path().join("main.rs"), "fn main() {}\n").expect("source");
        let executable = std::env::current_exe()
            .expect("test executable")
            .canonicalize()
            .expect("canonical executable");
        let config =
            neurust_core::config::FormatterConfig::Named(std::collections::BTreeMap::from([(
                "rustfmt".to_owned(),
                neurust_core::config::FormatterEntry {
                    command: Some(vec![executable.to_string_lossy().into_owned(), "$FILE".into()]),
                    ..Default::default()
                },
            )]));
        let mut request = WorkerRequest {
            protocol: PROTOCOL_VERSION,
            execution_id: "fmt_pin".into(),
            fence_generation: 1,
            session_id: "session".into(),
            call_id: "call".into(),
            tool: zij_tools::worker::spec(
                zij_tools::worker::FORMATTER,
                serde_json::json!({"config": config}),
                WorkspaceAccess::TargetWrite,
                512 * 1024 * 1024,
                16,
                2 * 1024 * 1024,
                30_000,
                120_000,
            ),
            input: serde_json::json!({"path": "main.rs", "bom": false}),
            policy_generation: 1,
            capabilities: CapabilityManifest {
                workspace: WorkspaceAccess::TargetWrite,
                sandbox_mode: neurust_core::permission::SandboxMode::Secure,
                network_scope: None,
                workspace_origin: Some(workspace.path().to_path_buf()),
                external_workspace_roots: Vec::new(),
                sensitive_read_paths: Vec::new(),
                allow_hardlink_writes: false,
                egress: Vec::new(),
                timeout_ms: 30_000,
                memory_bytes: 512 * 1024 * 1024,
                process_count: 16,
                output_bytes: 2 * 1024 * 1024,
            },
        };

        assert_eq!(pin_formatter_executable(&mut request, workspace.path()).unwrap(), [executable]);
        let config: neurust_core::config::FormatterConfig =
            serde_json::from_value(request.tool.config["config"].clone())
                .expect("formatter config retained");
        let neurust_core::config::FormatterConfig::Named(entries) = config else {
            panic!("named formatter config retained");
        };
        assert_eq!(
            entries["rustfmt"].command.as_ref().unwrap()[0],
            Path::new(zij_sandbox_linux::EXECUTABLES_DIRECTORY).join("0").to_string_lossy()
        );
    }

    #[test]
    fn formatter_metadata_replaces_the_diff_after_with_formatted_text() {
        let directory = tempfile::tempdir().expect("workspace");
        let target = directory.path().join("main.rs");
        std::fs::write(&target, "fn main(){}\n").expect("target");
        let mut output = ToolOutput {
            metadata: serde_json::json!({
                "absolutePath": target.to_string_lossy(),
                "after": "fn main(){}\n",
                "formatted": null,
            }),
            ..ToolOutput::default()
        };

        LinuxSandboxExecutor::apply_formatter_metadata(
            &mut output,
            &[(target, "rustfmt".into(), "\u{feff}fn main() {}\n".into())],
        );

        assert_eq!(output.metadata["after"], "fn main() {}\n");
        assert_eq!(output.metadata["formatted"], "rustfmt");
        assert!(output.text.contains("Reformatted by rustfmt"));
    }
}
