//! Task-type taxonomy shared by the PostgreSQL admin job surfaces.
//!
//! The PostgreSQL runtime replaced SQLite on 2026-11-21. Imported SQLite rows
//! still live in `public.job_tasks` and use task types the current runtime never
//! produces, so every admin read surface needs one classification instead of the
//! legacy hardcoded lists.
//!
//! [`ADMIN_JOB_TASK_GROUPS`] is the single source of truth: the dashboard
//! rollups, the job center `task_group` filter and the web labels all derive
//! from it. [`LEGACY_TASK_TYPES`] lists imported-only task types; they stay
//! readable in history but never count as current work.

use crate::jobs;

use serde::Serialize;

/// Task types outside the executor registry: PostgreSQL routes write them as
/// tracking rows, so the registry in `postgres_server` never claims them.
///
/// `translation.generate` is the polish executor's historical id: polishing
/// still dispatches under it, so the name is shared, not translation-only.
pub(crate) const TASK_TRANSLATION_GENERATE: &str = "translation.generate";
pub(crate) const TASK_SYNC_REPO_RELEASE: &str = "sync.repo_release";
pub(crate) const TASK_WEBHOOK_PUSH_RECONCILE: &str = "webhook.push.reconcile";

/// Executors registered by `serve_postgres`. The unit tests below require every
/// entry to appear in exactly one [`ADMIN_JOB_TASK_GROUPS`] group.
pub(crate) const POSTGRES_TASK_EXECUTOR_TYPES: &[&str] = &[
    crate::postgres_tasks::TASK_SYNC_STARRED,
    crate::postgres_tasks::TASK_SYNC_RELEASES,
    TASK_SYNC_REPO_RELEASE,
    crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
    jobs::TASK_SYNC_ALL,
    jobs::TASK_SYNC_ACCESS_REFRESH,
    jobs::TASK_WEBHOOK_PUSH_MANAGE,
    TASK_WEBHOOK_PUSH_RECONCILE,
    jobs::TASK_BRIEF_GENERATE,
    jobs::TASK_BRIEF_DAILY_SLOT,
    crate::postgres_tasks::TASK_BRIEF_REFRESH_CONTENT,
    crate::postgres_tasks::TASK_BRIEF_HISTORY_RECOMPUTE,
    TASK_TRANSLATION_GENERATE,
    crate::postgres_tasks::TASK_POLISH_BACKFILL,
];

/// One imported-only task type and the label history renders for it.
#[derive(Debug, Serialize)]
pub(crate) struct AdminJobLegacyTaskType {
    pub(crate) task_type: &'static str,
    pub(crate) label: &'static str,
}

/// Imported SQLite task types the PostgreSQL runtime never writes.
///
/// They remain in history so the job center can explain past failures, but the
/// overview counters and dashboard rollups exclude them. Labels live here for
/// the same reason runtime labels live on [`AdminJobTaskTypeSpec`]: no reader
/// keeps a second type-to-label table.
pub(crate) const LEGACY_TASK_TYPES: &[AdminJobLegacyTaskType] = &[
    AdminJobLegacyTaskType {
        task_type: crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS,
        label: "订阅同步",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_SUMMARIZE_RELEASE_SMART_BATCH,
        label: "批量润色 Release",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_RELEASE_EVIDENCE,
        label: "差异证据采集",
    },
    AdminJobLegacyTaskType {
        task_type: crate::jobs::TASK_SYNC_STARRED_DELTA,
        label: "星标增量同步",
    },
    AdminJobLegacyTaskType {
        task_type: crate::jobs::TASK_SYNC_STARRED_RECONCILE,
        label: "星标全量对账",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_WEBHOOK_PUSH_AUDIT,
        label: "Webhook 定时巡查",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_TRANSLATE_RELEASE,
        label: "翻译 Release",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_TRANSLATE_RELEASE_BATCH,
        label: "批量翻译 Release",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_TRANSLATE_RELEASE_DETAIL,
        label: "翻译 Release 详情",
    },
    AdminJobLegacyTaskType {
        task_type: jobs::TASK_TRANSLATE_NOTIFICATION,
        label: "翻译通知",
    },
];

