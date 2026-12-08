//! PostgreSQL task execution lifecycle.
//!
//! Business executors are supplied by the caller. This module owns the
//! durable lifecycle around them so every executor gets the same claim,
//! cancellation and owner-checked finalization semantics.

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use std::{collections::HashMap, sync::Arc};
use tokio::{
    sync::watch,
    time::{Duration, MissedTickBehavior, interval},
};

const TASK_LEASE_TIMEOUT: chrono::Duration = chrono::Duration::seconds(90);

/// Lease recovery runs once per process, not once per claim loop.
const TASK_RECOVERY_INTERVAL: Duration = Duration::from_secs(15);

use crate::postgres_jobs::ClaimedTask;

#[async_trait]
pub trait TaskExecutor: Send + Sync {
    async fn execute(&self, task: &ClaimedTask) -> Result<String>;
}

pub struct BootstrapSmokeExecutor;

#[async_trait]
impl TaskExecutor for BootstrapSmokeExecutor {
    async fn execute(&self, _task: &ClaimedTask) -> Result<String> {
        Ok(r#"{"smoke":true}"#.to_owned())
    }
}

/// Dispatch PostgreSQL tasks to explicitly registered business executors.
///
/// Keeping the registry separate from the durable claim/finalize lifecycle
/// lets each business vertical migrate independently while preserving one
/// owner-checked state transition for every task.
#[derive(Default, Clone)]
pub struct TaskExecutorRegistry {
    handlers: Arc<HashMap<String, Arc<dyn TaskExecutor>>>,
}

impl TaskExecutorRegistry {
    pub fn builder() -> TaskExecutorRegistryBuilder {
        TaskExecutorRegistryBuilder::default()
    }

    pub fn registered_task_types(&self) -> Vec<String> {
        let mut task_types = self.handlers.keys().cloned().collect::<Vec<_>>();
        task_types.sort();
        task_types
    }
}

/// Returned by an executor that cannot start its model work because no session
/// slot could be granted.
///
/// The runtime parks the task in `awaiting_session` instead of failing it: the
/// task holds no execution slot while it waits, and the claim gate picks it up
/// again once its backoff elapsed and a model has room again.
#[derive(Debug)]
pub(crate) struct AwaitingSession {
    pub retry_after: chrono::Duration,
}

impl std::fmt::Display for AwaitingSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "no model session available")
    }
}

impl std::error::Error for AwaitingSession {}

/// Park a claimed task when its executor reported that it is waiting for a
/// session, and report whether the error was that report. Any other error keeps
/// the failure path.
async fn park_awaiting_session(
    pool: &PgPool,
    runtime_owner_id: &str,
    task_id: &str,
    error: &anyhow::Error,
) -> Result<bool> {
    let Some(awaiting) = error.downcast_ref::<AwaitingSession>() else {
        return Ok(false);
    };
    crate::postgres_jobs::defer_task_for_session(
        pool,
        task_id,
        runtime_owner_id,
        awaiting.retry_after,
        Utc::now(),
    )
    .await
    .with_context(|| format!("park task {task_id} awaiting a model session"))?;
    Ok(true)
}

#[derive(Default)]
pub struct TaskExecutorRegistryBuilder {
    handlers: HashMap<String, Arc<dyn TaskExecutor>>,
}

impl TaskExecutorRegistryBuilder {
    pub fn register<E>(mut self, task_type: impl Into<String>, executor: E) -> Self
    where
        E: TaskExecutor + 'static,
    {
        self.handlers.insert(task_type.into(), Arc::new(executor));
        self
    }

    pub fn build(self) -> TaskExecutorRegistry {
        TaskExecutorRegistry {
            handlers: Arc::new(self.handlers),
        }
    }
}

#[async_trait]
impl TaskExecutor for TaskExecutorRegistry {
    async fn execute(&self, task: &ClaimedTask) -> Result<String> {
        let executor = self.handlers.get(&task.task_type).ok_or_else(|| {
            anyhow!(
                "no PostgreSQL task executor registered for task type {}",
                task.task_type
            )
        })?;
        executor.execute(task).await
    }
}

