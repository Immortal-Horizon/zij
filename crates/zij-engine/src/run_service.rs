//! Shared session admission and execution observation for daemon-owned runs.
//!
//! Front ends and schedulers keep their own presentation, policy resolution,
//! and cancellation rules. They use this service for the common boundary where
//! a durable session is resolved and a prompt is admitted to Neurust.

use crate::runtime::Runtime;
use neurust_core::bus::Event;
use neurust_core::permission::Mode;
use neurust_core::session::{CreateOptions, PromptInput};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

pub struct RunService<'a> {
    runtime: &'a Runtime,
}

pub enum SessionSelection<'a> {
    Existing(&'a str),
    /// Replays a durable submission without changing session settings.
    Retry(&'a str),
    ContinueLast,
    Create {
        id: Option<&'a str>,
    },
}

pub struct SessionRequest<'a> {
    pub selection: SessionSelection<'a>,
    pub agent: Option<&'a str>,
    pub model: Option<&'a str>,
    pub permission_mode: Mode,
}

pub struct RunAdmission {
    pub session: neurust_store::Session,
    pub events: tokio::sync::broadcast::Receiver<Event>,
    /// Durable-log watermark captured before prompt admission.
    pub replay_cursor: i64,
    pub admission_failure_sequence: u64,
    pub has_active_turn: bool,
    pub submission_id: Option<String>,
}

pub struct DurableTerminal {
    pub seq: i64,
    pub kind: String,
    pub data: serde_json::Value,
}

/// Durable replay position plus the execution start selected by this observer.
/// A session can host several consecutive runs, so a cursor alone cannot tell
/// which terminal event belongs to the admitted run.
#[derive(Default)]
pub struct ExecutionCursor {
    sequence: i64,
    admission_failure_sequence: u64,
    execution_id: Option<i64>,
    submission_id: Option<String>,
}

impl ExecutionCursor {
    pub fn new(after: i64, admission_failure_sequence: u64) -> Self {
        Self {
            sequence: after,
            admission_failure_sequence,
            execution_id: None,
            submission_id: None,
        }
    }

    pub fn for_submission(
        after: i64,
        admission_failure_sequence: u64,
        submission_id: impl Into<String>,
    ) -> Self {
        Self {
            sequence: after,
            admission_failure_sequence,
            execution_id: None,
            submission_id: Some(submission_id.into()),
        }
    }
}

/// One step in observing an admitted run. Live events are notifications;
/// terminal state recovered from the event log is marked separately so
/// callers can distinguish replay from responsive delivery.
pub enum ExecutionObservation {
    Live(neurust_core::bus::Event),
    /// Execution lifecycle persistence failed after admission. Neurust has
    /// already classified whether the outcome is known or uncertain.
    PersistenceFailed(neurust_core::session::ExecutionOutcome),
    DurableTerminal(DurableTerminal),
    Gap {
        skipped: u64,
    },
    Pending,
    Closed,
}

pub struct StartRequest<'a> {
    pub text: &'a str,
    pub session: Option<&'a str>,
    pub continue_last: bool,
    pub model: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub new_session_id: Option<&'a str>,
    pub submission_id: Option<&'a str>,
    pub permission_mode: Mode,
}

pub struct StartedExecution {
    pub session: neurust_store::Session,
    pub events: tokio::sync::broadcast::Receiver<Event>,
    pub model: String,
    pub agent: String,
    pub deny_note: bool,
    pub has_turn: bool,
    pub replay_cursor: i64,
    pub admission_failure_sequence: u64,
    pub submission_id: String,
}

struct SubmissionOwner {
    session_id: String,
    admitted: bool,
}

