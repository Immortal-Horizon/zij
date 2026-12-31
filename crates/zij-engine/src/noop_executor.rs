//! Explicit host execution route for platforms without filesystem sandboxing.

use futures_util::future::BoxFuture;
use neurust_core::error::Error;
use neurust_core::tool::{
    ToolContext, ToolExecutionCapabilities, ToolExecutor, ToolOutput, ToolRegistration,
};
use serde_json::Value;
use std::sync::Arc;
use zij_sandbox::worker_sandbox::{ToolExecutionRoute, execution_route};

pub(crate) struct NoopSandboxExecutor {
    deficiency: &'static str,
}

impl NoopSandboxExecutor {
    pub(crate) const fn new(deficiency: &'static str) -> Self {
        Self { deficiency }
    }
}

impl ToolExecutor for NoopSandboxExecutor {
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
            let mut metadata = match std::mem::replace(&mut output.metadata, Value::Null) {
                Value::Object(metadata) => metadata,
                _ => serde_json::Map::new(),
            };
            metadata.insert("sandbox_backend".into(), Value::String("noop".into()));
            metadata.insert("sandbox_deficiency".into(), Value::String(self.deficiency.to_owned()));
            output.metadata = Value::Object(metadata);
            Ok(output)
        })
    }
}
