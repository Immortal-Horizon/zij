//! Windows execution route.
//!
//! Windows filesystem sandboxing is intentionally deferred. The active route
//! uses the composable noop backend, keeps tool behavior functional, and
//! reports the missing filesystem isolation in every worker result.

use futures_util::future::BoxFuture;
use neurust_core::error::Error;
use neurust_core::tool::{
    ToolContext, ToolExecutionCapabilities, ToolExecutor, ToolOutput, ToolRegistration,
};
use serde_json::Value;
use std::sync::Arc;
use zij_sandbox::worker_sandbox::{ToolExecutionRoute, execution_route};

const DEFICIENCY: &str = "Sandboxed filesystem isolation is a known deficiency on Windows and will be addressed in a future release; running via noop backend.";

pub struct WindowsSandboxExecutor;

impl WindowsSandboxExecutor {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn with_worker_executable(self, _executable: impl Into<std::path::PathBuf>) -> Self {
        self
    }
}

impl Default for WindowsSandboxExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolExecutor for WindowsSandboxExecutor {
    fn execute<'a>(
        &'a self,
        tool: Arc<ToolRegistration>,
        context: &'a ToolContext,
        input: Value,
        capabilities: ToolExecutionCapabilities,
    ) -> BoxFuture<'a, neurust_core::Result<ToolOutput>> {
        Box::pin(async move {
            match execution_route(tool.as_ref(), &input) {
                ToolExecutionRoute::Reject => {
                    return Err(Error::tool(tool.name(), "has no isolated worker contract"));
                }
                ToolExecutionRoute::DaemonService | ToolExecutionRoute::Worker => {}
            }
            zij_sandbox::worker_sandbox::verify_hardlink_write_snapshot(
                tool.as_ref(),
                context,
                &input,
                &capabilities,
            )
            .map_err(|error| Error::tool(tool.name(), error))?;
            let mut output = tool.execute(context, input, capabilities).await?;
            attach_deficiency(&mut output);
            Ok(output)
        })
    }
}

fn attach_deficiency(output: &mut ToolOutput) {
    let mut metadata = match std::mem::replace(&mut output.metadata, Value::Null) {
        Value::Object(metadata) => metadata,
        _ => serde_json::Map::new(),
    };
    metadata.insert("sandbox_backend".into(), Value::String("noop".into()));
    metadata.insert("sandbox_deficiency".into(), Value::String(DEFICIENCY.into()));
    output.metadata = Value::Object(metadata);
}