/// How a task type enters the queue. The job center exposes these as the
/// `scheduled`, `user_sync` and `realtime` list tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminJobTaskLane {
    Scheduled,
    UserSync,
    Realtime,
}

#[derive(Debug)]
pub(crate) struct AdminJobTaskTypeSpec {
    pub(crate) task_type: &'static str,
    pub(crate) label: &'static str,
    pub(crate) lane: AdminJobTaskLane,
    /// Whether an operator may start this type by hand.
    ///
    /// Declared on the spec rather than kept in a second allowlist: a type that
    /// accepts a manual trigger and a type that exists in the taxonomy can then
    /// never disagree about the same task type.
    pub(crate) triggerable: bool,
    /// Parameter form the job center renders before a manual trigger.
    pub(crate) trigger_params: &'static [AdminJobTriggerParam],
}

/// One field of a manual-trigger form.
///
/// The declaration is the contract: the server validates the submitted value
/// against the same bounds the form shows, so a form and its validation cannot
/// drift apart the way the frontend task-type lists did.
#[derive(Debug)]
pub(crate) struct AdminJobTriggerParam {
    pub(crate) name: &'static str,
    pub(crate) label: &'static str,
    pub(crate) kind: AdminJobTriggerParamKind,
}

#[derive(Debug)]
pub(crate) enum AdminJobTriggerParamKind {
    /// Bounded integer. Both ends are inclusive.
    Integer { min: i64, max: i64, default: i64 },
}

#[derive(Debug)]
pub(crate) struct AdminJobTaskGroup {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) task_types: &'static [AdminJobTaskTypeSpec],
}

const fn spec(
    task_type: &'static str,
    label: &'static str,
    lane: AdminJobTaskLane,
) -> AdminJobTaskTypeSpec {
    AdminJobTaskTypeSpec {
        task_type,
        label,
        lane,
        triggerable: false,
        trigger_params: &[],
    }
}

/// Declare a task type that an operator may also trigger by hand.
///
/// An empty `trigger_params` is valid: the job center then renders a
/// confirmation instead of a form.
const fn spec_with_params(
    task_type: &'static str,
    label: &'static str,
    lane: AdminJobTaskLane,
    trigger_params: &'static [AdminJobTriggerParam],
) -> AdminJobTaskTypeSpec {
    AdminJobTaskTypeSpec {
        task_type,
        label,
        lane,
        triggerable: true,
        trigger_params,
    }
}

const fn int_param(
    name: &'static str,
    label: &'static str,
    min: i64,
    max: i64,
    default: i64,
) -> AdminJobTriggerParam {
    AdminJobTriggerParam {
        name,
        label,
        kind: AdminJobTriggerParamKind::Integer { min, max, default },
    }
}

/// Page bound for one manual `polish.backfill` trigger.
///
/// The scheduled lane advances one small page per hour; a hand trigger is the
/// operator asking for progress now, so it may cover more Releases in one run.
/// The ceiling keeps a single click from admitting a burst the provider cannot
/// absorb: each Release expands into up to three audience variants.
const POLISH_BACKFILL_TRIGGER_MAX_PAGE: i64 = 100;
const POLISH_BACKFILL_TRIGGER_DEFAULT_PAGE: i64 = 25;

const POLISH_BACKFILL_TRIGGER_PARAMS: &[AdminJobTriggerParam] = &[int_param(
    "page_size",
    "单次扫描 Release 数",
    POLISH_BACKFILL_TRIGGER_DEFAULT_PAGE,
    POLISH_BACKFILL_TRIGGER_MAX_PAGE,
    POLISH_BACKFILL_TRIGGER_DEFAULT_PAGE,
)];