impl<'a> RunService<'a> {
    pub fn new(runtime: &'a Runtime) -> Self {
        Self { runtime }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Event> {
        self.runtime.bus.subscribe()
    }

    pub(crate) fn current_submission_execution_id(
        &self,
        session_id: &str,
        submission_id: &str,
    ) -> Result<Option<i64>, String> {
        Ok(self
            .runtime
            .store
            .inbox_item(submission_id, session_id)
            .map_err(|error| error.to_string())?
            .filter(|item| item.cancelled_at.is_none())
            .and_then(|item| item.execution_id))
    }

    /// Expands a slash command under the same durable submission lock used by
    /// prompt admission. Session policy is prepared only for a new submission;
    /// retries cannot mutate a session before the stored expansion is checked.
    pub(crate) async fn expand_command_preflight(
        &self,
        session_id: &str,
        submission_id: &str,
        text: &str,
        mode: Mode,
    ) -> Result<Option<neurust_core::command::Expansion>, String> {
        if submission_id.is_empty() || submission_id.len() > 128 {
            return Err("command expansion requires a valid submission ID".to_owned());
        }
        let _submission_guard = submission_lock(self.runtime, submission_id)?.lock_owned().await;
        if let Some(owner) = existing_submission_owner(self.runtime, submission_id)? {
            if owner.session_id != session_id {
                return Err(format!(
                    "submission ID `{submission_id}` is already bound to session `{}`",
                    owner.session_id
                ));
            }
        } else {
            let allowlist = self
                .runtime
                .store
                .session_egress_allowlist(session_id)
                .map_err(|error| error.to_string())?;
            self.runtime
                .manager
                .set_session_egress_allowlist(session_id, allowlist)
                .await
                .map_err(|error| error.to_string())?;
            let commands = self.runtime.commands();
            if command_has_shell(text, &commands) {
                self.runtime
                    .manager
                    .set_mode(session_id, mode)
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
        let commands = self.runtime.commands();
        expand_command_once_locked(self.runtime, session_id, submission_id, text, &commands).await
    }

    /// Resolves a session, runs preflight once, and durably admits a prompt.
    /// Presentation and event rendering belong to the caller.
    pub async fn start(&self, request: StartRequest<'_>) -> Result<StartedExecution, String> {
        if request.text.trim().is_empty() && request.session.is_none() {
            return Err("nothing to do: pass a prompt, or --session <id>".to_owned());
        }

        let submission_id =
            request.submission_id.map(str::to_owned).unwrap_or_else(neurust_core::id::inbox);
        let _submission_guard = submission_lock(self.runtime, &submission_id)?.lock_owned().await;
        let existing_owner = existing_submission_owner(self.runtime, &submission_id)?;
        if let Some(owner) = &existing_owner
            && (request.session.is_some_and(|requested| requested != owner.session_id)
                || request.new_session_id.is_some_and(|requested| requested != owner.session_id))
        {
            return Err(format!(
                "submission ID `{submission_id}` is already bound to session `{}`",
                owner.session_id
            ));
        }

        let events = self.subscribe();
        let selection = if let Some(owner) = &existing_owner {
            SessionSelection::Retry(&owner.session_id)
        } else if let Some(id) = request.session {
            SessionSelection::Existing(id)
        } else if request.continue_last {
            SessionSelection::ContinueLast
        } else {
            SessionSelection::Create { id: request.new_session_id }
        };
        let session = self
            .resolve_session(SessionRequest {
                selection,
                agent: request.agent,
                model: request.model,
                permission_mode: request.permission_mode,
            })
            .await?;
        let model = self.runtime.describe_model(request.model);
        let agent = request.agent.unwrap_or("build").to_owned();
        let deny_note = session.permission_mode == Mode::DenyAll;
        if request.text.trim().is_empty() {
            let replay_cursor = self
                .runtime
                .manager
                .replay_cursor(&session.id)
                .map_err(|error| error.to_string())?;
            return Ok(StartedExecution {
                session,
                events,
                model,
                agent,
                deny_note,
                has_turn: false,
                replay_cursor,
                admission_failure_sequence: self.runtime.bus.persistence_failure_sequence(),
                submission_id,
            });
        }

        let commands = self.runtime.commands();
        let expansion = expand_command_once_locked(
            self.runtime,
            &session.id,
            &submission_id,
            request.text,
            &commands,
        )
        .await?;
        let text =
            expansion.as_ref().map_or_else(|| request.text.to_owned(), |item| item.text.clone());
        if let Some(expansion) = &expansion
            && !existing_owner.as_ref().is_some_and(|owner| owner.admitted)
        {
            if let Some(agent) = &expansion.agent {
                self.runtime.manager.switch_agent(&session.id, agent).await.map_err(|error| {
                    format!("/{} wants agent `{agent}`: {error}", expansion.command)
                })?;
            }
            if let Some(model) = &expansion.model {
                self.runtime.manager.switch_model(&session.id, model).await.map_err(|error| {
                    format!("/{} wants model `{model}`: {error}", expansion.command)
                })?;
            }
        }
        let input = PromptInput {
            id: Some(submission_id.clone()),
            text,
            agent: request.agent.map(str::to_owned),
            ..Default::default()
        };
        // Persisting the session's mode in `resolve_session` is not enough:
        // another run may update it while this request expands a command.
        // Install the mode atomically with this prompt so each admitted turn
        // keeps the policy selected by its own caller.
        let admitted = self
            .admit_with_receiver_locked(&session.id, input, Some(request.permission_mode), events)
            .await?;
        Ok(StartedExecution {
            session: admitted.session,
            events: admitted.events,
            model,
            agent,
            deny_note,
            has_turn: admitted.has_active_turn,
            replay_cursor: admitted.replay_cursor,
            admission_failure_sequence: admitted.admission_failure_sequence,
            submission_id,
        })
    }

    /// Resolves or creates a session and applies choices requested for this run.
    pub async fn resolve_session(
        &self,
        request: SessionRequest<'_>,
    ) -> Result<neurust_store::Session, String> {
        let manager = &self.runtime.manager;
        let (selected, create_id, apply_run_choices) = match request.selection {
            SessionSelection::Existing(id) => {
                (Some(manager.get(id).await.map_err(|error| error.to_string())?), None, true)
            }
            SessionSelection::Retry(id) => {
                (Some(manager.get(id).await.map_err(|error| error.to_string())?), None, false)
            }
            SessionSelection::ContinueLast => (
                manager.list(1).await.map_err(|error| error.to_string())?.into_iter().next(),
                None,
                true,
            ),
            SessionSelection::Create { id: Some(id) }
                if self.runtime.store.session(id).map_err(|error| error.to_string())?.is_some() =>
            {
                (Some(manager.get(id).await.map_err(|error| error.to_string())?), None, false)
            }
            SessionSelection::Create { id } => (None, id, false),
        };

        if let Some(session) = selected {
            let session = self.ensure_session_in_workspace(session)?;
            if apply_run_choices {
                manager
                    .set_mode(&session.id, request.permission_mode)
                    .await
                    .map_err(|error| error.to_string())?;
                if let Some(agent) = request.agent {
                    manager
                        .switch_agent(&session.id, agent)
                        .await
                        .map_err(|error| format!("cannot select agent `{agent}`: {error}"))?;
                }
                if let Some(model) = request.model {
                    manager
                        .switch_model(&session.id, model)
                        .await
                        .map_err(|error| format!("cannot select model `{model}`: {error}"))?;
                }
            }
            return manager.get(&session.id).await.map_err(|error| error.to_string());
        }

        let options = CreateOptions {
            id: create_id.map(str::to_owned),
            title: None,
            agent: request.agent.map(str::to_owned),
            model: request.model.map(str::to_owned),
            permission_mode: Some(request.permission_mode),
            ..Default::default()
        };
        manager.create(options).await.map_err(|error| error.to_string())
    }

    fn ensure_session_in_workspace(
        &self,
        session: neurust_store::Session,
    ) -> Result<neurust_store::Session, String> {
        if session.project_id == self.runtime.project {
            Ok(session)
        } else {
            Err(format!("session `{}` not found in this workspace", session.id))
        }
    }

    /// Subscribes before admission, then submits under either the durable
    /// session policy or an atomically selected mode. The returned receiver is
    /// only a live notification channel; callers recover missed events from the
    /// durable session log.
    pub async fn admit(
        &self,
        session_id: &str,
        input: PromptInput,
        mode: Option<Mode>,
    ) -> Result<RunAdmission, String> {
        self.admit_with_receiver(session_id, input, mode, self.subscribe()).await
    }

    /// Admits using a receiver captured by the caller before earlier
    /// preparation work, such as command expansion, began.
    pub async fn admit_with_receiver(
        &self,
        session_id: &str,
        input: PromptInput,
        mode: Option<Mode>,
        events: tokio::sync::broadcast::Receiver<Event>,
    ) -> Result<RunAdmission, String> {
        let _submission_guard = if let Some(id) = input.id.as_deref() {
            Some(submission_lock(self.runtime, id)?.lock_owned().await)
        } else {
            None
        };
        self.admit_with_receiver_locked(session_id, input, mode, events).await
    }

    async fn admit_with_receiver_locked(
        &self,
        session_id: &str,
        input: PromptInput,
        mode: Option<Mode>,
        events: tokio::sync::broadcast::Receiver<Event>,
    ) -> Result<RunAdmission, String> {
        let delivery = input.delivery;
        let submission_id = input.id.clone();
        let requested_identity =
            submission_id.as_ref().map(|_| prompt_identity(&input)).transpose()?;
        let manager = &self.runtime.manager;
        let replay_cursor = manager.replay_cursor(session_id).map_err(|error| error.to_string())?;
        let admission_failure_sequence = self.runtime.bus.persistence_failure_sequence();
        let already_admitted = match (submission_id.as_deref(), requested_identity.as_ref()) {
            (Some(id), Some(identity)) => {
                existing_submission(&self.runtime.store, session_id, id, identity)?
            }
            _ => false,
        };
        if let Some(mode) = mode {
            match delivery {
                neurust_core::log::Delivery::Queue => {
                    manager.queue_with_mode(session_id, input, mode).await
                }
                _ => manager.prompt_with_mode(session_id, input, mode).await,
            }
        } else {
            match delivery {
                neurust_core::log::Delivery::Queue => manager.queue(session_id, input).await,
                _ => manager.prompt(session_id, input).await,
            }
        }
        .map_err(|error| error.to_string())?;
        if let (Some(id), Some(requested_identity)) =
            (submission_id.as_deref(), requested_identity.as_ref())
        {
            let Some(item) =
                self.runtime.store.inbox_item(id, session_id).map_err(|error| error.to_string())?
            else {
                return Err(format!(
                    "submission ID `{id}` is already used by another session or operation"
                ));
            };
            let admitted_input: PromptInput = serde_json::from_str(&item.payload)
                .map_err(|error| format!("cannot inspect durable submission `{id}`: {error}"))?;
            if prompt_identity(&admitted_input)? != *requested_identity {
                return Err(format!(
                    "submission ID `{id}` was already used for different prompt input"
                ));
            }
        }
        let session = manager.get(session_id).await.map_err(|error| error.to_string())?;
        // `resume()` only queues an actor command. A newly admitted prompt can
        // therefore be durable before the actor publishes its running state.
        // Mark new admissions active unconditionally and use the durable inbox
        // row to recognize an older, still-undelivered duplicate. Completed
        // duplicate submissions can return their transcript immediately.
        let pending_duplicate = if already_admitted {
            match submission_id.as_deref() {
                Some(id) => self
                    .runtime
                    .store
                    .inbox_item(id, session_id)
                    .map_err(|error| error.to_string())?
                    .is_some_and(|item| item.delivered_at.is_none() && item.cancelled_at.is_none()),
                None => false,
            }
        } else {
            true
        };
        Ok(RunAdmission {
            session,
            events,
            replay_cursor,
            admission_failure_sequence,
            has_active_turn: manager.is_running(session_id) || pending_duplicate,
            submission_id,
        })
    }

    pub async fn install_tool_policy(
        &self,
        session_id: &str,
        policy: neurust_core::permission::ToolAccessPolicy,
    ) -> Result<(), String> {
        self.runtime
            .manager
            .set_session_tool_access_policy(session_id, Some(policy))
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn install_instruction_snapshot(
        &self,
        session_id: &str,
        instructions: Vec<neurust_core::instructions::Instruction>,
    ) -> Result<(), String> {
        self.runtime
            .manager
            .set_session_instruction_overrides(session_id, instructions)
            .await
            .map_err(|error| error.to_string())
    }

    /// Requests interruption and confirms the engine reached idle within the
    /// caller's grace period. Persistent shell jobs are part of that execution
    /// boundary: they are daemon-owned and can outlive the agent turn. A false
    /// result means the caller must persist an uncertain outcome rather than
    /// treating the work as safely stopped.
    pub async fn interrupt_and_wait(&self, session_id: &str, grace: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + grace;
        if self.runtime.interrupt_session(session_id).await.is_err() {
            return false;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if self.runtime.manager.await_idle_timeout(session_id, remaining).await.is_err() {
            return false;
        }

        loop {
            if self.runtime.shell.list(Some(session_id)).await.iter().all(|job| !job.running()) {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10).min(deadline - now)).await;
        }
    }

    /// Stops one exact durable execution and confirms its session-owned shell
    /// jobs have stopped. A stale execution ID is never allowed to interrupt
    /// whatever work currently occupies the session.
    pub async fn interrupt_execution_and_wait(
        &self,
        session_id: &str,
        execution_id: i64,
        grace: std::time::Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + grace;
        match self.runtime.interrupt_execution(session_id, execution_id).await {
            Ok(true) => {}
            Ok(false) | Err(_) => return false,
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if self.runtime.manager.await_idle_timeout(session_id, remaining).await.is_err() {
            return false;
        }
        loop {
            if self.runtime.shell.list(Some(session_id)).await.iter().all(|job| !job.running()) {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10).min(deadline - now)).await;
        }
    }

    /// Advances a durable cursor and returns the first terminal event after it.
    /// Live broadcasts keep output responsive; this replay check lets callers
    /// reconcile a lost terminal notification and finish instead of waiting
    /// forever. Ephemeral runtimes simply return no durable event.
    pub fn poll_terminal(
        &self,
        session_id: &str,
        cursor: &mut ExecutionCursor,
    ) -> Result<Option<DurableTerminal>, String> {
        let page = self
            .runtime
            .manager
            .replay(session_id, cursor.sequence)
            .map_err(|error| error.to_string())?;
        for event in page.events {
            cursor.sequence = cursor.sequence.max(event.seq);
            let payload = serde_json::from_str(&event.payload).unwrap_or(serde_json::Value::Null);
            if cursor.submission_id.is_none()
                && event.kind == neurust_core::bus::kind::SESSION_EXECUTION_STARTED
                && cursor.execution_id.is_none()
            {
                cursor.execution_id = Some(event.seq);
                continue;
            }
            if is_terminal(&event.kind) {
                let data = payload;
                // Resolve the durable owner after reading the page. A release
                // can race the replay and make the old terminal irrelevant;
                // a pending submission can also be delivered and finish while
                // this page is being read. The final owner snapshot is the
                // linearization point for associating a terminal with a
                // submission.
                if let Some(submission_id) = cursor.submission_id.as_deref() {
                    cursor.execution_id =
                        self.current_submission_execution_id(session_id, submission_id)?;
                }
                if data.get("execution_id").and_then(serde_json::Value::as_i64)
                    != cursor.execution_id
                    || cursor.execution_id.is_none()
                {
                    continue;
                }
                return Ok(Some(DurableTerminal { seq: event.seq, kind: event.kind, data }));
            }
        }
        if let Some(submission_id) = cursor.submission_id.as_deref() {
            cursor.execution_id =
                self.current_submission_execution_id(session_id, submission_id)?;
        }
        cursor.sequence = cursor.sequence.max(page.cursor);
        Ok(None)
    }

    fn poll_observation(
        &self,
        session_id: &str,
        cursor: &mut ExecutionCursor,
    ) -> Result<Option<ExecutionObservation>, String> {
        if let Some(terminal) = self.poll_terminal(session_id, cursor)? {
            return Ok(Some(ExecutionObservation::DurableTerminal(terminal)));
        }
        if cursor.execution_id.is_none()
            && let Some(failure) = self
                .runtime
                .bus
                .execution_admission_failure(session_id, cursor.admission_failure_sequence)
        {
            return Ok(Some(ExecutionObservation::PersistenceFailed(
                neurust_core::session::ExecutionOutcome::Failed(format!(
                    "could not persist `{}` before execution began: {}",
                    failure.event_kind, failure.error
                )),
            )));
        }
        if let Some(execution_id) = cursor.execution_id
            && let Some(failure) =
                self.runtime.bus.execution_persistence_failure(session_id, execution_id)
        {
            return Ok(Some(ExecutionObservation::PersistenceFailed(
                neurust_core::session::ExecutionOutcome::OutcomeUnknown(format!(
                    "could not persist `{}`: {}",
                    failure.event_kind, failure.error
                )),
            )));
        }
        Ok(None)
    }

    /// Resolve one execution through Neurust's durable claim and event log.
    /// This is also the recovery path when the terminal broadcast was lost.
    pub fn execution_outcome(
        &self,
        session_id: &str,
        execution_id: i64,
    ) -> Result<Option<neurust_core::session::ExecutionOutcome>, String> {
        self.runtime
            .manager
            .execution_outcome(session_id, execution_id)
            .map_err(|error| error.to_string())
    }

    /// Waits briefly for a live event and reconciles the durable log when the
    /// subscriber is idle, lagged, or closed. A broadcast channel is only a
    /// notification path; durable events remain authoritative for completion.
    pub async fn observe_next(
        &self,
        session_id: &str,
        events: &mut tokio::sync::broadcast::Receiver<Event>,
        cursor: &mut ExecutionCursor,
    ) -> Result<ExecutionObservation, String> {
        const RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

        if let Some(observation) = self.poll_observation(session_id, cursor)? {
            return Ok(observation);
        }

        match tokio::time::timeout(RECONCILE_INTERVAL, events.recv()).await {
            Err(_) => Ok(self
                .poll_observation(session_id, cursor)?
                .unwrap_or(ExecutionObservation::Pending)),
            Ok(Ok(event)) => {
                if event.session_id.as_deref() != Some(session_id) {
                    return Ok(self
                        .poll_observation(session_id, cursor)?
                        .unwrap_or(ExecutionObservation::Pending));
                }
                if let Some(seq) = event.seq {
                    cursor.sequence = cursor.sequence.max(seq);
                    if cursor.submission_id.is_none()
                        && event.kind == neurust_core::bus::kind::SESSION_EXECUTION_STARTED
                        && cursor.execution_id.is_none()
                    {
                        cursor.execution_id = Some(seq);
                    }
                }
                if let Some(submission_id) = cursor.submission_id.as_deref() {
                    // A delivery can be released after a pre-consumption
                    // failure and later assigned to another execution. Keep
                    // the live path aligned with the current durable inbox
                    // owner before considering terminal or persistence events.
                    cursor.execution_id =
                        self.current_submission_execution_id(session_id, submission_id)?;
                }
                if is_terminal(&event.kind)
                    && (cursor.execution_id.is_none()
                        || event.data.get("execution_id").and_then(serde_json::Value::as_i64)
                            != cursor.execution_id)
                {
                    return Ok(ExecutionObservation::Pending);
                }
                if event.kind == neurust_core::bus::kind::SESSION_EXECUTION_PERSISTENCE_FAILED {
                    let event_execution_id =
                        event.data.get("execution_id").and_then(serde_json::Value::as_i64);
                    if event_execution_id.is_some_and(|id| Some(id) != cursor.execution_id) {
                        return Ok(ExecutionObservation::Pending);
                    }
                    let error = event
                        .data
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("execution lifecycle persistence failed")
                        .to_owned();
                    let outcome =
                        if event.data.get("event_kind").and_then(serde_json::Value::as_str)
                            == Some(neurust_core::bus::kind::SESSION_EXECUTION_STARTED)
                        {
                            neurust_core::session::ExecutionOutcome::Failed(error)
                        } else {
                            neurust_core::session::ExecutionOutcome::OutcomeUnknown(error)
                        };
                    return Ok(ExecutionObservation::PersistenceFailed(outcome));
                }
                Ok(ExecutionObservation::Live(event))
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped))) => {
                match self.poll_observation(session_id, cursor)? {
                    Some(observation) => Ok(observation),
                    None => Ok(ExecutionObservation::Gap { skipped }),
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                match self.poll_observation(session_id, cursor)? {
                    Some(observation) => Ok(observation),
                    None => Ok(ExecutionObservation::Closed),
                }
            }
        }
    }
}

fn prompt_identity(input: &PromptInput) -> Result<serde_json::Value, String> {
    serde_json::to_value((
        &input.text,
        &input.response_style,
        &input.attachments,
        &input.agent,
        &input.delivery,
    ))
    .map_err(|error| format!("cannot encode prompt identity: {error}"))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum PreflightRecord {
    Started {
        session_id: String,
        input_sha256: String,
    },
    Completed {
        session_id: String,
        input_sha256: String,
        expansion: neurust_core::command::Expansion,
    },
}

impl PreflightRecord {
    fn session_id(&self) -> &str {
        match self {
            Self::Started { session_id, .. } | Self::Completed { session_id, .. } => session_id,
        }
    }

    fn resolve(
        self,
        session_id: &str,
        input_sha256: &str,
    ) -> Result<neurust_core::command::Expansion, String> {
        match self {
            Self::Completed {
                session_id: recorded_session,
                input_sha256: recorded_input,
                expansion,
            } if recorded_session == session_id && recorded_input == input_sha256 => Ok(expansion),
            Self::Started { session_id: recorded_session, input_sha256: recorded_input }
                if recorded_session == session_id && recorded_input == input_sha256 =>
            {
                Err("command shell preflight outcome is uncertain; it was not repeated. Inspect its effects, then resubmit with a new submission ID".to_owned())
            }
            Self::Completed { session_id: recorded_session, .. }
            | Self::Started { session_id: recorded_session, .. }
                if recorded_session != session_id =>
            {
                Err(format!(
                    "command submission ID is already bound to session `{recorded_session}`"
                ))
            }
            _ => Err("command submission ID was already used for different command input".to_owned()),
        }
    }
}

pub(crate) fn command_preflight_key(runtime: &Runtime, submission_id: &str) -> String {
    use sha2::Digest as _;
    let identity = format!("{}\0{submission_id}", runtime.identity.paths().database.display());
    let digest = sha2::Sha256::digest(identity.as_bytes());
    format!(
        "zij.command_preflight.v2:{}",
        digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    )
}

fn existing_submission_owner(
    runtime: &Runtime,
    submission_id: &str,
) -> Result<Option<SubmissionOwner>, String> {
    if let Some(owner) =
        runtime.store.inbox_session_for_id(submission_id).map_err(|error| error.to_string())?
    {
        let item = runtime
            .store
            .inbox_item(submission_id, &owner)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("submission `{submission_id}` disappeared during lookup"))?;
        if item.kind != "prompt" {
            return Err(format!(
                "submission ID `{submission_id}` is already used by another session or operation"
            ));
        }
        return Ok(Some(SubmissionOwner { session_id: owner, admitted: true }));
    }

    runtime
        .store
        .kv_get(&command_preflight_key(runtime, submission_id))
        .map_err(|error| error.to_string())?
        .map(|value| {
            serde_json::from_value::<PreflightRecord>(value)
                .map(|record| SubmissionOwner {
                    session_id: record.session_id().to_owned(),
                    admitted: false,
                })
                .map_err(|error| format!("cannot decode durable command preflight state: {error}"))
        })
        .transpose()
}

static SUBMISSION_LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn submission_lock(
    runtime: &Runtime,
    submission_id: &str,
) -> Result<Arc<tokio::sync::Mutex<()>>, String> {
    let key = format!("{}\0{submission_id}", runtime.identity.paths().database.display());
    let locks = SUBMISSION_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut locks = locks.lock().map_err(|_| "submission lock poisoned".to_owned())?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        Ok(lock)
    } else {
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key, Arc::downgrade(&lock));
        Ok(lock)
    }
}

fn existing_submission(
    store: &neurust_store::Store,
    session_id: &str,
    submission_id: &str,
    requested_identity: &serde_json::Value,
) -> Result<bool, String> {
    let Some(owner) =
        store.inbox_session_for_id(submission_id).map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    if owner != session_id {
        return Err(format!(
            "submission ID `{submission_id}` is already used by another session or operation"
        ));
    }
    let item = store
        .inbox_item(submission_id, session_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("submission ID `{submission_id}` disappeared during validation"))?;
    if item.kind != "prompt" {
        return Err(format!(
            "submission ID `{submission_id}` is already used by another session or operation"
        ));
    }
    let admitted_input: PromptInput = serde_json::from_str(&item.payload)
        .map_err(|error| format!("cannot inspect durable submission `{submission_id}`: {error}"))?;
    if prompt_identity(&admitted_input)? != *requested_identity {
        return Err(format!(
            "submission ID `{submission_id}` was already used for different prompt input"
        ));
    }
    Ok(true)
}

async fn expand_command_once_locked(
    runtime: &Runtime,
    session_id: &str,
    submission_id: &str,
    text: &str,
    commands: &[neurust_core::command::Command],
) -> Result<Option<neurust_core::command::Expansion>, String> {
    if submission_id.is_empty() || submission_id.len() > 128 {
        return Err("command expansion requires a valid submission ID".to_owned());
    }
    let input_sha256 = {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(text.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    };
    let storage_key = command_preflight_key(runtime, submission_id);
    if let Some(value) = runtime.store.kv_get(&storage_key).map_err(|error| error.to_string())? {
        let record: PreflightRecord = serde_json::from_value(value)
            .map_err(|error| format!("cannot decode durable command preflight state: {error}"))?;
        return record.resolve(session_id, &input_sha256).map(Some);
    }
    let Some(plan) = neurust_core::command::plan(text, commands) else {
        return Ok(None);
    };
    let shell_steps = plan
        .segments
        .iter()
        .filter_map(|segment| match segment {
            neurust_core::command::CommandSegment::Shell(command) => Some(command.clone()),
            neurust_core::command::CommandSegment::Text(_) => None,
        })
        .collect::<Vec<_>>();
    if shell_steps.is_empty() {
        return plan
            .finish(&[])
            .map(Some)
            .ok_or_else(|| "command expansion did not receive every shell result".to_owned());
    }

    if runtime
        .store
        .inbox_session_for_id(submission_id)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err(format!(
            "command submission ID `{submission_id}` is already admitted and has no matching preflight record"
        ));
    }

    let started = PreflightRecord::Started {
        session_id: session_id.to_owned(),
        input_sha256: input_sha256.clone(),
    };
    runtime
        .store
        .kv_set(&storage_key, &serde_json::to_value(started).map_err(|error| error.to_string())?)
        .map_err(|error| format!("cannot persist command preflight admission: {error}"))?;
    let mut outputs = Vec::with_capacity(shell_steps.len());
    for command in shell_steps {
        let part = runtime
            .manager
            .preflight_tool(session_id, "shell", serde_json::json!({"command": command}))
            .await
            .map_err(|error| error.to_string())?;
        outputs.push(part.text.unwrap_or_default());
    }
    let expansion = plan
        .finish(&outputs)
        .ok_or_else(|| "command expansion did not receive every shell result".to_owned())?;
    let completed = PreflightRecord::Completed {
        session_id: session_id.to_owned(),
        input_sha256,
        expansion: expansion.clone(),
    };
    runtime
        .store
        .kv_set(&storage_key, &serde_json::to_value(completed).map_err(|error| error.to_string())?)
        .map_err(|error| {
            format!(
                "command shell preflight completed but its result could not be persisted; resubmission is blocked as uncertain: {error}"
            )
        })?;
    Ok(Some(expansion))
}

fn command_has_shell(text: &str, commands: &[neurust_core::command::Command]) -> bool {
    neurust_core::command::plan(text, commands).is_some_and(|plan| {
        plan.segments
            .iter()
            .any(|segment| matches!(segment, neurust_core::command::CommandSegment::Shell(_)))
    })
}

fn is_terminal(kind: &str) -> bool {
    matches!(
        kind,
        neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED
            | neurust_core::bus::kind::SESSION_EXECUTION_FAILED
            | neurust_core::bus::kind::SESSION_EXECUTION_INTERRUPTED
    )
}

#[cfg(test)]
mod preflight_tests {
    use super::{PreflightRecord, prompt_identity};
    use neurust_core::session::PromptInput;