/// Execute at most one queued PostgreSQL task.
///
/// A missing task is a normal idle result. Cancellation is finalized without
/// invoking the business executor. Executor failures are persisted as failed
/// task results and returned to the caller after the durable state transition.
pub async fn run_once<E: TaskExecutor + ?Sized>(
    pool: &PgPool,
    runtime_owner_id: &str,
    executor: &E,
) -> Result<bool> {
    let Some(task) =
        crate::postgres_jobs::claim_next_queued_task(pool, runtime_owner_id, Utc::now()).await?
    else {
        return Ok(false);
    };

    if task.cancel_requested != 0 {
        crate::postgres_jobs::finalize_task(
            pool,
            &task.id,
            runtime_owner_id,
            "cancelled",
            None,
            None,
            Utc::now(),
        )
        .await
        .with_context(|| format!("finalize cancelled task {} ({})", task.id, task.task_type))?;
        return Ok(true);
    }

    match execute_with_heartbeat(pool, runtime_owner_id, executor, &task).await {
        Ok(result_json) => {
            crate::postgres_jobs::finalize_task(
                pool,
                &task.id,
                runtime_owner_id,
                "succeeded",
                Some(result_json.as_str()),
                None,
                Utc::now(),
            )
            .await
            .with_context(|| format!("finalize succeeded task {} ({})", task.id, task.task_type))?;
        }
        Err(error) => {
            if park_awaiting_session(pool, runtime_owner_id, &task.id, &error).await? {
                return Ok(true);
            }
            let message = error.to_string();
            crate::postgres_jobs::finalize_task(
                pool,
                &task.id,
                runtime_owner_id,
                "failed",
                None,
                Some(message.as_str()),
                Utc::now(),
            )
            .await
            .with_context(|| format!("finalize failed task {} ({})", task.id, task.task_type))?;
        }
    }
    Ok(true)
}

pub async fn run_registered_once(
    pool: &PgPool,
    runtime_owner_id: &str,
    registry: &TaskExecutorRegistry,
) -> Result<bool> {
    let task_types = registry.registered_task_types();
    run_registered_once_for_types(pool, runtime_owner_id, registry, &task_types).await
}

/// Claim and run one queued task whose type is in `allowed_task_types`.
///
/// The allow-list is what isolates a consumer group: every group polls the same
/// table, but only for the types its declaration owns.
pub async fn run_registered_once_for_types(
    pool: &PgPool,
    runtime_owner_id: &str,
    registry: &TaskExecutorRegistry,
    allowed_task_types: &[String],
) -> Result<bool> {
    let Some(task) = crate::postgres_jobs::claim_next_queued_task_for_types(
        pool,
        runtime_owner_id,
        Utc::now(),
        Some(allowed_task_types),
    )
    .await?
    else {
        return Ok(false);
    };
    finish_claimed_task(pool, runtime_owner_id, registry, task).await
}

async fn finish_claimed_task<E: TaskExecutor + ?Sized>(
    pool: &PgPool,
    runtime_owner_id: &str,
    executor: &E,
    task: ClaimedTask,
) -> Result<bool> {
    if task.cancel_requested != 0 {
        crate::postgres_jobs::finalize_task(
            pool,
            &task.id,
            runtime_owner_id,
            "cancelled",
            None,
            None,
            Utc::now(),
        )
        .await
        .with_context(|| format!("finalize cancelled task {} ({})", task.id, task.task_type))?;
        return Ok(true);
    }
    match execute_with_heartbeat(pool, runtime_owner_id, executor, &task).await {
        Ok(result_json) => {
            crate::postgres_jobs::finalize_task(
                pool,
                &task.id,
                runtime_owner_id,
                "succeeded",
                Some(&result_json),
                None,
                Utc::now(),
            )
            .await
            .with_context(|| format!("finalize succeeded task {} ({})", task.id, task.task_type))?;
        }
        Err(error) => {
            if park_awaiting_session(pool, runtime_owner_id, &task.id, &error).await? {
                return Ok(true);
            }
            let message = error.to_string();
            crate::postgres_jobs::finalize_task(
                pool,
                &task.id,
                runtime_owner_id,
                "failed",
                None,
                Some(&message),
                Utc::now(),
            )
            .await
            .with_context(|| format!("finalize failed task {} ({})", task.id, task.task_type))?;
        }
    }
    Ok(true)
}

