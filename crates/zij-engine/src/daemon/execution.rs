//! Scheduled run execution, separate from occurrence claiming and scheduling.

use super::scheduler::{
    TASK_RUN_HEARTBEAT_SECONDS, TASK_RUN_LEASE_SECONDS, load_live_task_instructions,
    stored_task_from_json,
};
use super::user_host::UserHost;
use std::sync::Arc;
pub(super) async fn execute_claimed_task(
    state: &Arc<UserHost>,
    claim: &neurust_store::scheduled_tasks::Claim,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Option<(neurust_store::scheduled_tasks::RunState, Option<String>)> {
    use neurust_store::scheduled_tasks::RunState;

    let fail = |error: String| Some((RunState::Failed, Some(error)));
    if !cfg!(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd")) {
        let _ = (&state, &claim, &shutdown);
        return fail(
            "scheduled execution is available only with the Linux worker sandbox or a BSD filesystem-only profile".to_owned(),
        );
    }
    let definitions = match state.store.task_generation(claim.run.generation) {
        Ok(definitions) => definitions,
        Err(error) => return fail(error.to_string()),
    };
    let Some(definition) = definitions.iter().find(|definition| definition.id == claim.run.task_id)
    else {
        return fail(format!(
            "task {:?} is missing from generation {}",
            claim.run.task_id, claim.run.generation
        ));
    };
    let stored_task = match stored_task_from_json(&definition.config_json) {
        Ok(task) => task,
        Err(error) => {
            return fail(format!("stored task {:?} is invalid: {error}", definition.id));
        }
    };
    let task = stored_task.task;
    #[cfg(target_os = "freebsd")]
    if !crate::scheduled_tasks::supports_freebsd_capsicum_task(&task) {
        return fail(format!(
            "task {:?} is unavailable on FreeBSD: Capsicum scheduled runs are limited to built-in filesystem tools without egress; worker-created sockets are not blocked and per-worker PID ceilings are unavailable",
            task.id
        ));
    }
    #[cfg(target_os = "openbsd")]
    if !crate::scheduled_tasks::supports_openbsd_pledge_task(&task) {
        return fail(format!(
            "task {:?} is unavailable on OpenBSD: pledge/unveil scheduled runs require built-in filesystem tools, no egress, and process_count = 1; memory limits apply per process",
            task.id
        ));
    }
    if task
        .policy
        .tools
        .iter()
        .any(|grant| !crate::scheduled_tasks::has_verified_scheduled_backend(&grant.name))
    {
        return fail(format!(
            "task {:?} contains a tool without a verified isolated backend",
            task.id
        ));
    }
    let timeout = std::time::Duration::from_secs(task.timeout_seconds);
    let deadline = tokio::time::Instant::now() + timeout;
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + std::time::Duration::from_secs(TASK_RUN_HEARTBEAT_SECONDS),
        std::time::Duration::from_secs(TASK_RUN_HEARTBEAT_SECONDS),
    );
    let runtime_future = state.runtime(&task.workspace, "auto");
    tokio::pin!(runtime_future);
    let runtime = loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Some(shutdown_task_outcome(true));
                }
            }
            result = &mut runtime_future => break match result {
                Ok(runtime) => runtime,
                Err(error) => return fail(error),
            },
            _ = heartbeat.tick() => match state.store.renew_task_run_claim(claim, neurust_store::store::now_ms(), TASK_RUN_LEASE_SECONDS) {
                Ok(true) => {}
                Ok(false) => return None,
                Err(error) => return Some((RunState::OutcomeUnknown, Some(format!("task lease renewal failed during workspace setup: {error}")))),
            },
            _ = tokio::time::sleep_until(deadline) => {
                return Some((RunState::TimedOut, Some(format!("task exceeded its {} second timeout during workspace setup", task.timeout_seconds))));
            }
        }
    };
    let policy = match claim.run.effective_policy_json.as_deref() {
        Some(json) => {
            match serde_json::from_str::<neurust_core::permission::ToolAccessPolicy>(json) {
                Ok(policy) => policy,
                Err(error) => return fail(format!("task run policy snapshot is invalid: {error}")),
            }
        }
        None => crate::scheduled_tasks::tool_access_policy(&task),
    };
    let session_id =
        claim.run.session_id.clone().unwrap_or_else(|| format!("ses_{}", claim.run.id));
    let session = match runtime.store.session(&session_id) {
        Ok(Some(session)) if session.project_id == runtime.project => {
            match runtime.manager.get(&session_id).await {
                Ok(session) => session,
                Err(error) => return fail(format!("cannot restore task session: {error}")),
            }
        }
        Ok(Some(_)) => {
            return fail("deterministic task session belongs to another workspace".to_owned());
        }
        Ok(None) => match runtime
            .manager
            .create(neurust_core::session::CreateOptions {
                id: Some(session_id.clone()),
                title: Some(format!("Scheduled task {}", task.id)),
                agent: task.agent.clone(),
                model: task.model.clone(),
                permission_mode: Some(neurust_core::permission::Mode::AutoAccept),
                ..Default::default()
            })
            .await
        {
            Ok(session) => session,
            Err(error) => return fail(format!("cannot create task session: {error}")),
        },
        Err(error) => return fail(format!("cannot inspect task session: {error}")),
    };
    let selected_model = session
        .model_ref
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_else(|| runtime.describe_model(task.model.as_deref()));
    let (uses_chatgpt_auth, background_usage_allowed) = match runtime.config_walk.lock() {
        Ok(config) => {
            (config.uses_chatgpt_plan_auth("openai"), config.allows_chatgpt_plan_background_usage())
        }
        Err(_) => return fail("workspace config is unavailable".to_owned()),
    };
    if selected_model.starts_with("openai/") && uses_chatgpt_auth && !background_usage_allowed {
        return fail(
            "scheduled ChatGPT plan use is disabled; explicitly allow `allow_chatgpt_plan_background_usage` in your user security settings"
                .to_owned(),
        );
    }
    let run_service = crate::run_service::RunService::new(&runtime);
    if let Err(error) = run_service.install_tool_policy(&session.id, policy.clone()).await {
        return fail(format!("cannot install task policy: {error}"));
    }
    let instruction_overrides = match load_live_task_instructions(&task) {
        Ok(instructions) => instructions,
        Err(error) => return fail(error),
    };
    if let Err(error) =
        run_service.install_instruction_snapshot(&session.id, instruction_overrides).await
    {
        return fail(format!("cannot install live task instructions: {error}"));
    }
    let policy_json = match serde_json::to_string(&policy) {
        Ok(json) => json,
        Err(error) => return fail(error.to_string()),
    };
    match state.store.set_task_run_session(claim, &session.id, &policy_json) {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => return fail(format!("cannot persist task session: {error}")),
    }

    let inbox_id = format!("inbox_{}", claim.run.id);
    let inbox_item = match runtime.store.inbox_item(&inbox_id, &session.id) {
        Ok(item) => item,
        Err(error) => {
            return Some((
                RunState::OutcomeUnknown,
                Some(format!("cannot inspect scheduled prompt recovery state: {error}")),
            ));
        }
    };
    if let Some(item) = inbox_item {
        if item.cancelled_at.is_some() {
            return Some((
                RunState::Cancelled,
                Some("scheduled prompt was cancelled before delivery".to_owned()),
            ));
        }
        if let Some(delivered_at) = item.delivered_at
            && !runtime.manager.is_running(&session.id)
        {
            let page = match runtime.manager.replay(&session.id, 0) {
                Ok(page) => page,
                Err(error) => {
                    return Some((
                        RunState::OutcomeUnknown,
                        Some(format!("cannot inspect delivered scheduled prompt outcome: {error}")),
                    ));
                }
            };
            if let Some((outcome, error)) =
                recovered_delivered_task_outcome(&page.events, delivered_at)
            {
                return Some((outcome, error));
            }
            // Neurust deliberately does not replay a prompt that was already
            // delivered before a process crash. Without a terminal event after
            // this inbox item's delivery, repeating the occurrence could repeat
            // external effects; finish it as uncertain for manual inspection.
            return Some((
                RunState::OutcomeUnknown,
                Some("scheduled prompt was delivered, but no matching terminal event was durable; inspect possible external effects before retrying".to_owned()),
            ));
        }
    }

    let prompt = neurust_core::session::PromptInput {
        id: Some(inbox_id.clone()),
        text: task.prompt.clone(),
        agent: task.agent.clone(),
        delivery: neurust_core::log::Delivery::Queue,
        permission_mode: Some(neurust_core::permission::Mode::AutoAccept),
        policy_generation: Some(claim.run.generation),
        ..Default::default()
    };
    let admission = match run_service
        .admit(&session.id, prompt, Some(neurust_core::permission::Mode::AutoAccept))
        .await
    {
        Ok(admission) => admission,
        Err(error) => return fail(format!("cannot enqueue task prompt: {error}")),
    };
    let mut events = admission.events;
    let mut replay_cursor = crate::run_service::ExecutionCursor::new(admission.replay_cursor);
    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    let stopped = run_service.interrupt_and_wait(
                        &session.id,
                        std::time::Duration::from_secs(5),
                    ).await;
                    return Some(shutdown_task_outcome(stopped));
                }
            }
            observation = run_service.observe_next(&session.id, &mut events, &mut replay_cursor) => {
                match observation {
                    Ok(crate::run_service::ExecutionObservation::Live(event))
                        if is_terminal_execution_event(&event.kind) =>
                    {
                        return Some(task_terminal_result(&event.kind, &event.data));
                    }
                    Ok(crate::run_service::ExecutionObservation::Live(event))
                        if event.kind == neurust_core::bus::kind::SESSION_EXECUTION_PERSISTENCE_FAILED =>
                    {
                        let error = event
                            .data
                            .get("error")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown persistence error");
                        let state = if event.data.get("event_kind").and_then(serde_json::Value::as_str)
                            == Some(neurust_core::bus::kind::SESSION_EXECUTION_STARTED)
                        {
                            RunState::Failed
                        } else {
                            RunState::OutcomeUnknown
                        };
                        return Some((state, Some(format!("execution lifecycle persistence failed: {error}"))));
                    }
                    Ok(crate::run_service::ExecutionObservation::Live(_)
                        | crate::run_service::ExecutionObservation::Pending) => {}
                    Ok(crate::run_service::ExecutionObservation::DurableTerminal(terminal)) => {
                        return Some(task_terminal_result(&terminal.kind, &terminal.data));
                    }
                    Ok(crate::run_service::ExecutionObservation::Gap { .. }) => {
                        let _ = run_service.interrupt_and_wait(
                            &session.id,
                            std::time::Duration::from_secs(5),
                        ).await;
                        return Some((RunState::OutcomeUnknown, Some(
                            "task event stream overflowed before a terminal event was observed".to_owned(),
                        )));
                    }
                    Ok(crate::run_service::ExecutionObservation::Closed) => {
                        return Some((RunState::OutcomeUnknown, Some(
                            "task event stream closed before completion".to_owned(),
                        )));
                    }
                    Err(error) => {
                        return Some((RunState::OutcomeUnknown, Some(
                            format!("cannot reconcile task outcome: {error}"),
                        )));
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                let stopped = run_service.interrupt_and_wait(&session.id, std::time::Duration::from_secs(5)).await;
                if stopped {
                    return Some((RunState::TimedOut, Some(format!("task exceeded its {} second timeout", task.timeout_seconds))));
                }
                return Some((RunState::OutcomeUnknown, Some(format!(
                    "task exceeded its {} second timeout and the worker did not stop within the grace period; inspect possible external effects before retrying",
                    task.timeout_seconds,
                ))));
            }
            _ = heartbeat.tick() => {
                match state.store.renew_task_run_claim(claim, neurust_store::store::now_ms(), TASK_RUN_LEASE_SECONDS) {
                    Ok(true) => {}
                    Ok(false) => {
                        let stopped = run_service
                            .interrupt_and_wait(
                                &session.id,
                                std::time::Duration::from_secs(5),
                            )
                            .await;
                        return task_lease_loss_outcome(stopped);
                    }
                    Err(error) => {
                        let _ = run_service.interrupt_and_wait(&session.id, std::time::Duration::from_secs(5)).await;
                        return Some((RunState::OutcomeUnknown, Some(format!("task lease renewal failed: {error}"))));
                    }
                }
            }
        }
    }
}

