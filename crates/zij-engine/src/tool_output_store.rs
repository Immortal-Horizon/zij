//! Session-scoped retention for oversized tool results.

use neurust_core::tool::ToolOutputStore;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;
const SESSION_QUOTA_BYTES: u64 = 128 * 1024 * 1024;
const SCHEME: &str = "zij-output://";

/// Private daemon-owned result files, partitioned by session identity.
pub struct SessionOutputStore {
    root: PathBuf,
    lock: Mutex<()>,
}

impl SessionOutputStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        std::fs::create_dir_all(&root)
            .map_err(|error| format!("cannot create tool-output directory: {error}"))?;
        set_private_directory(&root)?;
        Ok(Self { root, lock: Mutex::new(()) })
    }

    fn session_dir(&self, session_id: &str) -> PathBuf {
        let digest = Sha256::digest(session_id.as_bytes());
        self.root.join(hex(&digest))
    }

    fn path_for_reference(&self, session_id: &str, reference: &str) -> Option<PathBuf> {
        let id = reference.strip_prefix(SCHEME)?;
        if id.len() != 36 || !id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-') {
            return None;
        }
        Some(self.session_dir(session_id).join(format!("{id}.txt")))
    }

    fn sweep_session(&self, directory: &Path) -> Result<u64, String> {
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(format!("cannot inspect retained tool output: {error}")),
        };
        let mut retained = 0_u64;
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("cannot inspect retained output: {error}"))?;
            let metadata = entry
                .metadata()
                .map_err(|error| format!("cannot inspect retained output: {error}"))?;
            if !metadata.is_file() {
                continue;
            }
            let expired = metadata
                .modified()
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age| age > RETENTION);
            if expired {
                std::fs::remove_file(entry.path())
                    .map_err(|error| format!("cannot expire retained output: {error}"))?;
            } else {
                retained = retained.saturating_add(metadata.len());
            }
        }
        Ok(retained)
    }
}

impl ToolOutputStore for SessionOutputStore {
    fn store(&self, session_id: &str, _call_id: &str, text: &str) -> Result<String, String> {
        if text.len() > MAX_RESULT_BYTES {
            return Err(format!(
                "tool output exceeds the {} MiB retention limit",
                MAX_RESULT_BYTES / (1024 * 1024)
            ));
        }
        let _guard = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = self.session_dir(session_id);
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("cannot create session output directory: {error}"))?;
        set_private_directory(&directory)?;
        let retained = self.sweep_session(&directory)?;
        if retained.saturating_add(text.len() as u64) > SESSION_QUOTA_BYTES {
            return Err("session tool-output retention quota is full".to_string());
        }

        let id = uuid::Uuid::new_v4().to_string();
        let path = directory.join(format!("{id}.txt"));
        let temporary = directory.join(format!(".{id}.tmp"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|error| format!("cannot retain tool output: {error}"))?;
        if let Err(error) = file.write_all(text.as_bytes()).and_then(|()| file.sync_all()) {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!("cannot persist tool output: {error}"));
        }
        drop(file);
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!("cannot publish tool output: {error}"));
        }
        Ok(format!("{SCHEME}{id}"))
    }

    fn read(&self, session_id: &str, reference: &str) -> Result<Option<String>, String> {
        let Some(path) = self.path_for_reference(session_id, reference) else {
            return Ok(None);
        };
        let _guard = self.lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot inspect retained tool output: {error}")),
        };
        let expired = metadata
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > RETENTION);
        if expired {
            std::fs::remove_file(&path)
                .map_err(|error| format!("cannot expire retained output: {error}"))?;
            return Ok(None);
        }
        if metadata.len() > MAX_RESULT_BYTES as u64 {
            return Err("retained tool output exceeds the read limit".to_string());
        }
        std::fs::read_to_string(path)
            .map(Some)
            .map_err(|error| format!("cannot read retained tool output: {error}"))
    }
}