/// Group -> label -> task types for the current PostgreSQL runtime.
///
/// `brief.*` tracking rows are written by the PostgreSQL runtime itself (the
/// brief executors), so they are current even though no worker executor claims
/// them. `polish.backfill` and the shared polish executor id
/// [`TASK_TRANSLATION_GENERATE`] live under operations now that translation is
/// retired.
pub(crate) const ADMIN_JOB_TASK_GROUPS: &[AdminJobTaskGroup] = &[
    AdminJobTaskGroup {
        key: "sync",
        label: "同步",
        task_types: &[
            spec(
                crate::postgres_tasks::TASK_SYNC_STARRED,
                "同步 Star",
                AdminJobTaskLane::UserSync,
            ),
            spec(
                crate::postgres_tasks::TASK_SYNC_RELEASES,
                "同步 Release",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
                "同步通知",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                TASK_SYNC_REPO_RELEASE,
                "同步仓库 Release",
                AdminJobTaskLane::Realtime,
            ),
            spec(jobs::TASK_SYNC_ALL, "全量同步", AdminJobTaskLane::Realtime),
            spec(
                jobs::TASK_SYNC_ACCESS_REFRESH,
                "访问增量同步",
                AdminJobTaskLane::Realtime,
            ),
        ],
    },
    AdminJobTaskGroup {
        key: "briefs",
        label: "日报",
        task_types: &[
            spec(
                jobs::TASK_BRIEF_DAILY_SLOT,
                "定时日报",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                jobs::TASK_BRIEF_GENERATE,
                "日报生成",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                crate::postgres_tasks::TASK_BRIEF_REFRESH_CONTENT,
                "日报内容修复",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                crate::postgres_tasks::TASK_BRIEF_HISTORY_RECOMPUTE,
                "日报历史重算",
                AdminJobTaskLane::Scheduled,
            ),
        ],
    },
    AdminJobTaskGroup {
        key: "operations",
        label: "运维",
        task_types: &[
            spec(
                jobs::TASK_WEBHOOK_PUSH_MANAGE,
                "Webhook 管理",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                TASK_WEBHOOK_PUSH_RECONCILE,
                "Webhook 对账",
                AdminJobTaskLane::Realtime,
            ),
            spec(
                jobs::TASK_RETRY_RECENT_FAILURES,
                "失败数据重试",
                AdminJobTaskLane::Scheduled,
            ),
            spec(
                jobs::TASK_RELEASE_READING_BACKFILL,
                "阅读回填",
                AdminJobTaskLane::Scheduled,
            ),
            spec_with_params(
                crate::postgres_tasks::TASK_POLISH_BACKFILL,
                "润色受众变体回填",
                AdminJobTaskLane::Scheduled,
                POLISH_BACKFILL_TRIGGER_PARAMS,
            ),
            spec(
                TASK_TRANSLATION_GENERATE,
                "润色生成",
                AdminJobTaskLane::Realtime,
            ),
        ],
    },
];

/// How the runtime consumes a task type: the claim loop that owns it.
///
/// This is deliberately not a `lane`: `lane` already names the reading mode in
/// the product and [`AdminJobTaskLane`] names how a type enters the queue. A
/// consumer group answers a different question — which types share one claim
/// loop.
///
/// Exactly one loop per group, always. A group's throughput comes from how fast
/// its executor finishes a task, never from loop count: `sync.releases` already
/// bounds its own in-flight requests with `repo_release_worker_concurrency`, so
/// extra loops would multiply that budget instead of sharing it.
#[derive(Debug)]
pub(crate) struct AdminJobConsumerGroup {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) task_types: &'static [&'static str],
}