fn task_lease_loss_outcome(
    worker_stopped: bool,
) -> Option<(neurust_store::scheduled_tasks::RunState, Option<String>)> {
    use neurust_store::scheduled_tasks::RunState;

    if worker_stopped {
        return None;
    }
    Some((
        RunState::OutcomeUnknown,
        Some(
            "scheduled task lost its lease and the worker did not stop within the grace period; possible external effects must be inspected before retrying"
                .to_owned(),
        ),
    ))
}

fn is_terminal_execution_event(kind: &str) -> bool {
    matches!(
        kind,
        neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED
            | neurust_core::bus::kind::SESSION_EXECUTION_FAILED
            | neurust_core::bus::kind::SESSION_EXECUTION_INTERRUPTED
    )
}

pub(super) fn recovered_task_outcome(
    kind: &str,
    data: &serde_json::Value,
) -> neurust_store::scheduled_tasks::RunState {
    task_terminal_result(kind, data).0
}

pub(super) fn task_terminal_result(
    kind: &str,
    data: &serde_json::Value,
) -> (neurust_store::scheduled_tasks::RunState, Option<String>) {
    use neurust_store::scheduled_tasks::RunState;

    let error = data.get("error").and_then(serde_json::Value::as_str).map(str::to_owned);
    match kind {
        neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED => (RunState::Succeeded, None),
        neurust_core::bus::kind::SESSION_EXECUTION_FAILED
            if data.get("outcome").and_then(serde_json::Value::as_str) == Some("unknown") =>
        {
            (RunState::OutcomeUnknown, error)
        }
        neurust_core::bus::kind::SESSION_EXECUTION_FAILED => (RunState::Failed, error),
        _ => (
            RunState::OutcomeUnknown,
            Some(error.unwrap_or_else(|| {
                "session execution was interrupted after admission; inspect possible external effects before retrying"
                    .to_owned()
            })),
        ),
    }
}

