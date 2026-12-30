use neurust_core::tool::ToolOutput;
use neurust_core::tool::worker::{
    PROTOCOL_VERSION, WorkerFailureKind, WorkerOutcome, WorkerRequest, WorkerResponse,
    WorkspaceAccess,
};
use neurust_worker::{read_request, write_response};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{stdin, stdout};

const WORKER_ID: &str = "zij.browser";
const MAX_TOOL_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserInput {
    url: String,
    #[serde(default = "default_method")]
    method: String,
    body: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    timeout: Option<u64>,
    max_text_bytes: Option<usize>,
}

fn default_method() -> String {
    "GET".to_owned()
}

/// Runs the one-shot Servo worker over the daemon's bounded worker protocol.
/// The selected OS sandbox owns filesystem isolation; network requests are
/// direct and intentionally include loopback.
pub async fn run_stdio() -> Result<(), String> {
    let mut input = stdin();
    let request = read_request(&mut input).await?;
    let response = run_request(&request).await;
    let mut output = stdout();
    write_response(&mut output, &request, &response).await
}

async fn run_request(request: &WorkerRequest) -> WorkerResponse {
    let result = run_browser_request(request).await;
    WorkerResponse {
        protocol: PROTOCOL_VERSION,
        execution_id: request.execution_id.clone(),
        fence_generation: request.fence_generation,
        call_id: request.call_id.clone(),
        outcome: match result {
            Ok(output) => WorkerOutcome::Completed { output },
            Err((kind, message)) => WorkerOutcome::Failed { kind, message },
        },
    }
}

async fn run_browser_request(
    request: &WorkerRequest,
) -> Result<ToolOutput, (WorkerFailureKind, String)> {
    if request.tool.id != WORKER_ID {
        return Err((
            WorkerFailureKind::Setup,
            "browser worker received an unknown worker ID".into(),
        ));
    }
    if !request.tool.config.is_null() {
        return Err((
            WorkerFailureKind::Setup,
            "browser worker does not accept configuration".into(),
        ));
    }
    if request.capabilities.workspace != WorkspaceAccess::None {
        return Err((
            WorkerFailureKind::Setup,
            "browser worker must not receive workspace access".into(),
        ));
    }
    let parsed: BrowserInput = serde_json::from_value(request.input.clone()).map_err(|error| {
        (WorkerFailureKind::Setup, format!("browser input is invalid: {error}"))
    })?;
    let timeout_ms = parsed.timeout.unwrap_or(30_000.min(request.capabilities.timeout_ms));
    if timeout_ms < 1_000 || timeout_ms > request.capabilities.timeout_ms {
        return Err((
            WorkerFailureKind::Setup,
            "browser timeout exceeds the admitted worker limit".into(),
        ));
    }
    let max_text_bytes = parsed.max_text_bytes.unwrap_or(MAX_TOOL_TEXT_BYTES);
    if !(1..=MAX_TOOL_TEXT_BYTES).contains(&max_text_bytes) {
        return Err((
            WorkerFailureKind::Setup,
            format!("max_text_bytes must be between 1 and {MAX_TOOL_TEXT_BYTES}"),
        ));
    }
    let browser_request = zij_browser::BrowserRequest {
        url: parsed.url,
        method: parsed.method.clone(),
        body: parsed.body.clone(),
        timeout_ms,
        max_text_bytes,
    };
    browser_request.validate().map_err(|error| (WorkerFailureKind::Setup, error))?;

    if parsed.method != "GET" || parsed.body.is_some() || !parsed.headers.is_empty() {
        if parsed.headers.len() > 64 {
            return Err((WorkerFailureKind::Setup, "too many browser request headers".into()));
        }
        let raw = zij_browser::ResourceRequest {
            url: browser_request.url.clone(),
            method: parsed.method,
            headers: parsed.headers.into_iter().collect(),
            body: browser_request.body.unwrap_or_default().into_bytes(),
            redirect_index: 0,
        };
        let response = tokio::task::spawn_blocking(move || {
            let mut client =
                zij_browser::DirectResourceBroker::new(Duration::from_millis(timeout_ms))?;
            zij_browser::request_raw(raw, &mut client)
        })
        .await
        .map_err(|error| (WorkerFailureKind::Tool, error.to_string()))?
        .map_err(|error| (WorkerFailureKind::Tool, error))?;
        let mut body = String::from_utf8_lossy(&response.body).into_owned();
        truncate_utf8(&mut body, max_text_bytes);
        return Ok(ToolOutput {
            text: format!(
                "URL: {}\nHTTP method: {}\nHTTP status: {}\n\n{}",
                browser_request.url, browser_request.method, response.status, body
            ),
            attachments: Vec::new(),
            metadata: json!({"url": browser_request.url, "method": browser_request.method, "status": response.status, "network": "direct"}),
        });
    }

    let snapshot = tokio::task::spawn_blocking(move || {
        let client = zij_browser::DirectResourceBroker::new(Duration::from_millis(timeout_ms))?;
        zij_browser::retrieve_with_servo(browser_request, client)
    })
    .await
    .map_err(|error| (WorkerFailureKind::Tool, error.to_string()))?
    .map_err(|error| (WorkerFailureKind::Tool, error))?;
    let title = strip_controls(&snapshot.title);
    let text = strip_controls(&snapshot.text);
    let output_text = if title.is_empty() {
        format!(
            "URL: {}\nFinal URL: {}\nHTTP status: {}\n\n{text}",
            snapshot.requested_url, snapshot.final_url, snapshot.status
        )
    } else {
        format!(
            "URL: {}\nFinal URL: {}\nHTTP status: {}\nTitle: {}\n\n{text}",
            snapshot.requested_url, snapshot.final_url, snapshot.status, title
        )
    };
    Ok(ToolOutput {
        text: output_text,
        attachments: Vec::new(),
        metadata: json!({"requested_url": snapshot.requested_url, "final_url": snapshot.final_url, "status": snapshot.status, "title": title, "resource_count": snapshot.resource_count, "network": "direct"}),
    })
}

fn strip_controls(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}
fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}