/// Group -> label -> task types for the current PostgreSQL runtime.
///
/// This is the single declaration the claim loops, the plan-task catalogue and
/// the job center's queue view all derive from. It replaces the single FIFO
/// consumer: one long task used to block every other task type.
pub(crate) const ADMIN_JOB_CONSUMER_GROUPS: &[AdminJobConsumerGroup] = &[
    AdminJobConsumerGroup {
        key: "star",
        label: "星标与账号采集",
        task_types: &[
            crate::postgres_tasks::TASK_SYNC_STARRED,
            crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS,
            jobs::TASK_SYNC_ALL,
            jobs::TASK_SYNC_ACCESS_REFRESH,
        ],
    },
    AdminJobConsumerGroup {
        key: "release",
        label: "Release 同步与仓库刷新",
        task_types: &[
            crate::postgres_tasks::TASK_SYNC_RELEASES,
            TASK_SYNC_REPO_RELEASE,
        ],
    },
    AdminJobConsumerGroup {
        key: "brief",
        label: "日报",
        task_types: &[
            jobs::TASK_BRIEF_DAILY_SLOT,
            jobs::TASK_BRIEF_GENERATE,
            crate::postgres_tasks::TASK_BRIEF_REFRESH_CONTENT,
            crate::postgres_tasks::TASK_BRIEF_HISTORY_RECOMPUTE,
        ],
    },
    AdminJobConsumerGroup {
        key: "polish",
        label: "润色",
        task_types: &[
            TASK_TRANSLATION_GENERATE,
            crate::postgres_tasks::TASK_POLISH_BACKFILL,
        ],
    },
    AdminJobConsumerGroup {
        key: "ops",
        label: "运维",
        task_types: &[
            jobs::TASK_WEBHOOK_PUSH_MANAGE,
            TASK_WEBHOOK_PUSH_RECONCILE,
            jobs::TASK_RETRY_RECENT_FAILURES,
            jobs::TASK_RELEASE_READING_BACKFILL,
        ],
    },
];

/// The aggregate row the job center and the queue history both show beside the
/// per-group ones: every consumer group folded together.
///
/// It lives in the declaration because the history stores it per sample; a
/// client that summed the groups itself would drop any group whose sources
/// failed to answer and silently report a smaller total.
pub(crate) const ADMIN_JOB_CONSUMER_TOTAL: AdminJobConsumerGroup = AdminJobConsumerGroup {
    key: "total",
    label: "合计",
    task_types: &[],
};

/// What the worker has to spawn: one claim loop per group, with its allow-list.
///
/// Keeping the plan in the declaration's file means a new group cannot be
/// declared without a loop, and no loop can exist without a declaration.
pub(crate) fn consumer_group_loop_plan() -> Vec<(&'static str, Vec<String>)> {
    consumer_groups()
        .map(|group| (group.key, consumer_group_claim_types(group.key)))
        .collect()
}

pub(crate) fn consumer_groups() -> impl Iterator<Item = &'static AdminJobConsumerGroup> {
    ADMIN_JOB_CONSUMER_GROUPS.iter()
}

pub(crate) fn find_consumer_group(key: &str) -> Option<&'static AdminJobConsumerGroup> {
    ADMIN_JOB_CONSUMER_GROUPS
        .iter()
        .find(|group| group.key == key)
}

/// The consumer group that owns a task type, if any.
///
/// `None` means the type belongs to no group: imported history, or a type that
/// was added without a group. Only a group's types count as queue depth.
pub(crate) fn consumer_group_for_task_type(
    task_type: &str,
) -> Option<&'static AdminJobConsumerGroup> {
    ADMIN_JOB_CONSUMER_GROUPS
        .iter()
        .find(|group| group.task_types.contains(&task_type))
}