    fn expansion() -> neurust_core::command::Expansion {
        neurust_core::command::Expansion {
            text: "expanded".to_string(),
            command: "review".to_string(),
            agent: None,
            model: None,
            subagent: false,
        }
    }

    #[test]
    fn completed_shell_preflight_is_reused_for_the_same_input() {
        let record = PreflightRecord::Completed {
            session_id: "ses_1".to_owned(),
            input_sha256: "same-input".to_string(),
            expansion: expansion(),
        };
        assert_eq!(record.resolve("ses_1", "same-input").unwrap(), expansion());
    }

    #[test]
    fn uncertain_shell_preflight_is_not_repeated() {
        let record = PreflightRecord::Started {
            session_id: "ses_1".to_owned(),
            input_sha256: "same-input".to_string(),
        };
        let error = record.resolve("ses_1", "same-input").unwrap_err();
        assert!(error.contains("outcome is uncertain"));
        assert!(error.contains("new submission ID"));
    }

    #[test]
    fn submission_id_cannot_be_reused_for_different_input() {
        let record = PreflightRecord::Completed {
            session_id: "ses_1".to_owned(),
            input_sha256: "original-input".to_string(),
            expansion: expansion(),
        };
        assert!(
            record
                .resolve("ses_1", "different-input")
                .unwrap_err()
                .contains("different command input")
        );
    }

    #[test]
    fn submission_id_cannot_repeat_preflight_in_another_session() {
        let record = PreflightRecord::Completed {
            session_id: "ses_original".to_owned(),
            input_sha256: "same-input".to_owned(),
            expansion: expansion(),
        };
        assert!(
            record
                .resolve("ses_other", "same-input")
                .unwrap_err()
                .contains("already bound to session `ses_original`")
        );
    }

    #[test]
    fn prompt_identity_ignores_admission_policy_but_covers_user_content() {
        let original = PromptInput {
            id: Some("sub_1".to_owned()),
            text: "same prompt".to_owned(),
            ..Default::default()
        };
        let mut admitted = original.clone();
        admitted.permission_mode = Some(neurust_core::permission::Mode::DenyAll);
        admitted.policy_generation = Some(4);
        assert_eq!(prompt_identity(&original).unwrap(), prompt_identity(&admitted).unwrap());

        admitted.text = "different prompt".to_owned();
        assert_ne!(prompt_identity(&original).unwrap(), prompt_identity(&admitted).unwrap());
    }
}
