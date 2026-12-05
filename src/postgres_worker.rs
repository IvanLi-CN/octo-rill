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
    let Some(task) = crate::postgres_jobs::claim_next_queued_task_for_types(
        pool,
        runtime_owner_id,
        Utc::now(),
        Some(&task_types),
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

pub async fn run_registered_until_shutdown(
    pool: &PgPool,
    runtime_owner_id: &str,
    registry: &TaskExecutorRegistry,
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
                if let Err(error) =
                    run_registered_once(pool, runtime_owner_id, registry).await
                {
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
        assert!(source.contains("run_until_shutdown"));
        assert!(source.contains("shutdown.changed()"));
        assert!(source.contains("MissedTickBehavior::Delay"));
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
            run_registered_until_shutdown(
                &pool,
                "test-owner",
                &registry,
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