/// Task types the queue view and the list filter group under `key`, including
/// declared types that have no executor yet. Only claim loops intersect with
/// the executor list; the segment count and the drill-down must agree.
pub(crate) fn consumer_group_task_types(key: &str) -> Vec<String> {
    find_consumer_group(key)
        .map(|group| {
            group
                .task_types
                .iter()
                .map(|task_type| (*task_type).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Claim allow-list for one consumer group, in the worker's claim contract shape.
///
/// An unknown key yields an empty list, which the claim path treats as "claim
/// nothing": a partially migrated worker must not pick up unowned work.
pub(crate) fn consumer_group_claim_types(key: &str) -> Vec<String> {
    find_consumer_group(key)
        .map(|group| {
            group
                .task_types
                .iter()
                // The queue view groups every declared type, but a loop may
                // only claim types that have a PostgreSQL executor: a parked
                // `release.reading_backfill` row must stay queued instead of
                // being claimed and failed.
                .filter(|task_type| POSTGRES_TASK_EXECUTOR_TYPES.contains(task_type))
                .map(|task_type| (*task_type).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn runtime_task_specs() -> impl Iterator<Item = &'static AdminJobTaskTypeSpec> {
    ADMIN_JOB_TASK_GROUPS
        .iter()
        .flat_map(|group| group.task_types.iter())
}

pub(crate) fn runtime_task_types() -> impl Iterator<Item = &'static str> {
    runtime_task_specs().map(|spec| spec.task_type)
}

pub(crate) fn find_group(key: &str) -> Option<&'static AdminJobTaskGroup> {
    ADMIN_JOB_TASK_GROUPS.iter().find(|group| group.key == key)
}

pub(crate) fn group_for_task_type(task_type: &str) -> Option<&'static AdminJobTaskGroup> {
    ADMIN_JOB_TASK_GROUPS.iter().find(|group| {
        group
            .task_types
            .iter()
            .any(|spec| spec.task_type == task_type)
    })
}

pub(crate) fn lane_task_types(lane: AdminJobTaskLane) -> impl Iterator<Item = &'static str> {
    runtime_task_specs()
        .filter(move |spec| spec.lane == lane)
        .map(|spec| spec.task_type)
}

/// Task types of one group that the periodic lanes dispatch.
pub(crate) fn scheduled_group_task_types(group_key: &str) -> Vec<&'static str> {
    find_group(group_key)
        .map(|group| {
            group
                .task_types
                .iter()
                .filter(|spec| spec.lane == AdminJobTaskLane::Scheduled)
                .map(|spec| spec.task_type)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn is_legacy_task_type(task_type: &str) -> bool {
    LEGACY_TASK_TYPES
        .iter()
        .any(|legacy| legacy.task_type == task_type)
}

/// Display label for any task type the job center can render.
///
/// Runtime types answer from [`ADMIN_JOB_TASK_GROUPS`], imported history from
/// [`LEGACY_TASK_TYPES`]; an unknown type returns `None` so the caller can fall
/// back to the raw `task_type`.
pub(crate) fn task_type_label(task_type: &str) -> Option<&'static str> {
    runtime_task_specs()
        .find(|spec| spec.task_type == task_type)
        .map(|spec| spec.label)
        .or_else(|| {
            LEGACY_TASK_TYPES
                .iter()
                .find(|legacy| legacy.task_type == task_type)
                .map(|legacy| legacy.label)
        })
}

/// Page bound a `polish.backfill` task should use.
///
/// Reads the validated `page_size` the trigger handler wrote into the task
/// payload, falling back to the scheduled page when absent or out of range. The
/// clamp lives here as well as in validation so a row written by anything other
/// than the trigger handler cannot widen the bound.
pub(crate) fn polish_backfill_page_from_payload_json(payload_json: Option<&str>) -> usize {
    let parsed: serde_json::Value = payload_json
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(serde_json::Value::Null);
    let requested = parsed
        .get("params")
        .and_then(|params| params.get("page_size"))
        .and_then(serde_json::Value::as_i64);
    let resolved = requested.unwrap_or(POLISH_BACKFILL_TRIGGER_DEFAULT_PAGE);
    let clamped = resolved.clamp(
        POLISH_BACKFILL_TRIGGER_DEFAULT_PAGE,
        POLISH_BACKFILL_TRIGGER_MAX_PAGE,
    );
    usize::try_from(clamped).unwrap_or(crate::postgres_content::POLISH_ADMISSION_CAP)
}

/// Validate a submitted trigger form against the type's declaration.
///
/// Returns the resolved parameters (defaults applied) or a message naming the
/// offending field. Unknown keys are rejected so a stale form cannot silently
/// submit a parameter the server would ignore.
pub(crate) fn validate_trigger_params(
    spec: &AdminJobTaskTypeSpec,
    submitted: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let empty = serde_json::Map::new();
    let submitted = submitted.unwrap_or(&empty);
    for key in submitted.keys() {
        if !spec.trigger_params.iter().any(|param| param.name == key) {
            return Err(format!("unknown parameter: {key}"));
        }
    }
    let mut resolved = serde_json::Map::new();
    for param in spec.trigger_params {
        let AdminJobTriggerParamKind::Integer { min, max, default } = &param.kind;
        let value = match submitted.get(param.name) {
            None => *default,
            Some(raw) => raw
                .as_i64()
                .ok_or_else(|| format!("{} must be an integer", param.name))?,
        };
        if value < *min || value > *max {
            return Err(format!("{} must be between {min} and {max}", param.name));
        }
        resolved.insert(param.name.to_owned(), serde_json::Value::from(value));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_params_apply_defaults_and_clamp() {
        let spec = runtime_task_specs()
            .find(|spec| spec.task_type == crate::postgres_tasks::TASK_POLISH_BACKFILL)
            .expect("polish backfill spec");
        let resolved = validate_trigger_params(spec, None).expect("defaults accepted");
        assert_eq!(resolved.get("page_size").and_then(|v| v.as_i64()), Some(25));

        let mut submitted = serde_json::Map::new();
        submitted.insert("page_size".to_owned(), serde_json::Value::from(100));
        let resolved = validate_trigger_params(spec, Some(&submitted)).expect("max accepted");
        assert_eq!(
            resolved.get("page_size").and_then(|v| v.as_i64()),
            Some(100)
        );

        submitted.insert("page_size".to_owned(), serde_json::Value::from(101));
        assert!(validate_trigger_params(spec, Some(&submitted)).is_err());

        submitted.insert("page_size".to_owned(), serde_json::Value::from(0));
        assert!(validate_trigger_params(spec, Some(&submitted)).is_err());

        let mut unknown = serde_json::Map::new();
        unknown.insert("nope".to_owned(), serde_json::Value::from(1));
        assert!(validate_trigger_params(spec, Some(&unknown)).is_err());
    }

    #[test]
    fn scheduled_lane_excludes_realtime_types() {
        // The plan-task column lists the scheduled lane; anything else would show
        // an empty record list when selected, because the records query filters
        // by task_group=scheduled.
        let scheduled: Vec<&str> = runtime_task_specs()
            .filter(|spec| spec.lane == AdminJobTaskLane::Scheduled)
            .map(|spec| spec.task_type)
            .collect();
        assert!(scheduled.contains(&crate::postgres_tasks::TASK_POLISH_BACKFILL));
        assert!(!scheduled.contains(&TASK_TRANSLATION_GENERATE));
        assert!(!scheduled.contains(&crate::postgres_tasks::TASK_SYNC_STARRED));
    }

    #[test]
    fn triggerability_is_part_of_the_spec() {
        let spec = |task_type: &str| {
            runtime_task_specs()
                .find(|spec| spec.task_type == task_type)
                .expect("runtime task type")
        };
        assert!(spec(crate::postgres_tasks::TASK_POLISH_BACKFILL).triggerable);
        assert!(!spec(crate::postgres_tasks::TASK_SYNC_RELEASES).triggerable);
    }

    #[test]
    fn every_declared_task_type_has_a_label() {
        for spec in runtime_task_specs() {
            assert_eq!(task_type_label(spec.task_type), Some(spec.label));
        }
        for legacy in LEGACY_TASK_TYPES {
            assert_eq!(task_type_label(legacy.task_type), Some(legacy.label));
        }
        assert_eq!(task_type_label("unknown.task.type"), None);
    }

    #[test]
    fn backfill_page_falls_back_and_clamps() {
        assert_eq!(polish_backfill_page_from_payload_json(None), 25);
        assert_eq!(
            polish_backfill_page_from_payload_json(Some(r#"{"params":{"page_size":5000}}"#)),
            100
        );
        assert_eq!(
            polish_backfill_page_from_payload_json(Some(r#"{"params":{"page_size":1}}"#)),
            25
        );
        assert_eq!(
            polish_backfill_page_from_payload_json(Some(r#"{"params":{"page_size":80}}"#)),
            80
        );
        assert_eq!(polish_backfill_page_from_payload_json(Some("not json")), 25);
    }

    #[test]
    fn registered_executors_appear_in_exactly_one_group() {
        for task_type in POSTGRES_TASK_EXECUTOR_TYPES {
            let matches = ADMIN_JOB_TASK_GROUPS
                .iter()
                .filter(|group| {
                    group
                        .task_types
                        .iter()
                        .any(|spec| spec.task_type == *task_type)
                })
                .count();
            assert_eq!(matches, 1, "{task_type} must belong to exactly one group");
        }
    }

    #[test]
    fn runtime_task_types_are_unique_and_not_legacy() {
        let mut seen = Vec::new();
        for task_type in runtime_task_types() {
            assert!(
                !seen.contains(&task_type),
                "{task_type} appears in more than one group"
            );
            assert!(
                !is_legacy_task_type(task_type),
                "{task_type} is both current and legacy"
            );
            seen.push(task_type);
        }
    }

    #[test]
    fn groups_cover_sync_briefs_and_operations() {
        let keys = ADMIN_JOB_TASK_GROUPS
            .iter()
            .map(|group| group.key)
            .collect::<Vec<_>>();
        assert_eq!(keys, vec!["sync", "briefs", "operations"]);
        for group in ADMIN_JOB_TASK_GROUPS {
            assert!(!group.task_types.is_empty(), "group {} is empty", group.key);
        }
        assert!(runtime_task_types().any(|task_type| task_type == TASK_TRANSLATION_GENERATE));
        assert!(
            group_for_task_type(crate::postgres_tasks::TASK_POLISH_BACKFILL)
                .is_some_and(|group| group.key == "operations")
        );
        assert!(!runtime_task_types().any(|task_type| task_type.starts_with("translate.")));
        assert!(
            !runtime_task_types()
                .any(|task_type| task_type == crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS)
        );
    }

    #[test]
    fn legacy_types_are_outside_every_group_and_lane() {
        for legacy in LEGACY_TASK_TYPES {
            assert!(
                group_for_task_type(legacy.task_type).is_none(),
                "{} must not be a runtime task type",
                legacy.task_type
            );
            assert!(is_legacy_task_type(legacy.task_type));
        }
        assert!(is_legacy_task_type(
            crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS
        ));
        assert!(!is_legacy_task_type(TASK_TRANSLATION_GENERATE));
        assert!(!is_legacy_task_type("unknown.task.type"));
    }

    #[test]
    fn lanes_partition_the_runtime_task_types() {
        let scheduled = lane_task_types(AdminJobTaskLane::Scheduled).collect::<Vec<_>>();
        let user_sync = lane_task_types(AdminJobTaskLane::UserSync).collect::<Vec<_>>();
        let realtime = lane_task_types(AdminJobTaskLane::Realtime).collect::<Vec<_>>();
        assert!(scheduled.contains(&jobs::TASK_BRIEF_DAILY_SLOT));
        assert!(scheduled.contains(&jobs::TASK_BRIEF_GENERATE));
        assert!(!scheduled.contains(&crate::postgres_tasks::TASK_SYNC_STARRED));
        assert_eq!(user_sync, vec![crate::postgres_tasks::TASK_SYNC_STARRED]);
        assert!(realtime.contains(&TASK_TRANSLATION_GENERATE));
        assert!(realtime.contains(&TASK_SYNC_REPO_RELEASE));
        assert_eq!(
            scheduled.len() + user_sync.len() + realtime.len(),
            runtime_task_specs().count()
        );
    }

    #[test]
    fn scheduled_sync_lane_uses_current_release_and_notification_types() {
        let sync = scheduled_group_task_types("sync");
        assert_eq!(
            sync,
            vec![
                crate::postgres_tasks::TASK_SYNC_RELEASES,
                crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS
            ]
        );
        assert!(!sync.contains(&crate::postgres_tasks::TASK_SYNC_SUBSCRIPTIONS));
        assert!(!sync.contains(&crate::postgres_tasks::TASK_SYNC_STARRED));
        assert!(scheduled_group_task_types("unknown").is_empty());
    }

    #[test]
    fn consumer_groups_partition_the_runtime_task_types() {
        let keys = consumer_groups().map(|group| group.key).collect::<Vec<_>>();
        assert_eq!(keys, vec!["star", "release", "brief", "polish", "ops"]);
        for spec in runtime_task_specs() {
            let owners = consumer_groups()
                .filter(|group| group.task_types.contains(&spec.task_type))
                .count();
            assert_eq!(
                owners, 1,
                "{} must belong to exactly one consumer group",
                spec.task_type
            );
        }
        for group in consumer_groups() {
            assert!(!group.task_types.is_empty(), "group {} is empty", group.key);
        }
    }

    #[test]
    fn consumer_group_assignment_matches_the_declared_surface() {
        let group_of =
            |task_type: &str| consumer_group_for_task_type(task_type).map(|group| group.key);
        assert_eq!(
            group_of(crate::postgres_tasks::TASK_SYNC_STARRED),
            Some("star")
        );
        assert_eq!(
            group_of(crate::postgres_tasks::TASK_SYNC_NOTIFICATIONS),
            Some("star")
        );
        assert_eq!(group_of(jobs::TASK_SYNC_ALL), Some("star"));
        assert_eq!(group_of(jobs::TASK_SYNC_ACCESS_REFRESH), Some("star"));
        assert_eq!(
            group_of(crate::postgres_tasks::TASK_SYNC_RELEASES),
            Some("release")
        );
        assert_eq!(group_of(TASK_SYNC_REPO_RELEASE), Some("release"));
        assert_eq!(group_of(jobs::TASK_BRIEF_DAILY_SLOT), Some("brief"));
        assert_eq!(group_of(jobs::TASK_BRIEF_GENERATE), Some("brief"));
        assert_eq!(group_of(TASK_TRANSLATION_GENERATE), Some("polish"));
        assert_eq!(
            group_of(crate::postgres_tasks::TASK_POLISH_BACKFILL),
            Some("polish")
        );
        assert_eq!(group_of(jobs::TASK_WEBHOOK_PUSH_MANAGE), Some("ops"));
        assert_eq!(group_of(TASK_WEBHOOK_PUSH_RECONCILE), Some("ops"));
        assert_eq!(group_of(jobs::TASK_RETRY_RECENT_FAILURES), Some("ops"));
        assert_eq!(group_of(jobs::TASK_RELEASE_READING_BACKFILL), Some("ops"));
        assert_eq!(group_of("unknown.task.type"), None);

        assert_eq!(consumer_group_claim_types("polish").len(), 2);
        assert!(consumer_group_claim_types("unknown").is_empty());
    }

    #[test]
    fn consumer_group_claim_types_stay_executable() {
        for group in consumer_groups() {
            for task_type in consumer_group_claim_types(group.key) {
                assert!(
                    POSTGRES_TASK_EXECUTOR_TYPES.contains(&task_type.as_str()),
                    "{} claims {task_type}, which has no PostgreSQL executor",
                    group.key
                );
            }
        }
        // Parked by design until an executor exists: observed in `ops`, never
        // claimed, so the queued row survives instead of being failed.
        let ops = consumer_group_claim_types("ops");
        assert!(!ops.contains(&jobs::TASK_RELEASE_READING_BACKFILL.to_owned()));
        assert!(!ops.contains(&jobs::TASK_RETRY_RECENT_FAILURES.to_owned()));
        let ops_observed = consumer_group_task_types("ops");
        assert!(ops_observed.contains(&jobs::TASK_RELEASE_READING_BACKFILL.to_owned()));
        assert!(ops_observed.contains(&jobs::TASK_RETRY_RECENT_FAILURES.to_owned()));
        assert_eq!(
            consumer_group_for_task_type(jobs::TASK_RELEASE_READING_BACKFILL)
                .map(|group| group.key),
            Some("ops")
        );
    }

    #[test]
    fn every_consumer_group_runs_one_loop_with_a_non_empty_claim_list() {
        let plan = consumer_group_loop_plan();
        assert_eq!(plan.len(), consumer_groups().count());
        for (key, claim_types) in &plan {
            assert!(!claim_types.is_empty(), "group {key} claims nothing");
            assert_eq!(*claim_types, consumer_group_claim_types(key));
        }
        let keys = plan.iter().map(|(key, _)| *key).collect::<Vec<_>>();
        assert_eq!(keys, vec!["star", "release", "brief", "polish", "ops"]);
    }
}