pub(super) fn shutdown_task_outcome(
    worker_stopped: bool,
) -> (neurust_store::scheduled_tasks::RunState, Option<String>) {
    use neurust_store::scheduled_tasks::RunState;

    let error = if worker_stopped {
        "daemon shutdown stopped this scheduled occurrence; retry it manually if needed"
    } else {
        "daemon shutdown could not confirm the worker stopped; this occurrence remains cancelled and requires inspection before manual retry"
    };
    (RunState::Cancelled, Some(error.to_owned()))
}

fn recovered_delivered_task_outcome(
    events: &[neurust_core::log::Event],
    delivered_at: i64,
) -> Option<(neurust_store::scheduled_tasks::RunState, Option<String>)> {
    let started = events.iter().find(|event| {
        // Both timestamps have millisecond precision. Equality cannot prove
        // which prompt owned the start, so leave that edge case uncertain.
        event.created_at > delivered_at
            && event.kind == neurust_core::bus::kind::SESSION_EXECUTION_STARTED
    })?;
    let execution_id = started.seq;
    let event = events.iter().find(|event| {
        if event.seq <= execution_id || !is_terminal_execution_event(&event.kind) {
            return false;
        }
        serde_json::from_str::<serde_json::Value>(&event.payload)
            .ok()
            .and_then(|data| data.get("execution_id").and_then(serde_json::Value::as_i64))
            == Some(execution_id)
    })?;
    let data = serde_json::from_str::<serde_json::Value>(&event.payload).ok()?;
    let outcome = recovered_task_outcome(&event.kind, &data);
    let error = data.get("error").and_then(serde_json::Value::as_str).map(str::to_owned);
    Some((outcome, error))
}