fn set_private_directory(_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("cannot protect tool-output directory: {error}"))?;
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::BoxFuture;
    use neurust_core::bus::Bus;
    use neurust_core::config::Config;
    use neurust_core::memory;
    use neurust_core::permission::{Mode, Permissions};
    use neurust_core::provider::{
        ChatRequest, FinishReason, ProviderBackend, ProviderSettings, ProviderStream, StreamEvent,
    };
    use neurust_core::session::{CreateOptions, PromptInput, SessionManager};
    use neurust_core::tool::{
        ToolContext, ToolExecutionCapabilities, ToolExecutor, ToolOutput, ToolRegistration,
    };
    use neurust_core::{Catalog, ModelRef};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zij_tools::tool::{ZijToolDefinition, read::ReadTool};

    struct ReadOnlyTestExecutor;

    impl ToolExecutor for ReadOnlyTestExecutor {
        fn execute<'a>(
            &'a self,
            tool: Arc<ToolRegistration>,
            context: &'a ToolContext,
            input: serde_json::Value,
            capabilities: ToolExecutionCapabilities,
        ) -> BoxFuture<'a, neurust_core::error::Result<ToolOutput>> {
            Box::pin(async move { tool.execute(context, input, capabilities).await })
        }
    }

    struct SpillRoundTripProvider {
        calls: AtomicUsize,
        visible_tool_reply: std::sync::Mutex<Option<String>>,
    }

    impl ProviderBackend for SpillRoundTripProvider {
        fn catalog(&self) -> &Catalog {
            Catalog::bundled()
        }

        fn default_model(&self, _settings: &ProviderSettings) -> Option<ModelRef> {
            ModelRef::parse("local/spill-test")
        }

        fn stream<'a>(
            &'a self,
            _model: &'a ModelRef,
            request: &'a ChatRequest,
        ) -> BoxFuture<'a, neurust_core::provider::Result<ProviderStream>> {
            let index = self.calls.fetch_add(1, Ordering::SeqCst);
            if index > 0 {
                *self.visible_tool_reply.lock().unwrap() = Some(format!("{:?}", request.messages));
            }
            Box::pin(async move {
                let events: Vec<neurust_core::provider::Result<StreamEvent>> = if index == 0 {
                    vec![
                        Ok(StreamEvent::ToolCallStart {
                            index: 0,
                            id: "read-large-output".to_owned(),
                            name: "read".to_owned(),
                        }),
                        Ok(StreamEvent::ToolCallDelta {
                            index: 0,
                            json: r#"{"path":"large.txt"}"#.to_owned(),
                        }),
                        Ok(StreamEvent::ToolCallEnd { index: 0 }),
                        Ok(StreamEvent::StepFinish {
                            usage: None,
                            finish: Some(FinishReason::ToolCalls),
                        }),
                    ]
                } else {
                    vec![
                        Ok(StreamEvent::TextDelta("The output reference is available.".to_owned())),
                        Ok(StreamEvent::StepFinish {
                            usage: None,
                            finish: Some(FinishReason::Stop),
                        }),
                    ]
                };
                Ok(Box::pin(futures_util::stream::iter(events)) as ProviderStream)
            })
        }
    }

    #[test]
    fn references_are_scoped_to_the_session_and_are_opaque() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionOutputStore::new(root.path().join("output")).unwrap();
        let reference = store.store("session-a", "call-a", "large result").unwrap();
        assert!(reference.starts_with(SCHEME));
        assert_eq!(store.read("session-a", &reference).unwrap().as_deref(), Some("large result"));
        assert_eq!(store.read("session-b", &reference).unwrap(), None);
        assert_eq!(store.read("session-a", "zij-output://../other").unwrap(), None);
    }

    #[test]
    fn expired_references_are_removed_and_rejected() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionOutputStore::new(root.path().join("output")).unwrap();
        let reference = store.store("session-a", "call-a", "large result").unwrap();
        let path =
            store.path_for_reference("session-a", &reference).expect("stored reference has a path");
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(SystemTime::now() - RETENTION - Duration::from_secs(1)),
        )
        .unwrap();

        assert_eq!(store.read("session-a", &reference).unwrap(), None);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn retained_output_can_be_read_through_the_tool_context() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionOutputStore::new(root.path().join("output")).unwrap());
        let body = "needle\n".repeat(20_000);
        let reference = store.store("session-a", "call-a", &body).unwrap();
        let context = ToolContext {
            workspace_fs: None,
            output_store: Some(store),
            identity: Arc::new(neurust_core::identity::Identity::anonymous()),
            session_id: "session-a".into(),
            message_id: "message-a".into(),
            call_id: "call-read".into(),
            agent: neurust_core::agent::Agent::fallback(),
            cwd: root.path().to_path_buf(),
            workspace_root: root.path().to_path_buf(),
            bus: neurust_core::bus::Bus::new(4),
            permissions: None,
            subagent: None,
            interaction: None,
            interrupt: None,
        };

        let result = ReadTool
            .execute(&context, serde_json::json!({"path": reference}))
            .await
            .expect("retained output should be readable by reference");

        assert_eq!(result.text, body);
        assert_eq!(result.metadata["kind"], "retained_tool_output");
    }

    #[tokio::test]
    async fn neurust_spill_reference_round_trips_through_zij_store_and_read_tool() {
        let root = tempfile::tempdir().unwrap();
        let source = (0..1000)
            .map(|index| format!("line-{index:04}-{}", "x".repeat(40)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(root.path().join("large.txt"), &source).unwrap();

        let output_store = Arc::new(SessionOutputStore::new(root.path().join("retained")).unwrap());
        let config = Arc::new(Config::default());
        let memory_store = Arc::new(neurust_core::memory::Memory::new());
        let storage = memory::storage(&memory_store);
        let bus = Bus::with_log(64, storage.log().clone());
        let permissions = Arc::new(Permissions::new(
            &config,
            "project-spill-test",
            &root.path().to_string_lossy(),
            Mode::Bypass,
            bus.clone(),
            storage.permissions().clone(),
        ));
        let provider = Arc::new(SpillRoundTripProvider {
            calls: AtomicUsize::new(0),
            visible_tool_reply: std::sync::Mutex::new(None),
        });
        let manager = SessionManager::new(
            Arc::clone(&config),
            Arc::clone(&storage),
            bus.clone(),
            provider.clone(),
            Arc::new(zij_tools::builtin()),
            permissions,
            root.path().to_path_buf(),
            root.path().to_path_buf(),
            Arc::new(neurust_core::identity::Identity::anonymous()),
        )
        .with_tool_output_store(output_store.clone())
        .with_tool_executor(Arc::new(ReadOnlyTestExecutor));

        let session = manager.create(CreateOptions::default()).await.unwrap();
        let mut events = bus.subscribe();
        manager.prompt(&session.id, PromptInput::new("read the large output")).await.unwrap();
        let terminal = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.session_id.as_deref() == Some(&session.id)
                    && event.kind == neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED
                {
                    break event;
                }
                if event.session_id.as_deref() == Some(&session.id)
                    && event.kind == neurust_core::bus::kind::SESSION_EXECUTION_FAILED
                {
                    panic!("spill round-trip turn failed: {}", event.data);
                }
            }
        })
        .await
        .expect("tool round-trip turn completes");
        assert_eq!(terminal.kind, neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED);

        let visible = provider
            .visible_tool_reply
            .lock()
            .unwrap()
            .clone()
            .expect("the model receives the tool result on the next step");
        let start = visible.find(SCHEME).expect("model-visible output contains the Zij reference");
        let id: String = visible[start + SCHEME.len()..]
            .chars()
            .take_while(|character| character.is_ascii_hexdigit() || *character == '-')
            .collect();
        let reference = format!("{SCHEME}{id}");
        assert!(reference.starts_with(SCHEME));
        assert!(
            output_store.read(&session.id, &reference).unwrap().is_some(),
            "model-visible reference did not resolve: {reference}"
        );

        let context = ToolContext {
            workspace_fs: None,
            output_store: Some(output_store.clone()),
            identity: Arc::new(neurust_core::identity::Identity::anonymous()),
            session_id: session.id,
            message_id: "message-read-spill".into(),
            call_id: "call-read-spill".into(),
            agent: neurust_core::agent::Agent::fallback(),
            cwd: root.path().to_path_buf(),
            workspace_root: root.path().to_path_buf(),
            bus,
            permissions: None,
            subagent: None,
            interaction: None,
            interrupt: None,
        };
        let retrieved = ReadTool
            .execute(&context, serde_json::json!({"path": reference}))
            .await
            .expect("the model-visible opaque reference resolves through Zij's read tool");

        let expected = source
            .lines()
            .enumerate()
            .map(|(index, line)| format!("{}: {line}", index + 1))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(retrieved.text, expected);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn rejected_retained_reference_does_not_fall_back_to_workspace_paths() {
        let root = tempfile::tempdir().unwrap();
        let context = ToolContext {
            workspace_fs: None,
            output_store: Some(Arc::new(
                SessionOutputStore::new(root.path().join("output")).unwrap(),
            )),
            identity: Arc::new(neurust_core::identity::Identity::anonymous()),
            session_id: "session-a".into(),
            message_id: "message-a".into(),
            call_id: "call-read".into(),
            agent: neurust_core::agent::Agent::fallback(),
            cwd: root.path().to_path_buf(),
            workspace_root: root.path().to_path_buf(),
            bus: neurust_core::bus::Bus::new(4),
            permissions: None,
            subagent: None,
            interaction: None,
            interrupt: None,
        };

        let error = ReadTool
            .execute(
                &context,
                serde_json::json!({
                    "path": "zij-output://00000000-0000-0000-0000-000000000000"
                }),
            )
            .await
            .expect_err("unknown retained references must be rejected");

        assert!(error.to_string().contains("not found or expired"));
    }
}