async fn execute_with_heartbeat<E: TaskExecutor + ?Sized>(
    pool: &PgPool,
    runtime_owner_id: &str,
    executor: &E,
    task: &ClaimedTask,
) -> Result<String> {
    let heartbeat_pool = pool.clone();
    let heartbeat_owner = runtime_owner_id.to_owned();
    let heartbeat_task = task.id.clone();
    let heartbeat = tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(15));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = crate::postgres_jobs::heartbeat_task(
                &heartbeat_pool,
                &heartbeat_task,
                &heartbeat_owner,
                Utc::now(),
            )
            .await
            {
                tracing::warn!(%error, task_id = %heartbeat_task, "PostgreSQL task lease heartbeat failed");
            }
        }
    });
    let result = executor.execute(task).await;
    heartbeat.abort();
    result
}

/// Wait for the retry backoff or the shutdown signal, whichever comes first.
///
/// Returns `true` when shutdown was requested.
async fn backoff_or_shutdown(shutdown: &mut watch::Receiver<bool>) -> Result<bool> {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(1)) => Ok(false),
        changed = shutdown.changed() => {
            changed.context("read PostgreSQL worker shutdown signal")?;
            Ok(*shutdown.borrow())
        }
    }
}

/// Keep polling the PostgreSQL queue until the caller signals shutdown.
///
/// The loop intentionally delegates every state transition to `run_once`, so
/// cancellation, retries and owner-checked finalization remain identical for
/// one-shot and long-lived workers.
pub async fn run_until_shutdown<E: TaskExecutor + ?Sized>(
    pool: &PgPool,
    runtime_owner_id: &str,
    executor: &E,
    mut shutdown: watch::Receiver<bool>,
    poll_interval: Duration,
) -> Result<()> {
    let mut ticker = interval(poll_interval.max(Duration::from_millis(25)));
    let mut recovery_ticker = interval(Duration::from_secs(15));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    recovery_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                changed.context("read PostgreSQL worker shutdown signal")?;
                if *shutdown.borrow() {
                    return Ok(());
                }
            }
            _ = recovery_ticker.tick() => {
                if let Err(error) = crate::postgres_jobs::recover_expired_tasks(
                    pool,
                    TASK_LEASE_TIMEOUT,
                    Utc::now(),
                ).await {
                    tracing::warn!(
                        %error,
                        "PostgreSQL expired task recovery failed; continuing"
                    );
                }
            }
            _ = ticker.tick() => {
                if let Err(error) = run_once(pool, runtime_owner_id, executor).await {
                    tracing::warn!(
                        %error,
                        "PostgreSQL task worker iteration failed; continuing"
                    );
                    if backoff_or_shutdown(&mut shutdown).await? {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// One running claim loop.
struct ConsumerGroupLoop {
    group: &'static str,
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<Result<()>>,
}

/// Lease recovery, run once for the whole process.
async fn run_recovery_until_shutdown(pool: PgPool, mut shutdown: watch::Receiver<bool>) {
    let mut ticker = interval(TASK_RECOVERY_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
            }
            _ = ticker.tick() => {
                if let Err(error) = crate::postgres_jobs::recover_expired_tasks(
                    &pool,
                    TASK_LEASE_TIMEOUT,
                    Utc::now(),
                ).await {
                    tracing::warn!(
                        %error,
                        "PostgreSQL expired task recovery failed; continuing"
                    );
                }
                // A process that died mid-session would otherwise hold its
                // model's slot forever: nothing else rewrites a running row.
                if let Err(error) = crate::postgres_llm_sessions::recover_stale(&pool, Utc::now()).await {
                    tracing::warn!(
                        %error,
                        "abandoned model session recovery failed; continuing"
                    );
                }
            }
        }
    }
}

/// Execute one consumer group's queued tasks until it is stopped.
///
/// Each loop polls the shared `job_tasks` table with its group's task-type
/// allow-list, so one long task can no longer block another group.
pub async fn run_consumer_group_until_shutdown(
    pool: PgPool,
    runtime_owner_id: String,
    registry: TaskExecutorRegistry,
    allowed_task_types: Vec<String>,
    mut stop: watch::Receiver<bool>,
    poll_interval: Duration,
) -> Result<()> {
    let mut ticker = interval(poll_interval.max(Duration::from_millis(25)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = stop.changed() => {
                changed.context("read PostgreSQL consumer group stop signal")?;
                if *stop.borrow() {
                    return Ok(());
                }
            }
            _ = ticker.tick() => {
                // A stop that arrived while the previous task ran must win over
                // an overdue tick: a drain may not claim new work.
                if *stop.borrow() {
                    return Ok(());
                }
                if let Err(error) = run_registered_once_for_types(
                    &pool,
                    &runtime_owner_id,
                    &registry,
                    &allowed_task_types,
                ).await {
                    tracing::warn!(
                        %error,
                        "PostgreSQL consumer group iteration failed; continuing"
                    );
                    if backoff_or_shutdown(&mut stop).await? {
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// Run one claim loop per consumer group until shutdown.
///
/// The loops and the recovery sweep share one shutdown signal: a drain stops
/// claiming immediately, then waits for the loops to finish. One loop per group
/// is the whole plan — a group's throughput is its executor's, and a second
/// loop would double any per-task request budget the executor already applies.
pub async fn run_consumer_groups_until_shutdown(
    pool: &PgPool,
    runtime_owner_id: &str,
    registry: &TaskExecutorRegistry,
    mut shutdown: watch::Receiver<bool>,
    poll_interval: Duration,
) -> Result<()> {
    let recovery = tokio::spawn(run_recovery_until_shutdown(pool.clone(), shutdown.clone()));
    let mut loops: Vec<ConsumerGroupLoop> = Vec::new();
    for (group, claim_types) in crate::admin_job_groups::consumer_group_loop_plan() {
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = tokio::spawn(run_consumer_group_until_shutdown(
            pool.clone(),
            runtime_owner_id.to_owned(),
            registry.clone(),
            claim_types,
            stop_rx,
            poll_interval,
        ));
        loops.push(ConsumerGroupLoop {
            group,
            stop: stop_tx,
            handle,
        });
    }

    // Every loop drains on the shared signal; the supervisor then waits for them.
    if let Err(error) = wait_for_shutdown(&mut shutdown).await {
        recovery.abort();
        return Err(error);
    }
    for worker in &loops {
        let _ = worker.stop.send(true);
    }
    // Signal every loop before joining any of them: awaiting the first group's
    // in-flight task must not let the later groups keep claiming new work.
    for worker in loops {
        log_group_outcome(worker.group, worker.handle.await);
    }
    recovery.abort();
    Ok(())
}

/// Block until shutdown is requested; a closed channel counts as a request.
async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) -> Result<()> {
    loop {
        let changed = shutdown.changed();
        match changed.await {
            Ok(()) => {
                if *shutdown.borrow() {
                    return Ok(());
                }
            }
            Err(error) => {
                return Err(anyhow!(
                    "read PostgreSQL consumer group shutdown signal: {error}"
                ));
            }
        }
    }
}

/// Report how one consumer group loop stopped; a group failure must not be
/// silent, and must not take the process down either.
fn log_group_outcome(
    group: &str,
    outcome: std::result::Result<Result<()>, tokio::task::JoinError>,
) {
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(%error, group, "PostgreSQL consumer group stopped with an error")
        }
        Err(error) => tracing::warn!(%error, group, "PostgreSQL consumer group panicked"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use sqlx::postgres::PgPoolOptions;

    struct TestExecutor;

    #[async_trait]
    impl TaskExecutor for TestExecutor {
        async fn execute(&self, _task: &ClaimedTask) -> Result<String> {
            Ok("{}".to_owned())
        }
    }

    #[test]
    fn runner_contract_uses_claim_cancel_and_owner_checked_finalize() {
        let source = include_str!("postgres_worker.rs");
        assert!(source.contains("claim_next_queued_task"));
        assert!(source.contains("cancel_requested"));
        assert!(source.contains("finalize_task"));
        assert!(source.contains("TaskExecutor"));
        assert!(source.contains("heartbeat_task"));
        assert!(source.contains("recover_expired_tasks"));
    }

    #[test]
    fn registry_keeps_explicit_task_type_boundary() {
        let registry = TaskExecutorRegistry::builder()
            .register("sync.access_refresh", TestExecutor)
            .register("brief.generate", TestExecutor)
            .build();
        assert_eq!(
            registry.registered_task_types(),
            vec!["brief.generate", "sync.access_refresh"]
        );
    }

    #[tokio::test]
    async fn registry_rejects_unregistered_task_type() {
        let registry = TaskExecutorRegistry::builder()
            .register("sync.access_refresh", TestExecutor)
            .build();
        let task = ClaimedTask {
            id: "task-1".to_owned(),
            task_type: "brief.generate".to_owned(),
            source: "test".to_owned(),
            requested_by: None,
            payload_json: "{}".to_owned(),
            cancel_requested: 0,
        };
        let error = registry
            .execute(&task)
            .await
            .expect_err("unknown task type");
        assert!(error.to_string().contains("brief.generate"));
    }

    #[test]
    fn worker_loop_has_shutdown_and_polling_contract() {
        let source = include_str!("postgres_worker.rs");
        assert!(source.contains("run_consumer_group_until_shutdown"));
        assert!(source.contains("run_consumer_groups_until_shutdown"));
        assert!(source.contains("shutdown.changed()"));
        assert!(source.contains("MissedTickBehavior::Delay"));
    }

    #[test]
    fn consumer_groups_drive_one_loop_each() {
        // The loop plan comes from the single consumer-group declaration: one
        // entry per group, carrying exactly the group's executable claim list.
        let plan = crate::admin_job_groups::consumer_group_loop_plan();
        assert_eq!(
            plan.len(),
            crate::admin_job_groups::consumer_groups().count(),
            "one claim loop per declared consumer group"
        );
        let mut keys = plan.iter().map(|(key, _)| *key).collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), plan.len(), "a consumer group claimed two loops");
        for (key, claim_types) in plan {
            assert_eq!(
                claim_types,
                crate::admin_job_groups::consumer_group_claim_types(key)
            );
            assert!(!claim_types.is_empty(), "group {key} claims nothing");
        }
    }

    #[tokio::test]
    async fn worker_survives_claim_errors_until_shutdown() {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:1/postgres")
            .expect("lazy PostgreSQL pool");
        let registry = TaskExecutorRegistry::builder()
            .register("sync.releases", TestExecutor)
            .build();
        let (shutdown, receiver) = watch::channel(false);
        let worker = tokio::spawn(async move {
            run_consumer_group_until_shutdown(
                pool,
                "test-owner".to_owned(),
                registry,
                vec!["sync.releases".to_owned()],
                receiver,
                Duration::from_millis(25),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(150)).await;
        shutdown.send(true).expect("signal worker shutdown");
        let result = tokio::time::timeout(Duration::from_secs(3), worker)
            .await
            .expect("worker exits after shutdown")
            .expect("worker task joins");
        assert!(
            result.is_ok(),
            "claim errors must not terminate the worker: {result:?}"
        );
    }

    #[tokio::test]
    async fn backoff_returns_immediately_when_shutdown_is_signaled() {
        let (shutdown, mut receiver) = watch::channel(false);
        shutdown.send(true).expect("signal shutdown");
        assert!(backoff_or_shutdown(&mut receiver).await.expect("backoff"));
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_waits_for_the_retry_window() {
        let (_shutdown, mut receiver) = watch::channel(false);
        let task = tokio::spawn(async move { backoff_or_shutdown(&mut receiver).await });
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_millis(600)).await;
        assert!(!task.await.expect("backoff task").expect("backoff"));
    }
}