#[cfg(test)]
mod tests {
    use super::{recovered_delivered_task_outcome, task_lease_loss_outcome, task_terminal_result};
    use neurust_store::scheduled_tasks::{Definition, Run, RunState};

    fn event(
        seq: i64,
        created_at: i64,
        kind: &str,
        data: serde_json::Value,
    ) -> neurust_core::log::Event {
        neurust_core::log::Event {
            id: format!("event-{seq}"),
            aggregate_id: "session-stable".to_owned(),
            seq,
            kind: kind.to_owned(),
            payload: data.to_string(),
            created_at,
        }
    }

    #[test]
    fn recovery_ignores_a_previous_occurrence_terminal_on_a_stable_session() {
        let events = [
            event(
                1,
                900,
                neurust_core::bus::kind::SESSION_EXECUTION_STARTED,
                serde_json::json!({}),
            ),
            event(
                2,
                950,
                neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED,
                serde_json::json!({"execution_id": 1}),
            ),
            event(
                3,
                1_100,
                neurust_core::bus::kind::SESSION_EXECUTION_STARTED,
                serde_json::json!({}),
            ),
            event(
                4,
                1_200,
                neurust_core::bus::kind::SESSION_EXECUTION_FAILED,
                serde_json::json!({"execution_id": 3, "outcome": "failed"}),
            ),
        ];

        let (outcome, _) = recovered_delivered_task_outcome(&events, 1_000).expect("matching run");

        assert_eq!(outcome, RunState::Failed);
    }

    #[test]
    fn recovery_does_not_infer_success_from_a_terminal_before_delivery() {
        let events = [
            event(
                1,
                900,
                neurust_core::bus::kind::SESSION_EXECUTION_STARTED,
                serde_json::json!({}),
            ),
            event(
                2,
                950,
                neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED,
                serde_json::json!({"execution_id": 1}),
            ),
        ];

        assert!(recovered_delivered_task_outcome(&events, 1_000).is_none());
    }

    #[test]
    fn recovery_treats_same_millisecond_terminal_as_uncertain() {
        let events = [
            event(
                1,
                1_000,
                neurust_core::bus::kind::SESSION_EXECUTION_STARTED,
                serde_json::json!({}),
            ),
            event(
                2,
                1_100,
                neurust_core::bus::kind::SESSION_EXECUTION_SUCCEEDED,
                serde_json::json!({"execution_id": 1}),
            ),
        ];

        assert!(recovered_delivered_task_outcome(&events, 1_000).is_none());
    }

    #[test]
    fn unknown_terminal_payload_stays_outcome_unknown_for_scheduled_runs() {
        let (state, error) = task_terminal_result(
            neurust_core::bus::kind::SESSION_EXECUTION_FAILED,
            &serde_json::json!({
                "execution_id": 9,
                "outcome": "unknown",
                "error": "terminal append failed",
            }),
        );
        assert_eq!(state, RunState::OutcomeUnknown);
        assert_eq!(error.as_deref(), Some("terminal append failed"));
    }

    #[test]
    fn lease_loss_requeues_only_after_execution_is_confirmed_stopped() {
        let store = neurust_store::Store::memory().expect("store");
        store
            .activate_task_generation(
                1,
                vec![Definition {
                    id: "daily".into(),
                    enabled: true,
                    config_json: "{}".into(),
                    next_fire_utc: Some(200),
                }],
                100,
            )
            .expect("activate task");
        store
            .record_task_occurrence(
                Run {
                    id: "run_1".into(),
                    task_id: "daily".into(),
                    generation: 1,
                    occurrence_utc: 100,
                    state: RunState::Queued,
                    created_at: 100,
                    session_id: Some("ses_run_1".into()),
                    effective_policy_json: Some("{}".into()),
                    error: None,
                },
                Some(200),
            )
            .expect("record occurrence");
        let claim = store
            .claim_task_run("run_1", "worker-a", 100_000, 30)
            .expect("claim run")
            .expect("claim acquired");

        assert!(task_lease_loss_outcome(true).is_none());
        let (outcome, error) = task_lease_loss_outcome(false).expect("uncertain outcome");
        assert_eq!(outcome, RunState::OutcomeUnknown);
        assert!(error.as_deref().unwrap().contains("did not stop"));
        assert!(
            store
                .finish_task_run(&claim, outcome, 100_001, error.as_deref())
                .expect("persist uncertain outcome")
        );
        assert!(
            store.claimable_task_runs(131_000, 30, 1).expect("query claimable runs").is_empty()
        );
    }
}
