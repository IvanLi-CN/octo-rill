import { type Page, type Route, expect, test } from "@playwright/test";

import { buildMockMeResponse } from "./mockApi";
import {
	TASK_CATALOGUE,
	TASK_LABEL_BY_TYPE,
	TASK_LANE_BY_TYPE,
} from "../src/admin/taskCatalogue.generated";

type MockRequestRule = {
	pathname: string;
	search?: string;
	afterCount?: number;
	times?: number;
};

type MockDelayRule = MockRequestRule & {
	delayMs: number;
};

type MockFailureRule = MockRequestRule & {
	status?: number;
	message?: string;
};

const CURRENT_USER_ID = "2f4k7m9p3x6c8v2a";
/** Anchor for fixtures the queue detail page must see inside its 24h bound. */
const RECENT_TASK_AT = new Date(Date.now() - 60 * 60 * 1000).toISOString();
const RECENT_EVENT_USER_ID = "4h6p9s3t5z8e2x4c";
const LONG_ADMIN_LOGIN = "storybook-admin-with-a-very-long-login-name";

type AdminJobsMockOptions = {
	responseDelayMs?: number;
	delayedPaths?: string[];
	delayRules?: MockDelayRule[];
	failureRules?: MockFailureRule[];
	emitStreamEvents?: boolean;
	emitLlmSchedulerEvents?: boolean;
	emitSubscriptionProgressEvents?: boolean;
	currentUserLogin?: string;
	activityRefreshOnSecondRequest?: boolean;
	realtimeRequests?: URL[];
};

// Mirror of the server's consumer-group declaration, so a drill-down that drops
// the parameter cannot stay green.
const TASK_CONSUMER_GROUP_BY_TYPE: Record<string, string> = {
	"sync.starred": "star",
	"sync.notifications": "star",
	"sync.all": "star",
	"sync.access_refresh": "star",
	"sync.releases": "release",
	"sync.repo_release": "release",
	"brief.daily_slot": "brief",
	"brief.generate": "brief",
	"brief.refresh_content": "brief",
	"brief.history_recompute": "brief",
	"translation.generate": "polish",
	"polish.backfill": "polish",
	"webhook.push.manage": "ops",
	"webhook.push.reconcile": "ops",
	"retry.recent_failures": "ops",
	"release.reading_backfill": "ops",
};

function sleep(ms: number) {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

function json(route: Route, payload: unknown, status = 200) {
	return route.fulfill({
		status,
		contentType: "application/json",
		body: JSON.stringify(payload),
	});
}

function collectionActivityFixture(recordId: string, title: string) {
	const sourceTime = "2026-09-24T11:30:00.000Z";
	const cell = {
		id: recordId,
		title,
		repository: "octo-demo/release-lab",
		source_time: sourceTime,
		polish_status: "ready",
		composite_status: "processing",
	};
	const buckets = Array.from({ length: 12 }, (_, index) => {
		const startedAt = new Date(Date.UTC(2026, 8, 24, index));
		return {
			started_at: startedAt.toISOString(),
			ended_at: new Date(startedAt.getTime() + 60 * 60 * 1000).toISOString(),
			cells: index === 11 ? [cell] : [],
		};
	});
	return {
		kind: "release",
		bucket_minutes: 60,
		bucket_count: 12,
		window_started_at: buckets[0].started_at,
		window_ended_at: buckets[11].ended_at,
		summary: {
			content_count: 1,
			completed_count: 0,
			processing_count: 1,
			exception_count: 0,
			neutral_count: 0,
		},
		buckets,
	};
}

async function installAdminJobsMocks(
	page: Page,
	options: AdminJobsMockOptions = {},
) {
	const currentUserLogin = options.currentUserLogin ?? "octo-admin";
	const tasks = [
		{
			id: "task-failed-1",
			task_type: "brief.daily_slot",
			task_group: "briefs",
			legacy: false,
			status: "failed",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: "mock failed",
			created_at: "2026-02-26T00:00:00Z",
			started_at: "2026-02-26T00:00:10Z",
			finished_at: "2026-02-26T00:01:00Z",
			updated_at: "2026-02-26T00:01:00Z",
		},
		...Array.from({ length: 25 }, (_, index) => ({
			id: `task-sync-bulk-${index}`,
			task_type: "sync.releases",
			task_group: "sync",
			legacy: false,
			status: "succeeded",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T03:00:00Z",
			started_at: "2026-02-26T03:00:05Z",
			finished_at: "2026-02-26T03:01:00Z",
			updated_at: "2026-02-26T03:01:00Z",
		})),
		{
			id: "task-polish-backfill-1",
			task_type: "polish.backfill",
			task_group: "translation",
			legacy: false,
			status: "succeeded",
			source: "scheduler.polish_backfill",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			result_json: JSON.stringify({
				scanned: 25,
				admitted: 61,
				cursor: 12345678,
				complete: false,
				quota_scanned: 0,
				quota_requeued: 0,
			}),
			created_at: "2026-02-26T02:00:00Z",
			started_at: "2026-02-26T02:00:05Z",
			finished_at: "2026-02-26T02:01:00Z",
			updated_at: "2026-02-26T02:01:00Z",
		},
		{
			id: "task-smart-running-1",
			task_type: "sync.repo_release",
			legacy: false,
			status: "running",
			source: "api.summarize_release_smart",
			requested_by: CURRENT_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T01:00:00Z",
			started_at: "2026-02-26T01:00:05Z",
			finished_at: null,
			updated_at: "2026-02-26T01:00:20Z",
		},
		{
			id: "task-smart-batch-1",
			task_type: "summarize.release.smart.batch",
			legacy: true,
			status: "succeeded",
			source: "api.summarize_releases_smart_batch",
			requested_by: CURRENT_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T01:10:00Z",
			started_at: "2026-02-26T01:10:02Z",
			finished_at: "2026-02-26T01:10:40Z",
			updated_at: "2026-02-26T01:10:40Z",
		},
		{
			id: "task-subscriptions-1",
			task_type: "sync.subscriptions",
			task_group: null,
			legacy: true,
			status: "succeeded",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T14:30:00Z",
			started_at: "2026-02-26T14:30:04Z",
			finished_at: "2026-02-26T14:38:10Z",
			updated_at: "2026-02-26T14:38:10Z",
		},
		{
			id: "task-subscriptions-skipped",
			task_type: "sync.subscriptions",
			task_group: null,
			legacy: true,
			status: "succeeded",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T14:40:00Z",
			started_at: "2026-02-26T14:40:01Z",
			finished_at: "2026-02-26T14:40:01Z",
			updated_at: "2026-02-26T14:40:01Z",
		},
		{
			id: "task-access-refresh-1",
			task_type: "sync.access_refresh",
			task_group: "sync",
			legacy: false,
			status: "succeeded",
			source: "dashboard.access_refresh",
			requested_by: CURRENT_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-02-26T15:00:00Z",
			started_at: "2026-02-26T15:00:02Z",
			finished_at: "2026-02-26T15:02:10Z",
			updated_at: "2026-02-26T15:02:10Z",
		},
		{
			id: "task-polish-queued-1",
			task_type: "translation.generate",
			task_group: "translation",
			legacy: false,
			status: "queued",
			source: "user.polish",
			requested_by: CURRENT_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			// Inside the queue detail page's 24h bound, so that page's task
			// table is exercised instead of only its empty state.
			created_at: RECENT_TASK_AT,
			started_at: null,
			finished_at: null,
			updated_at: RECENT_TASK_AT,
		},
	];

	const subscriptionRunItems = [
		{
			schedule_key: "interval:10:1795485000",
			created_at: "2026-02-26T14:50:00Z",
			finished_at: "2026-02-26T14:54:10Z",
			status: "succeeded",
			users: 2,
			releases: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				repositories: 402,
				releases: 1500,
				failed_repositories: 0,
				degraded_tasks: 0,
			},
			notifications: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				notifications: 139,
			},
			tasks: [
				{
					id: "task-sync-releases-1",
					task_type: "sync.releases",
					status: "succeeded",
					user_id: CURRENT_USER_ID,
					created_at: "2026-02-26T14:50:00Z",
					finished_at: "2026-02-26T14:54:10Z",
					error_message: null,
					repositories: 402,
					releases: 1500,
				},
				{
					id: "task-sync-notifications-1",
					task_type: "sync.notifications",
					status: "succeeded",
					user_id: RECENT_EVENT_USER_ID,
					created_at: "2026-02-26T14:50:00Z",
					finished_at: "2026-02-26T14:52:00Z",
					error_message: null,
					notifications: 139,
				},
			],
		},
		{
			schedule_key: "interval:10:1795484400",
			created_at: "2026-02-26T14:40:00Z",
			finished_at: "2026-02-26T14:44:00Z",
			status: "failed",
			users: 1,
			releases: {
				tasks: 1,
				succeeded: 0,
				failed: 1,
				running: 0,
				repositories: 0,
				releases: 0,
				failed_repositories: 0,
				degraded_tasks: 0,
			},
			notifications: {
				tasks: 0,
				succeeded: 0,
				failed: 0,
				running: 0,
				notifications: 0,
			},
			tasks: [
				{
					id: "task-sync-releases-2",
					task_type: "sync.releases",
					status: "failed",
					user_id: CURRENT_USER_ID,
					created_at: "2026-02-26T14:40:00Z",
					finished_at: "2026-02-26T14:44:00Z",
					error_message: "every repository whose read was attempted failed",
				},
			],
		},
		{
			schedule_key: "2026-02-26T14:40",
			created_at: "2026-02-26T14:40:00Z",
			finished_at: "2026-02-26T14:40:01Z",
			status: "skipped",
			users: 0,
			releases: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				repositories: 0,
				releases: 0,
				failed_repositories: 0,
				degraded_tasks: 0,
			},
			notifications: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				notifications: 0,
			},
			tasks: [
				{
					id: "task-subscriptions-skipped",
					task_type: "sync.subscriptions",
					status: "succeeded",
					user_id: null,
					created_at: "2026-02-26T14:40:00Z",
					finished_at: "2026-02-26T14:40:01Z",
					error_message: null,
				},
			],
		},
		{
			schedule_key: "2026-02-26T14:30",
			created_at: "2026-02-26T14:30:00Z",
			finished_at: "2026-02-26T14:38:10Z",
			status: "partial",
			users: 12,
			releases: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				repositories: 11,
				releases: 24,
				failed_repositories: 1,
				degraded_tasks: 1,
			},
			notifications: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				notifications: 192,
			},
			tasks: [
				{
					id: "task-subscriptions-1",
					task_type: "sync.subscriptions",
					status: "succeeded",
					user_id: null,
					created_at: "2026-02-26T14:30:00Z",
					finished_at: "2026-02-26T14:38:10Z",
					error_message: null,
					repositories: 11,
					releases: 24,
					notifications: 192,
				},
			],
		},
	];

	const llmCalls = [
		{
			id: "llm-call-1",
			status: "failed",
			source: "job.api.summarize_release_smart",
			model: "gpt-4o-mini",
			requested_by: CURRENT_USER_ID,
			parent_task_id: "task-smart-running-1",
			parent_task_type: "sync.repo_release",
			max_tokens: 900,
			attempt_count: 3,
			scheduler_wait_ms: 1200,
			first_token_wait_ms: 860,
			duration_ms: 2200,
			input_tokens: 1230,
			output_tokens: 0,
			cached_input_tokens: 640,
			total_tokens: 1230,
			input_messages_json: JSON.stringify([
				{ role: "system", content: "You are a release summarizer." },
				{ role: "user", content: "summarize notes in Chinese" },
				{ role: "assistant", content: "收到，我将输出三条重点。" },
				{ role: "user", content: "请强调排障价值" },
			]),
			output_messages_json: null,
			prompt_text: "prompt 1",
			response_text: null,
			error_text: "mock llm failed",
			failure_class: "transient",
			final_model: "gpt-4o-mini",
			fallback_count: 0,
			retry_scheduled_at: "2026-02-26T02:05:00Z",
			recovery_attempt_count: 0,
			attempt_history: [
				{
					event_type: "attempt.failed",
					status: "failed",
					model: "gpt-4o-mini",
					attempt: 1,
					failure_class: "transient",
					retry_after_ms: 300000,
					from_model: "gpt-4o-mini",
					to_model: null,
					fallback_count: 0,
					created_at: "2026-02-26T02:00:03Z",
				},
			],
			created_at: "2026-02-26T02:00:00Z",
			started_at: "2026-02-26T02:00:01Z",
			finished_at: "2026-02-26T02:00:03Z",
			updated_at: "2026-02-26T02:00:03Z",
		},
		{
			id: "llm-call-2",
			status: "running",
			source: "api.summarize_releases_smart_batch",
			model: "gpt-4o-mini",
			requested_by: CURRENT_USER_ID,
			parent_task_id: "task-smart-batch-1",
			parent_task_type: "summarize.release.smart.batch",
			max_tokens: 900,
			attempt_count: 1,
			scheduler_wait_ms: 80,
			first_token_wait_ms: null,
			duration_ms: null,
			input_tokens: 780,
			output_tokens: null,
			cached_input_tokens: 320,
			total_tokens: null,
			input_messages_json: JSON.stringify([
				{ role: "system", content: "You are a summary assistant." },
				{ role: "user", content: "summarize changes" },
				{ role: "assistant", content: "收到，我将输出三条重点。" },
				{ role: "user", content: "请强调排障价值" },
			]),
			output_messages_json: null,
			prompt_text: "prompt 2",
			response_text: null,
			error_text: null,
			failure_class: null,
			final_model: null,
			fallback_count: 0,
			retry_scheduled_at: null,
			recovery_attempt_count: 0,
			attempt_history: [],
			created_at: "2026-02-26T03:00:00Z",
			started_at: "2026-02-26T03:00:00Z",
			finished_at: null,
			updated_at: "2026-02-26T03:00:00Z",
		},
		{
			id: "llm-call-3",
			status: "queued",
			source: "scheduler.polish_backfill",
			model: "gpt-4o-mini",
			requested_by: null,
			parent_task_id: "task-failed-1",
			parent_task_type: "brief.daily_slot",
			max_tokens: 900,
			attempt_count: 0,
			scheduler_wait_ms: 0,
			first_token_wait_ms: null,
			duration_ms: null,
			input_tokens: null,
			output_tokens: null,
			cached_input_tokens: null,
			total_tokens: null,
			input_messages_json: JSON.stringify([
				{ role: "system", content: "You are a queue placeholder." },
				{ role: "user", content: "queued request" },
			]),
			output_messages_json: null,
			prompt_text: "prompt 3",
			response_text: null,
			error_text: null,
			failure_class: null,
			final_model: null,
			fallback_count: 0,
			retry_scheduled_at: null,
			recovery_attempt_count: 0,
			attempt_history: [],
			created_at: "2026-02-26T04:00:00Z",
			started_at: null,
			finished_at: null,
			updated_at: "2026-02-26T04:00:00Z",
		},
	];
	let llmSchedulerStatus = {
		scheduler_enabled: true,
		llm_models: ["gpt-4o-mini", "gpt-4.1-mini"],
		selected_model_for_new_calls: "gpt-4.1-mini",
		max_concurrency: 2,
		ai_model_context_limit: null as number | null,
		effective_model_input_limit: 1047576,
		effective_model_input_limit_source: "builtin_catalog",
		model_statuses: [
			{
				model: "gpt-4o-mini",
				priority: 1,
				status: "cooldown",
				consecutive_final_failures: 3,
				cooldown_until: "2026-02-26T04:10:00Z",
				effective_input_limit: 128000,
				effective_input_limit_source: "builtin_catalog",
			},
			{
				model: "gpt-4.1-mini",
				priority: 2,
				status: "ready",
				consecutive_final_failures: 0,
				cooldown_until: null,
				effective_input_limit: 1047576,
				effective_input_limit_source: "builtin_catalog",
			},
		],
		available_slots: 1,
		waiting_calls: 1,
		in_flight_calls: 1,
		calls_24h: llmCalls.length,
		failed_24h: llmCalls.filter((item) => item.status === "failed").length,
		avg_wait_ms_24h: 640,
		avg_duration_ms_24h: 1300,
		last_success_at: "2026-02-26T03:00:01Z",
		last_failure_at: "2026-02-26T02:00:03Z",
	};
	const llmActivityStart = new Date("2026-02-24T01:00:00Z");
	const llmActivity = {
		bucket_minutes: 60,
		bucket_count: 50,
		window_started_at: llmActivityStart.toISOString(),
		window_ended_at: new Date(
			llmActivityStart.getTime() + 50 * 3_600_000,
		).toISOString(),
		models: [
			{ model: "gpt-4o-mini", priority: 1, configured: true },
			{ model: "gpt-4.1-mini", priority: 2, configured: true },
		],
		buckets: Array.from({ length: 50 }, (_, index) => {
			const startedAt = new Date(
				llmActivityStart.getTime() + index * 3_600_000,
			);
			return {
				started_at: startedAt.toISOString(),
				ended_at: new Date(startedAt.getTime() + 3_600_000).toISOString(),
				counts: [
					{
						model: "gpt-4o-mini",
						succeeded: index === 49 ? 8 : index % 4 === 0 ? 3 : 0,
						failed: index === 49 ? 2 : 0,
					},
					{
						model: "gpt-4.1-mini",
						succeeded: index === 49 ? 2 : index % 3 === 0 ? 1 : 0,
						failed: index === 49 ? 1 : 0,
					},
				],
			};
		}),
	};
	const shiftedLlmActivity = (hours: number) => {
		const buckets = Array.from(
			{ length: llmActivity.buckets.length },
			(_, index) => {
				const source =
					llmActivity.buckets[
						Math.min(index + hours, llmActivity.buckets.length - 1)
					];
				const startedAt = new Date(
					llmActivityStart.getTime() + (index + hours) * 3_600_000,
				);
				return {
					...source,
					started_at: startedAt.toISOString(),
					ended_at: new Date(startedAt.getTime() + 3_600_000).toISOString(),
				};
			},
		);
		return {
			...llmActivity,
			window_started_at: buckets[0].started_at,
			window_ended_at: buckets.at(-1)?.ended_at ?? llmActivity.window_ended_at,
			buckets,
		};
	};
	let syncRuntimeConfig = {
		sync_auto_fetch_interval_minutes: 10,
		retry_recent_failures_interval_minutes: 10,
		repo_release_worker_concurrency: 5,
		dashboard_release_freshness_profile: "balanced",
		daily_brief_schedule_local_time: "06:00",
		recent_sync_tasks: [
			{
				id: "task-sync-releases",
				task_type: "sync.releases",
				task_group: "sync",
				legacy: false,
				status: "succeeded",
				source: "scheduler",
				skipped: false,
				duration_ms: 70_123,
				created_at: "2026-02-26T14:30:00Z",
				started_at: "2026-02-26T14:30:02Z",
				finished_at: "2026-02-26T14:31:12Z",
			},
		],
	};
	let webhookPushRuntimeConfig = {
		audit_interval_days: 7,
		last_started_at: null,
		next_started_at: null,
	};

	const emitLlmSchedulerEvents = options.emitLlmSchedulerEvents ?? false;
	let llmSchedulerEventDelivered = !emitLlmSchedulerEvents;
	const emitSubscriptionProgressEvents =
		options.emitSubscriptionProgressEvents ?? false;
	let subscriptionProgressEventDelivered = !emitSubscriptionProgressEvents;

	const slots = Array.from({ length: 24 }, (_, hour) => ({
		hour_utc: hour,
		enabled: hour % 2 === 0,
		last_dispatch_at: "2026-02-26T00:00:00Z",
		updated_at: "2026-02-26T00:00:00Z",
	}));

	const delayedPathSet = new Set(options.delayedPaths ?? []);
	const requestCounts = new Map<string, number>();
	const delayRuleCounts = new Map<number, number>();
	const failureRuleCounts = new Map<number, number>();
	const emitStreamEvents = options.emitStreamEvents ?? true;

	function matchesRule(rule: MockRequestRule, url: URL) {
		if (rule.pathname !== url.pathname) {
			return false;
		}
		if (!rule.search) {
			return true;
		}
		return url.search.includes(rule.search);
	}

	function ruleApplies(
		rule: MockRequestRule,
		url: URL,
		ruleCounts: Map<number, number>,
		index: number,
	) {
		if (!matchesRule(rule, url)) {
			return false;
		}
		const nextCount = (ruleCounts.get(index) ?? 0) + 1;
		ruleCounts.set(index, nextCount);
		const afterCount = rule.afterCount ?? 0;
		const times = rule.times ?? Number.POSITIVE_INFINITY;
		return nextCount > afterCount && nextCount <= afterCount + times;
	}

	async function maybeDelay(url: URL) {
		const pathname = url.pathname;
		const nextCount = (requestCounts.get(pathname) ?? 0) + 1;
		requestCounts.set(pathname, nextCount);
		if (
			options.responseDelayMs &&
			options.responseDelayMs > 0 &&
			delayedPathSet.has(pathname) &&
			nextCount > 1
		) {
			await sleep(options.responseDelayMs);
		}

		for (const [index, rule] of (options.delayRules ?? []).entries()) {
			if (ruleApplies(rule, url, delayRuleCounts, index)) {
				await sleep(rule.delayMs);
			}
		}
	}

	function nextFailure(url: URL) {
		for (const [index, rule] of (options.failureRules ?? []).entries()) {
			if (ruleApplies(rule, url, failureRuleCounts, index)) {
				return {
					status: rule.status ?? 500,
					message: rule.message ?? `mock failure for ${url.pathname}`,
				};
			}
		}
		return null;
	}

	let llmActivityRequestCount = 0;
	await page.route("**/api/**", async (route) => {
		const req = route.request();
		const url = new URL(req.url());
		const { pathname } = url;

		await maybeDelay(url);

		const failure = nextFailure(url);
		if (failure) {
			return json(
				route,
				{
					error: {
						message: failure.message,
					},
				},
				failure.status,
			);
		}

		if (req.method() === "GET" && pathname === "/api/me") {
			return json(
				route,
				buildMockMeResponse({
					id: CURRENT_USER_ID,
					github_user_id: 10,
					login: currentUserLogin,
					name: "Octo Admin",
					avatar_url: null,
					email: "admin@example.com",
					is_admin: true,
				}),
			);
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/overview") {
			return json(route, {
				queued: 2,
				running: 1,
				failed_24h: 1,
				succeeded_24h: 3,
				generated_at: "2026-03-01T00:00:00Z",
				queues: [
					{
						key: "star",
						label: "星标与账号采集",
						oldest_wait_seconds: 20,
						failed_24h: 0,
						sources: [
							{
								source: "job_tasks",
								state: "ok",
								awaiting_plan: null,
								queued: 1,
								running: 1,
								awaiting_session: null,
								blocked: null,
							},
						],
					},
					{
						key: "polish",
						label: "润色",
						oldest_wait_seconds: 90,
						failed_24h: 1,
						sources: [
							{
								source: "job_tasks",
								state: "ok",
								awaiting_plan: null,
								queued: 1,
								running: 0,
								awaiting_session: null,
								blocked: null,
							},
							{
								source: "content_work_items",
								state: "unavailable",
								awaiting_plan: null,
								queued: 0,
								running: 0,
								awaiting_session: null,
								blocked: null,
							},
						],
					},
				],
			});
		}

		if (
			req.method() === "GET" &&
			pathname === "/api/admin/jobs/queue-history"
		) {
			const window = url.searchParams.get("window") === "7d" ? "7d" : "24h";
			// The server serves 7d at one point per five minutes.
			const bucketSeconds = window === "7d" ? 300 : 60;
			return json(route, {
				window,
				bucket_seconds: bucketSeconds,
				generated_at: "2026-03-01T00:05:00Z",
				samples: Array.from({ length: 3 }, (_, index) =>
					["total", "star", "polish"].map((consumerGroup) => ({
						bucket_start: `2026-03-01T00:0${index}:00Z`,
						consumer_group: consumerGroup,
						awaiting_plan: null,
						queued: consumerGroup === "polish" ? 1 : 2,
						running: consumerGroup === "star" ? 1 : 0,
						awaiting_session: null,
						blocked: null,
						failed_24h: consumerGroup === "polish" ? 1 : 0,
						oldest_wait_seconds: 30,
					})),
				).flat(),
			});
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/realtime") {
			const status = url.searchParams.get("status") ?? "all";
			const taskType = url.searchParams.get("task_type") ?? "";
			const excludeTaskType = url.searchParams.get("exclude_task_type") ?? "";
			const taskGroup = url.searchParams.get("task_group") ?? "all";
			const consumerGroup = url.searchParams.get("consumer_group") ?? "";
			options.realtimeRequests?.push(url);
			let filtered = tasks.filter((task) => {
				if (status !== "all" && task.status !== status) return false;
				if (
					consumerGroup &&
					consumerGroup !== "all" &&
					TASK_CONSUMER_GROUP_BY_TYPE[task.task_type] !== consumerGroup
				) {
					return false;
				}
				if (taskType && task.task_type !== taskType) return false;
				if (excludeTaskType && task.task_type === excludeTaskType) return false;
				const lane = TASK_LANE_BY_TYPE[task.task_type];
				if (taskGroup === "scheduled") {
					return lane === "scheduled";
				}
				if (taskGroup === "realtime") {
					return !task.legacy && lane === "realtime";
				}
				if (taskGroup === "user_sync") {
					return lane === "user_sync";
				}
				if (taskGroup === "legacy") {
					return task.legacy;
				}
				if (taskGroup !== "all") {
					return task.task_group === taskGroup;
				}
				return true;
			});
			// Mirror the server's optional lower time bound.
			const createdSince = url.searchParams.get("created_since");
			if (createdSince) {
				const since = Date.parse(createdSince);
				filtered = filtered.filter(
					(task) => Date.parse(task.created_at) >= since,
				);
			}
			// Paginate like the server: a client-side filter over one page is the
			// bug this suite guards, so the mock must not hand back every row.
			const pageNumber = Math.max(
				1,
				Number(url.searchParams.get("page") ?? "1"),
			);
			const pageSize = Math.max(
				1,
				Number(url.searchParams.get("page_size") ?? "20"),
			);
			const start = (pageNumber - 1) * pageSize;
			return json(route, {
				items: filtered.slice(start, start + pageSize).map((task) => ({
					...task,
					skipped: task.id === "task-subscriptions-skipped",
					label: TASK_LABEL_BY_TYPE[task.task_type],
				})),
				page: pageNumber,
				page_size: pageSize,
				total: filtered.length,
			});
		}

		if (
			req.method() === "GET" &&
			pathname === "/api/admin/jobs/subscriptions/runs"
		) {
			const page = Number(url.searchParams.get("page") ?? "1");
			const pageSize = Number(url.searchParams.get("page_size") ?? "20");
			const start = (page - 1) * pageSize;
			return json(route, {
				items: subscriptionRunItems
					.slice(start, start + pageSize)
					.map((run) => ({
						...run,
						tasks: run.tasks.map((task) => ({
							...task,
							label: TASK_LABEL_BY_TYPE[task.task_type],
						})),
					})),
				page,
				page_size: pageSize,
				total: subscriptionRunItems.length,
			});
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/events") {
			if (!emitStreamEvents) {
				return route.fulfill({
					status: 200,
					contentType: "text/event-stream",
					body: "",
				});
			}

			const call = llmCalls.find((item) => item.id === "llm-call-2");
			if (call && call.status === "running") {
				call.status = "succeeded";
				call.first_token_wait_ms = 140;
				call.duration_ms = 400;
				call.output_tokens = 160;
				call.total_tokens = 940;
				call.output_messages_json = JSON.stringify([
					{
						role: "assistant",
						content: "- added scheduler status endpoint\n- added call logging",
					},
				]);
				call.response_text = "ok";
				call.finished_at = "2026-02-26T03:00:01Z";
				call.updated_at = "2026-02-26T03:00:01Z";
			}

			const streamBody = [
				"event: job.event",
				`data: ${JSON.stringify({
					event_id: "evt-stream-9001",
					task_id: "task-smart-running-1",
					task_type: "sync.repo_release",
					status: "running",
					event_type: "task.running",
					created_at: "2026-02-26T01:00:05Z",
				})}`,
				"",
				"event: llm.call",
				`data: ${JSON.stringify({
					event_id: "evt-stream-9101",
					call_id: "llm-call-2",
					status: "succeeded",
					source: "api.summarize_releases_smart_batch",
					requested_by: CURRENT_USER_ID,
					parent_task_id: null,
					event_type: "llm.succeeded",
					created_at: "2026-02-26T03:00:01Z",
				})}`,
				"",
			];

			if (emitLlmSchedulerEvents && !llmSchedulerEventDelivered) {
				await sleep(200);
				llmSchedulerEventDelivered = true;
				llmSchedulerStatus = {
					...llmSchedulerStatus,
					max_concurrency: 5,
					available_slots: Math.max(0, 5 - llmSchedulerStatus.in_flight_calls),
				};
				streamBody.push(
					"event: llm.scheduler",
					`data: ${JSON.stringify({
						event_id: "scheduler:2026-02-26T03:00:02Z:5:4:1:1",
						max_concurrency: 5,
						available_slots: 4,
						waiting_calls: llmSchedulerStatus.waiting_calls,
						in_flight_calls: llmSchedulerStatus.in_flight_calls,
						event_type: "llm.scheduler.updated",
						created_at: "2026-02-26T03:00:02Z",
					})}`,
					"",
				);
			}

			if (
				emitSubscriptionProgressEvents &&
				!subscriptionProgressEventDelivered
			) {
				await sleep(200);
				subscriptionProgressEventDelivered = true;
				const subscription = tasks.find(
					(task) => task.id === "task-subscriptions-1",
				);
				if (subscription) {
					subscription.status = "running";
					subscription.finished_at = null;
					subscription.updated_at = "2026-02-26T14:37:30Z";
				}
				streamBody.push(
					"event: job.event",
					`data: ${JSON.stringify({
						event_id: "evt-stream-subscription-progress-1",
						task_id: "task-subscriptions-1",
						task_type: "sync.subscriptions",
						status: "running",
						event_type: "task.progress",
						created_at: "2026-02-26T14:37:30Z",
					})}`,
					"",
				);
			}

			streamBody.push("");
			return route.fulfill({
				status: 200,
				contentType: "text/event-stream",
				body: streamBody.join("\n"),
			});
		}

		if (
			req.method() === "GET" &&
			pathname.startsWith("/api/admin/jobs/realtime/") &&
			pathname.endsWith("/log")
		) {
			return route.fulfill({
				status: 200,
				contentType: "application/x-ndjson",
				body: '{"line":1}\n{"line":2}\n',
			});
		}

		if (req.method() === "GET" && pathname.endsWith("/release-freshness")) {
			const status = url.searchParams.get("status");
			const scoped = [
				{
					repo_id: 3001,
					repo_full_name: "octo/audit-pending",
					status: "pending",
					reused_fresh: false,
					freshness_window_minutes: 1,
					freshness_decision: "fetch",
					assessment: { reason_codes: ["outside_window"] },
					last_success_at: "2026-02-26T11:58:00Z",
					error_text: null,
				},
				{
					repo_id: 3002,
					repo_full_name: "octo/audit-succeeded",
					status: "succeeded",
					reused_fresh: true,
					freshness_window_minutes: 8,
					freshness_decision: "reused_fresh",
					assessment: { reason_codes: ["within_window"] },
					last_success_at: "2026-02-26T11:58:00Z",
					error_text: null,
				},
				{
					repo_id: 3003,
					repo_full_name: "octo/audit-postponed",
					status: "deferred",
					reused_fresh: false,
					freshness_window_minutes: null,
					freshness_decision: null,
					assessment: { reason_codes: ["outside_window"] },
					last_success_at: "2026-02-26T11:58:00Z",
					error_text: "deferred_budget: anonymous GitHub read budget exhausted",
				},
			];
			const statusCounts = { pending: 0, succeeded: 0, failed: 0, deferred: 0 };
			for (const item of scoped) {
				statusCounts[item.status as keyof typeof statusCounts] += 1;
			}
			const items = status
				? scoped.filter((item) => item.status === status)
				: scoped;
			return json(route, {
				items,
				page: 1,
				page_size: 50,
				total: items.length,
				status_counts: statusCounts,
			});
		}

		if (
			req.method() === "GET" &&
			pathname.startsWith("/api/admin/jobs/realtime/") &&
			!pathname.endsWith("/log")
		) {
			const taskId = pathname.split("/").at(-1) ?? "";
			if (taskId === "task-sync-releases-1") {
				return json(route, {
					task: {
						id: taskId,
						task_type: "sync.releases",
						label: TASK_LABEL_BY_TYPE["sync.releases"],
						task_group: "sync",
						legacy: false,
						status: "succeeded",
						source: "scheduler",
						requested_by: null,
						parent_task_id: null,
						cancel_requested: false,
						error_message: null,
						created_at: "2026-02-26T14:50:00Z",
						started_at: "2026-02-26T14:50:01Z",
						finished_at: "2026-02-26T14:54:10Z",
						updated_at: "2026-02-26T14:54:10Z",
						payload_json: JSON.stringify({
							user_id: CURRENT_USER_ID,
							trigger: "schedule",
							schedule_key: "interval:10:1795485000",
							interval_minutes: 10,
						}),
						result_json: JSON.stringify({
							releases: 1500,
							repositories: 402,
							user_id: CURRENT_USER_ID,
							failed_count: 0,
							degraded: false,
							failure_reasons: {},
						}),
					},
					events: [],
					event_meta: {
						returned: 0,
						total: 0,
						limit: 200,
						truncated: false,
					},
					diagnostics: null,
				});
			}
			if (taskId === "task-sync-notifications-1") {
				return json(route, {
					task: {
						id: taskId,
						task_type: "sync.notifications",
						label: TASK_LABEL_BY_TYPE["sync.notifications"],
						task_group: "sync",
						legacy: false,
						status: "succeeded",
						source: "scheduler",
						requested_by: null,
						parent_task_id: null,
						cancel_requested: false,
						error_message: null,
						created_at: "2026-02-26T14:50:00Z",
						started_at: "2026-02-26T14:50:01Z",
						finished_at: "2026-02-26T14:52:00Z",
						updated_at: "2026-02-26T14:52:00Z",
						payload_json: JSON.stringify({
							user_id: RECENT_EVENT_USER_ID,
							trigger: "schedule",
							schedule_key: "interval:10:1795485000",
							interval_minutes: 10,
						}),
						result_json: JSON.stringify({
							notifications: 139,
							user_id: RECENT_EVENT_USER_ID,
						}),
					},
					events: [],
					event_meta: {
						returned: 0,
						total: 0,
						limit: 200,
						truncated: false,
					},
					diagnostics: null,
				});
			}
			if (taskId === "task-sync-releases-2") {
				return json(route, {
					task: {
						id: taskId,
						task_type: "sync.releases",
						task_group: "sync",
						legacy: false,
						status: "failed",
						source: "scheduler",
						requested_by: null,
						parent_task_id: null,
						cancel_requested: false,
						error_message: "every repository whose read was attempted failed",
						created_at: "2026-02-26T14:40:00Z",
						started_at: "2026-02-26T14:40:01Z",
						finished_at: "2026-02-26T14:44:00Z",
						updated_at: "2026-02-26T14:44:00Z",
						payload_json: JSON.stringify({
							user_id: CURRENT_USER_ID,
							trigger: "schedule",
							schedule_key: "interval:10:1795484400",
						}),
						result_json: null,
					},
					events: [],
					event_meta: {
						returned: 0,
						total: 0,
						limit: 200,
						truncated: false,
					},
					diagnostics: null,
				});
			}
			const task = tasks.find((item) => item.id === taskId);
			if (!task) {
				return json(
					route,
					{
						ok: false,
						error: { code: "not_found", message: "task not found" },
					},
					404,
				);
			}
			if (taskId === "task-smart-batch-1") {
				return json(route, {
					task: {
						...task,
						label: TASK_LABEL_BY_TYPE[task.task_type],
						payload_json: JSON.stringify({
							user_id: CURRENT_USER_ID,
							release_ids: ["290978079", "290980132"],
						}),
						result_json: JSON.stringify({
							total: 2,
							ready: 0,
							missing: 0,
							disabled: 0,
							error: 2,
						}),
					},
					event_meta: {
						returned: 2,
						total: 4,
						limit: 2,
						truncated: true,
					},
					diagnostics: null,
					events: [
						{
							id: "evt-task-20",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "release",
								release_id: "290978079",
								item_status: "error",
								item_error: "polish failed",
							}),
							created_at: "2026-02-26T01:10:30Z",
						},
						{
							id: "evt-task-21",
							event_type: "task.completed",
							payload_json: JSON.stringify({
								status: "succeeded",
							}),
							created_at: "2026-02-26T01:10:40Z",
						},
					],
				});
			}

			if (taskId === "task-subscriptions-1") {
				const liveSubscriptionProgress = subscriptionProgressEventDelivered;
				return json(route, {
					task: {
						...task,
						label: TASK_LABEL_BY_TYPE[task.task_type],
						status: liveSubscriptionProgress ? "running" : task.status,
						finished_at: liveSubscriptionProgress ? null : task.finished_at,
						updated_at: liveSubscriptionProgress
							? "2026-02-26T14:37:30Z"
							: task.updated_at,
						payload_json: JSON.stringify({
							trigger: "schedule",
							schedule_key: "2026-02-26T14:30",
						}),
						result_json: liveSubscriptionProgress
							? null
							: JSON.stringify({
									skipped: false,
									skip_reason: null,
									collect: {
										total_users: 12,
										succeeded_users: 11,
										failed_users: 1,
										total_repos: 340,
									},
									release: {
										total_repos: 128,
										succeeded_repos: 123,
										failed_repos: 5,
										candidate_failures: 7,
									},
									social: {
										total_users: 11,
										succeeded_users: 9,
										failed_users: 2,
										repo_stars: 48,
										followers: 19,
										events: 67,
									},
									notifications: {
										total_users: 11,
										succeeded_users: 10,
										failed_users: 1,
										notifications: 192,
									},
									releases_written: 1840,
									critical_events: 6,
								}),
					},
					event_meta: {
						returned: 4,
						total: 4,
						limit: 200,
						truncated: false,
					},
					diagnostics: {
						business_outcome: {
							code: "partial",
							label: "部分成功",
							message: "任务已完成，但存在失败或关键告警，请查看最近关键事件。",
						},
						sync_subscriptions: {
							trigger: "schedule",
							schedule_key: "2026-02-26T14:30",
							skipped: false,
							skip_reason: null,
							log_available: true,
							log_download_path:
								"/api/admin/jobs/realtime/task-subscriptions-1/log",
							collect: {
								total_users: 12,
								succeeded_users: 11,
								failed_users: 1,
								total_repos: 340,
							},
							release: {
								total_repos: 128,
								succeeded_repos: liveSubscriptionProgress ? 79 : 123,
								failed_repos: liveSubscriptionProgress ? 4 : 5,
								candidate_failures: liveSubscriptionProgress ? 5 : 7,
								fetched_count: liveSubscriptionProgress ? 924 : 1840,
								inserted_count: liveSubscriptionProgress ? 148 : 320,
								updated_count: liveSubscriptionProgress ? 41 : 96,
								unchanged_count: liveSubscriptionProgress ? 735 : 1424,
								pages_fetched: liveSubscriptionProgress ? 79 : 123,
							},
							social: {
								total_users: 11,
								succeeded_users: 9,
								failed_users: 2,
								repo_stars: 48,
								followers: 19,
								events: 67,
							},
							notifications: {
								total_users: 11,
								succeeded_users: 10,
								failed_users: 1,
								notifications: 192,
							},
							releases_written: liveSubscriptionProgress ? 924 : 1840,
							critical_events: 6,
							recent_events: [
								{
									id: "evt-sync-42",
									stage: "release",
									event_type: "repo_inaccessible",
									severity: "error",
									recoverable: false,
									attempt: 1,
									user_id: RECENT_EVENT_USER_ID,
									repo_id: 9001,
									repo_full_name: "octo/private-repo",
									message:
										"release sync candidate failed for octo/private-repo with user #4h6p9s3t5z8e2x4c",
									created_at: "2026-02-26T14:31:40Z",
								},
								{
									id: "evt-sync-41",
									stage: "social",
									event_type: "social_sync_failed",
									severity: "error",
									recoverable: false,
									attempt: 1,
									user_id: RECENT_EVENT_USER_ID,
									repo_id: null,
									repo_full_name: null,
									message:
										"failed to refresh social activity for user #4h6p9s3t5z8e2x4c",
									created_at: "2026-02-26T14:32:10Z",
								},
								{
									id: "evt-sync-40",
									stage: "notifications",
									event_type: "notifications_sync_failed",
									severity: "error",
									recoverable: false,
									attempt: 1,
									user_id: RECENT_EVENT_USER_ID,
									repo_id: null,
									repo_full_name: null,
									message:
										"failed to refresh inbox notifications for user #4h6p9s3t5z8e2x4c",
									created_at: "2026-02-26T14:32:40Z",
								},
							],
						},
					},
					events: [
						{
							id: "evt-task-31",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "collect",
								total_users: 12,
							}),
							created_at: "2026-02-26T14:30:05Z",
						},
						{
							id: "evt-task-32",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "star_summary",
								total_users: 12,
								succeeded_users: 11,
								failed_users: 1,
							}),
							created_at: "2026-02-26T14:31:02Z",
						},
						{
							id: "evt-task-33",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: liveSubscriptionProgress
									? "release_progress"
									: "release_summary",
								total_repos: 128,
								succeeded_repos: liveSubscriptionProgress ? 79 : 123,
								failed_repos: liveSubscriptionProgress ? 4 : 5,
								pending_repos: liveSubscriptionProgress ? 45 : 0,
								releases_written: liveSubscriptionProgress ? 924 : 1840,
								fetched_count: liveSubscriptionProgress ? 924 : 1840,
								inserted_count: liveSubscriptionProgress ? 148 : 320,
								updated_count: liveSubscriptionProgress ? 41 : 96,
								unchanged_count: liveSubscriptionProgress ? 735 : 1424,
								pages_fetched: liveSubscriptionProgress ? 79 : 123,
							}),
							created_at: liveSubscriptionProgress
								? "2026-02-26T14:37:30Z"
								: "2026-02-26T14:37:59Z",
						},
						{
							id: "evt-task-34",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "social_summary",
								total_users: 11,
								succeeded_users: 9,
								failed_users: 2,
								repo_stars: 48,
								followers: 19,
								events: 67,
							}),
							created_at: "2026-02-26T14:38:02Z",
						},
						{
							id: "evt-task-35",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "notifications_summary",
								total_users: 11,
								succeeded_users: 10,
								failed_users: 1,
								notifications: 192,
							}),
							created_at: "2026-02-26T14:38:06Z",
						},
						{
							id: "evt-task-36",
							event_type: "task.completed",
							payload_json: JSON.stringify({ status: "succeeded" }),
							created_at: "2026-02-26T14:38:10Z",
						},
					],
				});
			}

			if (taskId === "task-subscriptions-skipped") {
				return json(route, {
					task: {
						...task,
						payload_json: JSON.stringify({
							trigger: "schedule",
							schedule_key: "2026-02-26T14:40",
						}),
						result_json: JSON.stringify({
							skipped: true,
							skip_reason: "previous_run_active",
							collect: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								total_repos: 0,
							},
							release: {
								total_repos: 0,
								succeeded_repos: 0,
								failed_repos: 0,
								candidate_failures: 0,
							},
							social: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								repo_stars: 0,
								followers: 0,
								events: 0,
							},
							notifications: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								notifications: 0,
							},
							releases_written: 0,
							critical_events: 0,
						}),
					},
					event_meta: {
						returned: 2,
						total: 2,
						limit: 200,
						truncated: false,
					},
					diagnostics: {
						business_outcome: {
							code: "disabled",
							label: "已跳过",
							message: "上一轮订阅同步仍在执行，本轮仅记录跳过结果。",
						},
						sync_subscriptions: {
							trigger: "schedule",
							schedule_key: "2026-02-26T14:40",
							skipped: true,
							skip_reason: "previous_run_active",
							log_available: false,
							log_download_path: null,
							collect: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								total_repos: 0,
							},
							release: {
								total_repos: 0,
								succeeded_repos: 0,
								failed_repos: 0,
								candidate_failures: 0,
							},
							social: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								repo_stars: 0,
								followers: 0,
								events: 0,
							},
							notifications: {
								total_users: 0,
								succeeded_users: 0,
								failed_users: 0,
								notifications: 0,
							},
							releases_written: 0,
							critical_events: 0,
							recent_events: [],
						},
					},
					events: [
						{
							id: "evt-skipped-1",
							event_type: "task.progress",
							payload_json: JSON.stringify({
								stage: "skipped",
								skip_reason: "previous_run_active",
							}),
							created_at: "2026-02-26T14:40:01Z",
						},
						{
							id: "evt-skipped-2",
							event_type: "task.completed",
							payload_json: JSON.stringify({
								status: "succeeded",
								skipped: true,
							}),
							created_at: "2026-02-26T14:40:01Z",
						},
					],
				});
			}

			if (taskId === "task-access-refresh-1") {
				return json(route, {
					task: {
						...task,
						payload_json: JSON.stringify({
							user_id: CURRENT_USER_ID,
							dashboard_adaptive_release_freshness: true,
						}),
						result_json: JSON.stringify({
							releases: 118,
							repositories: 38,
							user_id: CURRENT_USER_ID,
							failed_repositories: [],
							deferred_repositories: [
								{
									repo_id: 2001,
									repo_full_name: "octo/solaris-lab",
									reason_code: "deferred_budget",
									anonymous_budget_remaining: 0,
								},
								{
									repo_id: 2002,
									repo_full_name: "octo/atlas-notes",
									reason_code: "deferred_budget",
									anonymous_budget_remaining: 0,
								},
							],
						}),
					},
					event_meta: {
						returned: 1,
						total: 1,
						limit: 200,
						truncated: false,
					},
					diagnostics: {
						business_outcome: {
							code: "ok",
							label: "同步完成",
							message: "Release 阶段完成，部分仓库延后到下一周期。",
						},
						sync_access_refresh: {
							log_available: false,
							log_download_path: null,
							star_repos: 38,
							release_repos: 38,
							releases: 118,
							current_run_releases: 118,
							fetched_count: 100,
							inserted_count: 30,
							updated_count: 8,
							unchanged_count: 62,
							pages_fetched: 38,
							reused_fresh_count: 0,
							reused_running_count: 0,
							social_repo_stars: 0,
							social_followers: 0,
							social_events: 0,
							notifications: 0,
							social_error: null,
							notifications_error: null,
						},
					},
					events: [
						{
							id: "evt-task-access-refresh-1",
							event_type: "task.completed",
							payload_json: JSON.stringify({ status: "succeeded" }),
							created_at: "2026-02-26T15:02:10Z",
						},
					],
				});
			}

			return json(route, {
				task: {
					...task,
					payload_json: JSON.stringify({
						task_id: task.id,
						status: task.status,
					}),
					result_json:
						task.status === "failed" ? null : JSON.stringify({ ok: true }),
				},
				event_meta: {
					returned: 1,
					total: 1,
					limit: 200,
					truncated: false,
				},
				events: [
					{
						id: "evt-task-1",
						event_type: "task.created",
						payload_json: JSON.stringify({
							task_id: task.id,
							status: task.status,
						}),
						created_at: "2026-02-26T00:00:00Z",
					},
				],
			});
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/llm/status") {
			return json(route, llmSchedulerStatus);
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/llm/activity") {
			llmActivityRequestCount += 1;
			return json(
				route,
				options.activityRefreshOnSecondRequest && llmActivityRequestCount > 1
					? shiftedLlmActivity(llmActivityRequestCount - 1)
					: llmActivity,
			);
		}

		if (
			req.method() === "GET" &&
			pathname === "/api/admin/jobs/sync/runtime-config"
		) {
			return json(route, {
				...syncRuntimeConfig,
				recent_sync_tasks: syncRuntimeConfig.recent_sync_tasks.map((task) => ({
					...task,
					label: TASK_LABEL_BY_TYPE[task.task_type],
				})),
			});
		}

		if (
			req.method() === "GET" &&
			pathname === "/api/admin/jobs/webhook-push/runtime-config"
		) {
			return json(route, webhookPushRuntimeConfig);
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/plan-tasks") {
			return json(route, { items: TASK_CATALOGUE });
		}

		if (
			req.method() === "PATCH" &&
			pathname === "/api/admin/jobs/webhook-push/runtime-config"
		) {
			const body = (req.postDataJSON() ?? {}) as {
				audit_interval_days?: number;
			};
			webhookPushRuntimeConfig = {
				...webhookPushRuntimeConfig,
				audit_interval_days: Number(
					body.audit_interval_days ??
						webhookPushRuntimeConfig.audit_interval_days,
				),
			};
			return json(route, webhookPushRuntimeConfig);
		}

		if (
			req.method() === "PATCH" &&
			pathname === "/api/admin/jobs/sync/runtime-config"
		) {
			const body = (req.postDataJSON() ?? {}) as {
				sync_auto_fetch_interval_minutes?: number;
				retry_recent_failures_interval_minutes?: number;
				repo_release_worker_concurrency?: number;
				dashboard_release_freshness_profile?: string;
				daily_brief_schedule_local_time?: string;
			};
			syncRuntimeConfig = {
				...syncRuntimeConfig,
				sync_auto_fetch_interval_minutes: Number(
					body.sync_auto_fetch_interval_minutes ??
						syncRuntimeConfig.sync_auto_fetch_interval_minutes,
				),
				retry_recent_failures_interval_minutes: Number(
					body.retry_recent_failures_interval_minutes ??
						syncRuntimeConfig.retry_recent_failures_interval_minutes,
				),
				repo_release_worker_concurrency: Number(
					body.repo_release_worker_concurrency ??
						syncRuntimeConfig.repo_release_worker_concurrency,
				),
				dashboard_release_freshness_profile:
					body.dashboard_release_freshness_profile ??
					syncRuntimeConfig.dashboard_release_freshness_profile,
				daily_brief_schedule_local_time:
					body.daily_brief_schedule_local_time ??
					syncRuntimeConfig.daily_brief_schedule_local_time,
			};
			return json(route, syncRuntimeConfig);
		}

		if (
			req.method() === "PATCH" &&
			pathname === "/api/admin/jobs/llm/runtime-config"
		) {
			const body = (req.postDataJSON() ?? {}) as {
				max_concurrency?: number;
				ai_model_context_limit?: number | null;
				llm_models?: string[];
			};
			const maxConcurrency = Number(body.max_concurrency ?? 1);
			const hasModelContextLimit = Object.hasOwn(
				body,
				"ai_model_context_limit",
			);
			const aiModelContextLimit = hasModelContextLimit
				? typeof body.ai_model_context_limit === "number"
					? Number(body.ai_model_context_limit)
					: null
				: llmSchedulerStatus.ai_model_context_limit;
			const nextModels =
				body.llm_models && body.llm_models.length > 0
					? body.llm_models
					: llmSchedulerStatus.llm_models;
			llmSchedulerStatus = {
				...llmSchedulerStatus,
				llm_models: nextModels,
				selected_model_for_new_calls: nextModels[0] ?? null,
				max_concurrency: maxConcurrency,
				ai_model_context_limit: aiModelContextLimit,
				effective_model_input_limit: aiModelContextLimit ?? 128000,
				effective_model_input_limit_source:
					aiModelContextLimit === null ? "builtin_catalog" : "admin_override",
				model_statuses: nextModels.map((model, index) => ({
					model,
					priority: index + 1,
					status: "ready",
					consecutive_final_failures: 0,
					cooldown_until: null,
					effective_input_limit:
						aiModelContextLimit ??
						(model === "gpt-4.1-mini" ? 1047576 : 128000),
					effective_input_limit_source:
						aiModelContextLimit === null ? "builtin_catalog" : "admin_override",
				})),
				available_slots: Math.max(
					0,
					maxConcurrency - llmSchedulerStatus.in_flight_calls,
				),
			};
			return json(route, llmSchedulerStatus);
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/llm/calls") {
			const status = url.searchParams.get("status") ?? "all";
			const model = url.searchParams.get("model") ?? "";
			const source = url.searchParams.get("source") ?? "";
			const requestedBy = url.searchParams.get("requested_by");
			const parentTaskId = url.searchParams.get("parent_task_id") ?? "";
			const startedFrom = url.searchParams.get("started_from");
			const startedTo = url.searchParams.get("started_to");
			const finishedFrom = url.searchParams.get("finished_from");
			const finishedBefore = url.searchParams.get("finished_before");
			const sort = url.searchParams.get("sort") ?? "created_desc";
			const timestamp = (value: string | null | undefined) =>
				value ? new Date(value).getTime() : Number.NaN;
			const filtered = llmCalls.filter((item) => {
				if (status !== "all" && item.status !== status) return false;
				if (model && item.model !== model) return false;
				if (source && item.source !== source) return false;
				if (
					requestedBy &&
					String(item.requested_by ?? "") !== String(requestedBy)
				) {
					return false;
				}
				if (parentTaskId && item.parent_task_id !== parentTaskId) {
					return false;
				}
				const startedAt = timestamp(item.started_at ?? item.created_at);
				const finishedAt = timestamp(
					item.finished_at ?? item.updated_at ?? item.created_at,
				);
				const startedFromAt = timestamp(startedFrom);
				const startedToAt = timestamp(startedTo);
				const finishedFromAt = timestamp(finishedFrom);
				const finishedBeforeAt = timestamp(finishedBefore);
				return (
					(Number.isNaN(startedFromAt) || startedAt >= startedFromAt) &&
					(Number.isNaN(startedToAt) || startedAt <= startedToAt) &&
					(Number.isNaN(finishedFromAt) || finishedAt >= finishedFromAt) &&
					(Number.isNaN(finishedBeforeAt) || finishedAt < finishedBeforeAt)
				);
			});
			const statusRank = (value: string) =>
				value === "running" ? 0 : value === "queued" ? 1 : 2;
			const sorted = [...filtered].sort((left, right) => {
				if (sort === "status_grouped" && status === "all") {
					const rankDifference =
						statusRank(left.status) - statusRank(right.status);
					if (rankDifference !== 0) return rankDifference;
				}
				return (
					new Date(right.created_at).getTime() -
						new Date(left.created_at).getTime() ||
					right.created_at.localeCompare(left.created_at) ||
					right.id.localeCompare(left.id)
				);
			});
			const pageNumber = Math.max(
				1,
				Number(url.searchParams.get("page") ?? "1"),
			);
			const pageSize = Math.min(
				100,
				Math.max(1, Number(url.searchParams.get("page_size") ?? "20")),
			);
			const pageItems = sorted.slice(
				(pageNumber - 1) * pageSize,
				pageNumber * pageSize,
			);
			return json(route, {
				items: pageItems.map(
					({
						prompt_text: _p,
						response_text: _r,
						error_text: _e,
						input_messages_json: _im,
						output_messages_json: _om,
						...rest
					}) => rest,
				),
				page: pageNumber,
				page_size: pageSize,
				total: filtered.length,
			});
		}

		if (
			req.method() === "GET" &&
			pathname.startsWith("/api/admin/jobs/llm/calls/")
		) {
			const callId = pathname.split("/").at(-1) ?? "";
			const item = llmCalls.find((call) => call.id === callId);
			if (!item) {
				return json(
					route,
					{
						ok: false,
						error: { code: "not_found", message: "llm call not found" },
					},
					404,
				);
			}
			return json(route, item);
		}

		if (
			req.method() === "POST" &&
			pathname.startsWith("/api/admin/jobs/realtime/") &&
			pathname.endsWith("/retry")
		) {
			return json(route, { task_id: "retry-1", status: "queued" });
		}

		if (
			req.method() === "POST" &&
			pathname.startsWith("/api/admin/jobs/realtime/") &&
			pathname.endsWith("/cancel")
		) {
			return json(route, {
				task_id: pathname.split("/").at(-2),
				status: "running",
			});
		}

		if (req.method() === "GET" && pathname === "/api/admin/jobs/scheduled") {
			return json(route, { items: slots });
		}

		if (
			req.method() === "PATCH" &&
			pathname.startsWith("/api/admin/jobs/scheduled/")
		) {
			const hour = Number(pathname.split("/").at(-1));
			const body = req.postDataJSON() as { enabled: boolean };
			const target = slots.find((slot) => slot.hour_utc === hour);
			if (!target) {
				return json(
					route,
					{
						ok: false,
						error: { code: "not_found", message: "slot not found" },
					},
					404,
				);
			}
			target.enabled = body.enabled;
			return json(route, target);
		}

		return json(
			route,
			{ error: { message: `unhandled ${req.method()} ${pathname}` } },
			404,
		);
	});
}

test("admin can manage jobs center", async ({ page }) => {
	test.slow();
	const realtimeRequests: URL[] = [];
	await installAdminJobsMocks(page, {
		emitSubscriptionProgressEvents: true,
		realtimeRequests,
	});
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });

	const realtimeTab = page.getByRole("tab", { name: "实时异步任务" });
	const scheduledTab = page.getByRole("tab", { name: "计划任务" });
	const subscriptionsTab = page.getByRole("tab", { name: "订阅同步" });
	const llmTab = page.getByRole("tab", { name: "LLM调度" });

	await expect(page).toHaveURL(/\/admin\/jobs$/);
	await expect(
		page.getByRole("link", { name: "OctoRill 管理后台" }),
	).toBeVisible();
	await expect(
		page.getByRole("navigation", { name: "管理员导航" }),
	).toBeVisible();
	await expect(page.getByRole("heading", { name: "队列深度" })).toBeVisible();
	await expect(
		page.getByRole("button", { name: "润色 待派发 1" }),
	).toBeVisible();
	// A source the server cannot read is named, never summed as zero.
	// The badge is per cell: the live fixture marks one polish source
	// unavailable, which also makes the aggregate cell report one.
	await expect(page.getByText("1 个来源不可用").first()).toBeVisible();
	await expect(realtimeTab).toHaveAttribute("aria-selected", "true");
	await expect(
		page.getByRole("combobox", { name: "实时异步任务状态筛选" }),
	).toBeVisible();

	const realtimeHelp = page.getByRole("button", { name: "实时异步任务说明" });
	await realtimeHelp.hover();
	await expect(page.getByRole("tooltip")).toContainText(
		"监控系统内部任务，并支持重试与取消。",
	);

	await expect(page.getByText("sync.repo_release")).toBeVisible();
	await expect(page.getByText("brief.daily_slot")).toHaveCount(0);
	await expect(page.getByText("sync.subscriptions")).toHaveCount(0);
	await page.getByRole("button", { name: "详情" }).first().click();
	const taskSheet = page.getByRole("dialog", { name: "任务详情" });
	await expect(taskSheet).toBeVisible();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/tasks\/task-smart-running-1\?from=realtime$/,
	);
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(taskSheet).toHaveCount(0);
	await expect(page).toHaveURL(/\/admin\/jobs$/);

	await page.goto("/admin/jobs/tasks/task-smart-batch-1");
	await expect(taskSheet).toBeVisible();
	await expect(
		page.getByText("task-smart-batch-1", { exact: true }),
	).toBeVisible();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(taskSheet).toHaveCount(0);
	await page.goto("/admin/jobs");

	await scheduledTab.click();
	await expect(page).toHaveURL(/\/admin\/jobs\/scheduled$/);
	await expect(scheduledTab).toHaveAttribute("aria-selected", "true");
	await expect(
		page.getByRole("combobox", { name: "计划任务状态筛选" }),
	).toBeVisible();
	await expect(page.getByRole("heading", { name: "计划任务" })).toBeVisible();
	await expect(page.getByText("定时日报").first()).toBeVisible();
	await expect(
		page.getByText("brief.daily_slot", { exact: true }).first(),
	).toBeVisible();
	await expect(
		page.getByText("sync.subscriptions", { exact: true }),
	).toHaveCount(0);

	await expect(page.getByRole("heading", { name: "任务类型" })).toBeVisible();

	// Selecting a type must show that type's records. Filtering one page in the
	// browser left the column blank whenever the selected type was not on that
	// page, and the empty state stayed hidden because the unfiltered list was
	// non-empty: the user saw nothing at all.
	const scheduledPanel = page.getByRole("tabpanel", { name: "计划任务" });
	// polish.backfill has a record, but it is ordered after the first page of
	// every other scheduled type, so a client-side filter over one page shows
	// nothing for it.
	await page
		.getByRole("button", { name: "润色受众变体回填 polish.backfill" })
		.click();
	// The counters come from result_json and only render inside the plan-task
	// card, not the realtime one.
	await expect(scheduledPanel.getByText("扫描").first()).toBeVisible();
	await expect(
		scheduledPanel.getByText(/polish\.backfill/).first(),
	).toBeVisible();
	await expect(scheduledPanel.getByText(/ID:/).first()).toBeVisible();
	await expect(scheduledPanel.getByText("暂无运行记录")).toHaveCount(0);
	await expect(page.getByText("执行时间配置（24小时槽）")).toHaveCount(0);

	await subscriptionsTab.click();
	await expect(page).toHaveURL(/\/admin\/jobs\/subscriptions$/);
	await expect(subscriptionsTab).toHaveAttribute("aria-selected", "true");
	const subscriptionRunList = page.getByTestId("subscription-run-list");
	await expect(
		subscriptionRunList.locator('[data-testid="subscription-run-card"]'),
	).toHaveCount(4);
	const subscriptionRunKeys = await subscriptionRunList
		.locator('[data-testid="subscription-run-card"]')
		.evaluateAll((cards) =>
			cards.map((card) => card.getAttribute("data-schedule-key")),
		);
	expect(subscriptionRunKeys).toEqual([
		"interval:10:1795485000",
		"interval:10:1795484400",
		"2026-02-26T14:40",
		"2026-02-26T14:30",
	]);
	const currentSubscriptionRun = page.locator(
		'[data-testid="subscription-run-card"][data-schedule-key="interval:10:1795485000"]',
	);
	await expect(currentSubscriptionRun).toBeVisible();
	await expect(page.getByText("旧 SQLite 期")).toHaveCount(0);
	await expect(
		currentSubscriptionRun.getByText("订阅同步", { exact: true }),
	).toBeVisible();
	const releaseRunTask = currentSubscriptionRun.locator(
		'[data-testid="subscription-run-task"][data-task-id="task-sync-releases-1"]',
	);
	await expect(
		releaseRunTask.getByText("仓库 402 · Release 1,500"),
	).toBeVisible();
	await expect(
		releaseRunTask.getByRole("link", {
			name: "查看任务详情 task-sync-releases-1",
		}),
	).toHaveAttribute(
		"href",
		"/admin/jobs/tasks/task-sync-releases-1?from=subscriptions",
	);
	await releaseRunTask
		.getByRole("link", { name: "查看任务详情 task-sync-releases-1" })
		.click();
	await expect(taskSheet).toBeVisible();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/tasks\/task-sync-releases-1\?from=subscriptions$/,
	);
	await expect(taskSheet.getByText("覆盖仓库数")).toBeVisible();
	await expect(taskSheet.getByText("402", { exact: true })).toBeVisible();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(taskSheet).toHaveCount(0);
	await expect(page).toHaveURL(/\/admin\/jobs\/subscriptions$/);

	const notificationRunTask = currentSubscriptionRun.locator(
		'[data-testid="subscription-run-task"][data-task-id="task-sync-notifications-1"]',
	);
	await notificationRunTask
		.getByRole("link", { name: "查看任务详情 task-sync-notifications-1" })
		.click();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/tasks\/task-sync-notifications-1\?from=subscriptions$/,
	);
	await expect(taskSheet).toBeVisible();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(taskSheet).toHaveCount(0);
	await expect(page).toHaveURL(/\/admin\/jobs\/subscriptions$/);

	const legacyRunTask = page.locator(
		'[data-testid="subscription-run-task"][data-task-id="task-subscriptions-1"]',
	);
	await expect(legacyRunTask).toBeVisible();
	await expect(legacyRunTask.getByText("仓库 11 · Release 24")).toBeVisible();
	await expect(
		legacyRunTask.getByRole("link", {
			name: "查看任务详情 task-subscriptions-1",
		}),
	).toHaveAttribute("href", "/admin/jobs/subscriptions/task-subscriptions-1");
	await legacyRunTask
		.getByRole("link", { name: "查看任务详情 task-subscriptions-1" })
		.click();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/subscriptions\/task-subscriptions-1$/,
	);
	await expect(
		page.getByRole("heading", { name: "订阅同步工作流详情" }),
	).toBeVisible();
	await expect(
		page.locator("#subscription-stage-release").getByText("Release Queue"),
	).toBeVisible();
	await expect(page.getByText("79")).toBeVisible();
	await expect(page.getByText("924")).toBeVisible();
	await expect(
		page.getByText("octo/private-repo · attempt 1 · terminal"),
	).toBeVisible();
	await expect(
		page.getByRole("button", { name: "配置订阅同步设置" }),
	).toBeVisible();
	await page.getByRole("button", { name: "配置订阅同步设置" }).click();
	const syncSettingsDialog = page.getByRole("dialog", {
		name: "订阅同步设置",
	});
	await expect(syncSettingsDialog).toBeVisible();
	await expect(
		syncSettingsDialog.getByRole("slider", { name: "Release 抓取并发" }),
	).toBeVisible();
	const freshnessHelp = syncSettingsDialog.getByRole("button", {
		name: "Dashboard 手动刷新新鲜度策略说明",
	});
	await freshnessHelp.hover();
	await expect(page.getByRole("tooltip")).toContainText(
		"仅作用于 Dashboard 全量同步，单仓窗口始终限制在 1–30 分钟。",
	);
	await expect(page.getByRole("tooltip")).toContainText(
		"压力只会延长复用窗口，不会跳过有效关注仓库。",
	);
	await expect(
		syncSettingsDialog.getByText("task-subscriptions-skipped"),
	).toHaveCount(0);
	await syncSettingsDialog.getByRole("button", { name: "取消" }).click();
	await expect(syncSettingsDialog).toHaveCount(0);
	await page.getByRole("button", { name: "返回订阅同步列表" }).click();
	await expect(page).toHaveURL(/\/admin\/jobs\/subscriptions$/);
	await expect(
		page.getByRole("heading", { name: "订阅同步工作流详情" }),
	).toHaveCount(0);
	await expect(page.getByRole("heading", { name: "订阅同步" })).toBeVisible();

	await llmTab.click();
	await expect(page).toHaveURL(/\/admin\/jobs\/llm$/);
	await expect(llmTab).toHaveAttribute("aria-selected", "true");
	await expect(page.getByRole("heading", { name: "LLM 调度" })).toBeVisible();
	await expect(
		page.getByRole("combobox", { name: "LLM 调用状态筛选" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 调用来源筛选" }),
	).toBeVisible();
	const startedRangeTrigger = page.getByRole("button", {
		name: "LLM 开始时间范围",
	});
	const finishedRangeTrigger = page.getByRole("button", {
		name: "LLM 结束时间范围",
	});
	await expect(startedRangeTrigger).toBeVisible();
	await expect(finishedRangeTrigger).toBeVisible();
	await startedRangeTrigger.click();
	await expect(
		page.getByRole("group", { name: "LLM 开始时间后日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("group", { name: "LLM 开始时间前日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 开始时间后" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 开始时间前" }),
	).toBeVisible();
	await page.keyboard.press("Escape");
	await finishedRangeTrigger.click();
	await expect(
		page.getByRole("group", { name: "LLM 结束时间后日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("group", { name: "LLM 结束时间前（不含）日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 结束时间后" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 结束时间前（不含）" }),
	).toBeVisible();
	await page.keyboard.press("Escape");
	await expect(page.getByText("调度器状态")).toHaveCount(0);
	await expect(page.getByText("等待 / 进行中")).toHaveCount(0);
	await expect(page.getByText("近24h 调用 / 失败")).toBeVisible();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible();
	await page
		.getByRole("textbox", { name: "LLM 调用来源筛选" })
		.fill("job.api.summarize_release_smart");
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toHaveCount(0);

	const llmCallCard = page
		.getByText("ID: llm-call-1")
		.locator("xpath=ancestor::div[.//button[normalize-space()='详情']][1]");
	await llmCallCard.getByRole("button", { name: "详情" }).click();
	const llmSheet = page.getByRole("dialog", { name: "LLM 调用详情" });
	await expect(llmSheet).toBeVisible();
	await expect(page.getByText("Conversation Timeline")).toBeVisible();
	await expect(page.getByText("Input Messages")).toHaveCount(0);
	await expect(page.getByText("耗时 / 尝试")).toBeVisible();
	await expect(page.getByText("等待 / 首字 / 耗时 / 尝试")).toHaveCount(0);
	await expect(
		page.getByText("等待 1.20s · 首字 860ms", { exact: true }),
	).toBeVisible();
	await expect(page.getByText("Token（输入 / 输出 / 缓存）")).toBeVisible();
	await page.getByRole("button", { name: "查看父任务" }).click();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/tasks\/task-smart-running-1\?from=llm$/,
	);
	await expect(taskSheet).toBeVisible();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(page).toHaveURL(/\/admin\/jobs\/llm$/);

	const llmCallCardAgain = page
		.getByText("ID: llm-call-1")
		.locator("xpath=ancestor::div[.//button[normalize-space()='详情']][1]");
	await llmCallCardAgain.getByRole("button", { name: "详情" }).click();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(llmSheet).not.toBeVisible();

	// The queue view drills into the job list with the consumer group applied.
	await page.getByRole("button", { name: "润色 待派发 1" }).click();
	await expect(page).toHaveURL(/consumer_group=polish/);
	await expect(page.getByText("消费组：润色")).toBeVisible();
	// The group spans lanes, so the request must not also pin the realtime lane.
	const groupRequest = realtimeRequests.find(
		(request) => request.searchParams.get("consumer_group") === "polish",
	);
	expect(groupRequest).toBeDefined();
	expect(groupRequest?.searchParams.get("task_group")).toBeNull();
	await page.getByRole("button", { name: "清除消费组筛选" }).click();
	await expect(page.getByText("消费组：润色")).toHaveCount(0);
});

test("hovering any queue history chart drives one cursor across every chart", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });
	const charts = page.locator("[data-queue-history-chart]");
	const surfaces = charts.locator(".recharts-surface");
	await expect
		.poll(() => surfaces.count(), { timeout: 15_000 })
		.toBeGreaterThan(1);
	const chartCount = await surfaces.count();
	const box = await surfaces.first().boundingBox();
	if (!box) throw new Error("first history chart has no layout box");
	await page.mouse.move(box.x + box.width * 0.7, box.y + box.height * 0.5);

	const label = page.locator("[data-queue-cursor-label]");
	await expect(label).toBeVisible();
	// Every chart paints the same instant, so the cards can be compared column by
	// column. The cursor is the shared state; the detail overlay belongs to the
	// one chart under the pointer, because six open overlays cover the curves.
	const cursorLines = page.locator(
		"[data-queue-history-chart] .recharts-reference-line-line",
	);
	await expect
		.poll(() => cursorLines.count(), { timeout: 5_000 })
		.toBe(chartCount);
	const visibleTooltips = page.locator(
		".recharts-tooltip-wrapper[style*='visibility: visible']",
	);
	await expect.poll(() => visibleTooltips.count(), { timeout: 5_000 }).toBe(1);
	await expect(label).toHaveCount(1);

	// Leaving clears every chart, including the ones the pointer never entered.
	// A chart that keeps its overlay after the pointer leaves is the bug this
	// asserts against.
	await page.mouse.move(2, 2);
	await expect(label).toHaveCount(0);
	await expect(visibleTooltips).toHaveCount(0);
	await expect(cursorLines).toHaveCount(0);
});

test("switching a job tab does not reload the queue depth above it", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const overviewRequests: string[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/overview")
			overviewRequests.push(url.search);
	});
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });
	await expect
		.poll(() => overviewRequests.length, { timeout: 15_000 })
		.toBeGreaterThan(0);
	const before = overviewRequests.length;

	await page.getByRole("tab", { name: "订阅同步" }).click();
	await expect(page).toHaveURL(/\/admin\/jobs\/subscriptions$/);
	await expect(page.locator("[data-queue-overview-grid='true']")).toBeVisible();
	await page.waitForTimeout(500);
	expect(
		overviewRequests.length,
		"the queue depth describes the whole job center, not the selected tab",
	).toBe(before);
});

test("a queue group opens its own detail page with sources and history", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });
	const link = page.locator(
		"[data-queue-detail-link='/admin/jobs/queues/polish']",
	);
	await expect(link).toBeVisible();
	await link.click();

	await expect(page).toHaveURL(/\/admin\/jobs\/queues\/polish$/);
	const detail = page.getByTestId("queue-detail-page");
	await expect(detail).toBeVisible();
	// Every source of the group is listed, unreported segments stay named.
	await expect(detail.getByText("job_tasks", { exact: false })).toBeVisible();
	await expect(detail.getByText("未接入").first()).toBeVisible();
	const detailChart = detail.locator("[data-queue-detail-chart='true']");
	await expect(detailChart).toBeVisible();
	await expect(detailChart.locator(".recharts-surface")).toBeVisible();
	// The group's own task records sit below the history chart. The list carries
	// the same 24h bound as the counters, so a stale fixture shows the empty
	// state instead of a table.
	await expect(detail.getByRole("heading", { name: "任务记录" })).toBeVisible();
	await expect(detail.getByText("失败原因")).toBeVisible();
	await expect(detail.getByText("task-polish-")).toBeVisible();
	await expect(
		detail.getByText(/第 1\/1 页 · 共 1 条（24 小时内）/),
	).toBeVisible();

	await page.getByRole("button", { name: "返回任务中心" }).click();
	await expect(page).toHaveURL(/\/admin\/jobs$/);
});

test("admin queue overview keeps each consumer group in a fixed grid cell", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const historyRequests: string[] = [];
	page.on("request", (request) => {
		const requestUrl = new URL(request.url());
		if (requestUrl.pathname === "/api/admin/jobs/queue-history") {
			historyRequests.push(requestUrl.searchParams.get("window") ?? "");
		}
	});
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });
	await expect
		.poll(() => historyRequests.length, { timeout: 15_000 })
		.toBeGreaterThan(0);

	const grid = page.locator("[data-queue-overview-grid='true']");
	await expect(grid).toBeVisible();
	// The panel has to say the segments and the curves are not the same reading,
	// or a segment that lags the curve reads as a contradiction.
	await expect(
		page.getByText("分段是打开页面时的即时值", { exact: false }),
	).toBeVisible();
	// The aggregate cell comes first and the groups follow in declaration order,
	// so an operator can point at the same cell on every visit.
	const cellKeys = await grid
		.locator("[data-queue-overview-cell]")
		.evaluateAll((cells) =>
			cells.map((cell) => cell.getAttribute("data-queue-overview-cell")),
		);
	expect(cellKeys).toEqual(["total", "star", "polish"]);
	// The history curve is drawn per cell; the fixture supplies samples for
	// total, star and polish, so every cell has one.
	await expect(grid.locator("[data-queue-history-chart='true']")).toHaveCount(
		3,
	);
	// Switching the window re-requests history instead of reusing the 24h series,
	// and the control reflects the selection it requested.
	const weekButton = page.getByRole("button", { name: "7 天" });
	const dayButton = page.getByRole("button", { name: "24 小时" });
	await expect(dayButton).toHaveAttribute("aria-pressed", "true");
	await weekButton.click();
	await expect.poll(() => historyRequests.includes("7d")).toBe(true);
	await expect(weekButton).toHaveAttribute("aria-pressed", "true");
	await expect(dayButton).toHaveAttribute("aria-pressed", "false");
});

test("admin task interval drafts validate only when saved", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const patches: Array<{ pathname: string; body: Record<string, unknown> }> =
		[];
	page.on("request", (request) => {
		if (request.method() !== "PATCH") return;
		const url = new URL(request.url());
		if (!url.pathname.includes("/api/admin/jobs/")) return;
		patches.push({
			pathname: url.pathname,
			body: request.postDataJSON() as Record<string, unknown>,
		});
	});

	await page.goto("/admin/jobs/scheduled", { waitUntil: "domcontentloaded" });
	const settingsButton = page.getByRole("button", {
		name: "配置计划任务间隔",
	});
	await expect(settingsButton).toBeEnabled();
	await settingsButton.click();
	const dialog = page.getByRole("dialog", { name: "任务间隔设置" });
	const webhookInput = dialog.locator("#webhook-push-audit-interval");
	await expect(webhookInput).toHaveValue("7");

	await webhookInput.fill("");
	await expect(webhookInput).toHaveValue("");
	await dialog.getByRole("button", { name: "取消" }).click();
	await expect(dialog).toHaveCount(0);
	await settingsButton.click();
	await expect(webhookInput).toHaveValue("7");

	await webhookInput.fill("");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog.getByText("请输入 1 到 30 之间的整数。")).toBeVisible();
	await expect(webhookInput).toHaveAttribute("aria-invalid", "true");
	await expect(
		patches.filter(
			({ pathname }) =>
				pathname === "/api/admin/jobs/sync/runtime-config" ||
				pathname === "/api/admin/jobs/webhook-push/runtime-config",
		),
	).toHaveLength(0);

	await webhookInput.fill("12");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog).toHaveCount(0);
	await expect.poll(() => patches.length).toBe(2);
	await expect
		.poll(() =>
			patches.some(
				({ pathname, body }) =>
					pathname === "/api/admin/jobs/webhook-push/runtime-config" &&
					body.audit_interval_days === 12,
			),
		)
		.toBeTruthy();
	await expect(
		patches.find(
			({ pathname }) => pathname === "/api/admin/jobs/sync/runtime-config",
		)?.body,
	).toMatchObject({ retry_recent_failures_interval_minutes: 10 });
});

test("admin subscription number drafts recover from invalid values", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const syncPatches: Array<Record<string, unknown>> = [];
	page.on("request", (request) => {
		if (
			request.method() === "PATCH" &&
			new URL(request.url()).pathname === "/api/admin/jobs/sync/runtime-config"
		) {
			syncPatches.push(request.postDataJSON() as Record<string, unknown>);
		}
	});

	await page.goto("/admin/jobs/subscriptions/task-subscriptions-1", {
		waitUntil: "domcontentloaded",
	});
	const settingsButton = page.getByRole("button", { name: "配置订阅同步设置" });
	await expect(settingsButton).toBeVisible();
	await settingsButton.click();
	const dialog = page.getByRole("dialog", { name: "订阅同步设置" });
	const concurrencyInput = dialog.locator(
		"#repo-release-worker-concurrency-input",
	);
	await expect(concurrencyInput).toHaveValue("5");

	await concurrencyInput.fill("");
	await dialog.getByRole("button", { name: "取消" }).click();
	await settingsButton.click();
	await expect(concurrencyInput).toHaveValue("5");
	const syncTaskButton = dialog
		.getByRole("button", { name: /查看定时拉取任务/ })
		.first();
	await expect(syncTaskButton.getByText("同步 Release")).toBeVisible();
	await expect(dialog.getByText("sync.subscriptions")).toHaveCount(0);

	await concurrencyInput.fill("");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog.getByText("请输入 1 到 32 之间的整数。")).toBeVisible();
	await expect(concurrencyInput).toHaveAttribute("aria-invalid", "true");
	await expect(syncPatches).toHaveLength(0);

	await dialog
		.getByRole("button", { name: "将 Release 抓取并发设为 10" })
		.click();
	await expect(concurrencyInput).toHaveValue("10");
	await expect(concurrencyInput).toHaveAttribute("aria-invalid", "false");
	await concurrencyInput.fill("12");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog).toHaveCount(0);
	await expect.poll(() => syncPatches.length).toBe(1);
	await expect(syncPatches[0]).toMatchObject({
		repo_release_worker_concurrency: 12,
	});
});

test("admin jobs tabs are URL-driven and support deep links plus history", async ({
	page,
}) => {
	await installAdminJobsMocks(page);

	await page.goto("/admin/jobs/scheduled", { waitUntil: "domcontentloaded" });
	await expect(page).toHaveURL(/\/admin\/jobs\/scheduled$/);
	await expect(page.getByRole("tab", { name: "计划任务" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect(page.getByRole("heading", { name: "计划任务" })).toBeVisible();

	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });
	await expect(page).toHaveURL(/\/admin\/jobs\/llm$/);
	await expect(page.getByRole("tab", { name: "LLM调度" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await page.getByRole("tab", { name: "实时异步任务" }).click();
	await expect(page).toHaveURL(/\/admin\/jobs$/);
	await page.goBack();
	await expect(page).toHaveURL(/\/admin\/jobs\/llm$/);
	await expect(page.getByRole("heading", { name: "LLM 调度" })).toBeVisible();

	await page.goto("/admin/jobs/tasks/task-smart-running-1", {
		waitUntil: "domcontentloaded",
	});
	await expect(page).toHaveURL(/\/admin\/jobs\/tasks\/task-smart-running-1$/);
	await expect(page.getByRole("dialog", { name: "任务详情" })).toBeVisible();
	await page.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(page).toHaveURL(/\/admin\/jobs$/);
});

test("access refresh detail surfaces deferred repositories and filters the freshness audit by status", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page);
	await page.goto("/admin/jobs/tasks/task-access-refresh-1", {
		waitUntil: "domcontentloaded",
	});
	const taskSheet = page.getByRole("dialog", { name: "任务详情" });
	await expect(taskSheet).toBeVisible();
	await expect(taskSheet.getByText("仓库刷新延后")).toBeVisible();
	await expect(taskSheet.getByText("已延后 2", { exact: true })).toBeVisible();
	await expect(
		taskSheet.getByText("octo/solaris-lab", { exact: true }),
	).toBeVisible();
	await expect(
		taskSheet.getByText("octo/atlas-notes", { exact: true }),
	).toBeVisible();
	await expect(taskSheet.getByText("预算延后")).toHaveCount(2);
	await expect(taskSheet.getByText(/deferred_budget/)).not.toBeVisible();

	await taskSheet.getByRole("button", { name: "查看仓库决策明细" }).click();
	await expect(taskSheet.getByText("octo/audit-postponed")).toBeVisible();
	await expect(taskSheet.getByText("已延后 1", { exact: true })).toBeVisible();
	await expect(
		taskSheet.getByText(
			"匿名 GitHub 读取预算耗尽，本轮未抓取，下一周期重新排队",
		),
	).toBeVisible();
	await taskSheet
		.getByRole("combobox", { name: "按仓库刷新状态筛选" })
		.selectOption("deferred");
	await expect(taskSheet.getByText("octo/audit-postponed")).toBeVisible();
	await expect(taskSheet.getByText("octo/audit-pending")).toHaveCount(0);
	for (const node of await taskSheet.getByText(/deferred/i).all()) {
		await expect(node).not.toBeVisible();
	}
});

test("content processing audit shows retry state, model, error, and call detail", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const listRequests: URL[] = [];
	const activityRequests: URL[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/ai-records/release") {
			listRequests.push(url);
		}
		if (url.pathname === "/api/admin/jobs/ai-records/release/activity") {
			activityRequests.push(url);
		}
	});

	const record = {
		id: "release-audit-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "v2.31.0",
		occurred_at: "2026-04-15T03:20:00Z",
		detected_at: "2026-04-15T03:21:00Z",
		generated_at: null,
		polish: {
			status: "ready",
			attempt_count: 1,
			started_at: "2026-04-15T03:22:00Z",
			last_attempt_at: "2026-04-15T03:22:01Z",
			finished_at: "2026-04-15T03:22:01Z",
		},
	};
	const llmCall = {
		id: "llm-call-1",
		status: "failed",
		source: "job.api.summarize_release_smart",
		model: "gpt-4o-mini",
	};
	const detail = {
		record,
		attempts: [
			{
				id: "work-polish-1:1",
				pipeline: "polish",
				attempt_no: 1,
				trigger: "automatic_recovery",
				status: "retry_scheduled",
				started_at: "2026-04-15T03:23:00Z",
				last_attempt_at: "2026-04-15T03:23:11Z",
				finished_at: "2026-04-15T03:23:11Z",
				error_code: "markdown_structure_mismatch",
				error_summary: "Markdown 结构校验失败",
				failure_class: "transient",
				retry_eligible: true,
				next_retry_at: "2026-04-15T03:25:00Z",
				llm_calls: [llmCall],
			},
			{
				id: "work-polish-1:2",
				pipeline: "polish",
				attempt_no: 2,
				trigger: "automatic_recovery",
				status: "queued",
				started_at: null,
				last_attempt_at: "2026-04-15T03:25:00Z",
				finished_at: null,
				error_code: null,
				error_summary: null,
				failure_class: null,
				retry_eligible: false,
				next_retry_at: null,
				llm_calls: [],
			},
		],
	};
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname === "/api/admin/jobs/ai-records/release") {
			return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
		}
		if (pathname === "/api/admin/jobs/ai-records/release/release-audit-1") {
			return json(route, detail);
		}
		return route.fallback();
	});

	await page.goto("/admin/jobs/ai-records", { waitUntil: "domcontentloaded" });
	await expect(page.getByRole("tab", { name: "内容处理" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	const recordsTable = page.getByRole("table").filter({ hasText: "v2.31.0" });
	await expect(
		recordsTable.getByText("v2.31.0", { exact: true }),
	).toBeVisible();
	const recordTypeTabs = page
		.getByRole("tabpanel", { name: "内容处理" })
		.getByRole("tablist");
	const recordTypeTabDimensions = await recordTypeTabs.evaluate((element) => ({
		width: element.getBoundingClientRect().width,
		parentWidth: element.parentElement?.getBoundingClientRect().width ?? 0,
	}));
	expect(recordTypeTabDimensions.width).toBeLessThan(
		recordTypeTabDimensions.parentWidth / 2,
	);
	expect(
		await page.evaluate(
			() => document.documentElement.scrollWidth <= window.innerWidth,
		),
	).toBe(true);
	const minAttempts = page.getByRole("slider", { name: "最小总尝试次数" });
	const maxAttempts = page.getByRole("slider", { name: "最大总尝试次数" });
	await minAttempts.press("ArrowRight");
	await minAttempts.press("ArrowRight");
	await maxAttempts.press("Home");
	await maxAttempts.press("ArrowRight");
	await maxAttempts.press("ArrowRight");
	await maxAttempts.press("ArrowRight");
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("attempt_min"))
		.toBe("2");
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("attempt_max"))
		.toBe("5");
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("page"))
		.toBe("1");
	await page.getByRole("button", { name: "重置尝试次数筛选" }).click();
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("attempt_min") ?? null)
		.toBeNull();

	await page.waitForTimeout(750);
	const listRequestsBeforeDetail = listRequests.length;
	const activityRequestsBeforeDetail = activityRequests.length;
	await page.getByRole("button", { name: "查看 v2.31.0 详情" }).click();
	const recordSheet = page.getByRole("dialog", { name: "记录详情" });
	await expect(recordSheet).toBeVisible();
	await expect(recordSheet.getByText("尝试 1 次")).toBeVisible();
	await expect(
		recordSheet.getByText("gpt-4o-mini", { exact: true }),
	).toBeVisible();
	await expect(recordSheet.getByText("Markdown 结构校验失败")).toBeVisible();
	await expect(
		recordSheet
			.getByRole("button", { name: "查看润色第 2 次尝试详情" })
			.getByText("排队中", { exact: true }),
	).toBeVisible();
	await recordSheet.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(recordSheet).toHaveCount(0);
	expect(listRequests).toHaveLength(listRequestsBeforeDetail);
	expect(activityRequests).toHaveLength(activityRequestsBeforeDetail);
	await page.getByRole("button", { name: "查看 v2.31.0 详情" }).click();
	await expect(recordSheet).toBeVisible();

	await page.getByRole("button", { name: "查看润色第 1 次尝试详情" }).click();
	await expect(page.getByRole("dialog", { name: "尝试详情" })).toBeVisible();
	const llmButton = page
		.getByText("gpt-4o-mini", { exact: true })
		.locator("xpath=ancestor::button[1]");
	await llmButton.click();
	await expect(
		page.getByRole("dialog", { name: "模型调用详情" }),
	).toBeVisible();
	await expect(page.getByText("mock llm failed")).toBeVisible();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/ai-records\/release\/release-audit-1\?ai_attempt=work-polish-1%3A1&ai_llm=llm-call-1$/,
	);
});

test("collection activity handoff keeps the selected map and list state", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const listRequests: URL[] = [];
	const activityRequests: URL[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/ai-records/release")
			listRequests.push(url);
		if (url.pathname === "/api/admin/jobs/ai-records/release/activity")
			activityRequests.push(url);
	});
	const records = Array.from({ length: 21 }, (_, index) => ({
		id: `release-grid-${index + 1}`,
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: `Grid record ${index + 1}`,
		occurred_at: "2026-09-24T11:30:00.000Z",
		detected_at: null,
		generated_at: null,
		polish: {
			status: "ready",
			attempt_count: 1,
			started_at: null,
			last_attempt_at: "2026-09-24T11:30:00.000Z",
			finished_at: null,
		},
	}));
	const selectedRecord = records[20];
	const activity = collectionActivityFixture(
		selectedRecord.id,
		selectedRecord.title,
	);
	const activityCellId = `${selectedRecord.id}:2026-09-24T11:30:00.000Z`;
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const url = new URL(route.request().url());
		if (url.pathname === "/api/admin/jobs/ai-records/release") {
			const currentPage = Number(url.searchParams.get("page") ?? "1");
			const offset = (currentPage - 1) * 20;
			return json(route, {
				items: records.slice(offset, offset + 20),
				page: currentPage,
				page_size: 20,
				total: records.length,
			});
		}
		if (url.pathname === "/api/admin/jobs/ai-records/release/activity")
			return json(route, activity);
		if (
			url.pathname === `/api/admin/jobs/ai-records/release/${selectedRecord.id}`
		)
			return json(route, { record: selectedRecord, attempts: [] });
		return route.fallback();
	});

	await page.goto("/admin/jobs/ai-records", { waitUntil: "domcontentloaded" });
	const activityCell = page.locator(
		`[data-activity-cell-id="${activityCellId}"]`,
	);
	await expect(activityCell).toBeVisible();
	await page.getByRole("button", { name: "润色筛选" }).click();
	await page.getByRole("checkbox", { name: "排队中" }).check();
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("polish_status"))
		.toBe("queued");
	await page.keyboard.press("Escape");
	await page.getByRole("button", { name: "下一页" }).click();
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("page"))
		.toBe("2");
	await expect(
		page.getByRole("row").filter({ hasText: selectedRecord.title }),
	).toBeVisible();
	await page.evaluate(() => window.scrollTo(0, 180));
	// Playwright scrolls a target into view before clicking it. Bring the cell
	// into view first so the assertion below measures the detail sheet's effect
	// instead of the click's own scroll.
	await activityCell.evaluate((el) => el.scrollIntoView({ block: "center" }));
	await page.waitForTimeout(150);
	const scrollBeforeDetail = await page.evaluate(() => window.scrollY);
	const listRequestsBeforeDetail = listRequests.length;
	const activityRequestsBeforeDetail = activityRequests.length;

	await activityCell.click();
	const recordSheet = page.getByRole("dialog", { name: "记录详情" });
	await expect(recordSheet).toBeVisible();
	await expect(
		recordSheet.getByRole("heading", { name: "润色" }),
	).toBeVisible();
	await expect(recordSheet.getByText("尝试 1 次")).toBeVisible();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/ai-records\/release\/release-grid-21/,
	);
	await page.mouse.move(5, 5);
	await expect(page.locator("[data-activity-grid-root]")).toBeVisible();
	await expect(activityCell).toHaveAttribute("aria-pressed", "true");
	await expect(
		page.locator("[data-activity-grid-root] [aria-busy='true']"),
	).toHaveCount(0);
	await page.waitForTimeout(500);
	await expect
		.poll(() => page.evaluate(() => window.scrollY))
		.toBe(scrollBeforeDetail);
	expect(listRequests).toHaveLength(listRequestsBeforeDetail);
	expect(activityRequests).toHaveLength(activityRequestsBeforeDetail);
	await page.screenshot({
		path: "test-results/collection-activity-detail-handoff.png",
	});

	await recordSheet.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(recordSheet).toHaveCount(0);
	await expect(activityCell).toBeVisible();
	await expect(activityCell).toHaveAttribute("aria-pressed", "true");
	await expect
		.poll(() => listRequests.at(-1)?.searchParams.get("page"))
		.toBe("2");
	await expect(page.getByRole("button", { name: "润色筛选" })).toContainText(
		"1 项已选",
	);
	await expect
		.poll(() => page.evaluate(() => window.scrollY))
		.toBe(scrollBeforeDetail);
	expect(listRequests).toHaveLength(listRequestsBeforeDetail);
	expect(activityRequests).toHaveLength(activityRequestsBeforeDetail);
});

test("cold collection detail renders one activity read before loading the list", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const listRequests: URL[] = [];
	const activityRequests: URL[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/ai-records/release")
			listRequests.push(url);
		if (url.pathname === "/api/admin/jobs/ai-records/release/activity")
			activityRequests.push(url);
	});
	const record = {
		id: "release-cold-success-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "Cold detail success record",
		occurred_at: "2026-09-24T11:30:00.000Z",
		detected_at: null,
		generated_at: null,
		polish: {
			status: "ready",
			attempt_count: 1,
			started_at: null,
			last_attempt_at: "2026-09-24T11:30:00.000Z",
			finished_at: null,
		},
	};
	const activity = collectionActivityFixture(record.id, record.title);
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname === "/api/admin/jobs/ai-records/release")
			return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
		if (pathname === "/api/admin/jobs/ai-records/release/activity")
			return json(route, activity);
		if (pathname === `/api/admin/jobs/ai-records/release/${record.id}`)
			return json(route, { record, attempts: [] });
		return route.fallback();
	});

	await page.goto(`/admin/jobs/ai-records/release/${record.id}`, {
		waitUntil: "domcontentloaded",
	});
	const recordSheet = page.getByRole("dialog", { name: "记录详情" });
	await expect(recordSheet).toBeVisible();
	const activityCell = page.locator(
		`[data-activity-cell-id="${record.id}:2026-09-24T11:30:00.000Z"]`,
	);
	await expect(activityCell).toBeVisible();
	await expect.poll(() => activityRequests.length).toBe(1);
	await expect(
		page.locator("[data-activity-grid-root] [aria-busy='true']"),
	).toHaveCount(0);
	expect(listRequests).toHaveLength(0);

	await recordSheet.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(recordSheet).toHaveCount(0);
	await expect(page.getByRole("table")).toBeVisible();
	await expect.poll(() => listRequests.length).toBe(1);
	await expect(activityCell).toBeVisible();
	expect(activityRequests).toHaveLength(1);
});

test("cold collection detail reads activity once and retries only after failure", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const listRequests: URL[] = [];
	const activityRequests: URL[] = [];
	let activityResponseCount = 0;
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/ai-records/release")
			listRequests.push(url);
		if (url.pathname === "/api/admin/jobs/ai-records/release/activity")
			activityRequests.push(url);
	});
	const record = {
		id: "release-cold-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "Cold detail record",
		occurred_at: "2026-09-24T11:30:00.000Z",
		detected_at: null,
		generated_at: null,
		polish: {
			status: "ready",
			attempt_count: 1,
			started_at: null,
			last_attempt_at: "2026-09-24T11:30:00.000Z",
			finished_at: null,
		},
	};
	const activity = collectionActivityFixture(record.id, record.title);
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname === "/api/admin/jobs/ai-records/release")
			return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
		if (pathname === "/api/admin/jobs/ai-records/release/activity") {
			activityResponseCount += 1;
			if (activityResponseCount === 1) {
				return json(
					route,
					{ error: { code: "mock_activity_failure", message: "temporary" } },
					503,
				);
			}
			return json(route, activity);
		}
		if (pathname === `/api/admin/jobs/ai-records/release/${record.id}`)
			return json(route, { record, attempts: [] });
		return route.fallback();
	});

	await page.goto(`/admin/jobs/ai-records/release/${record.id}`, {
		waitUntil: "domcontentloaded",
	});
	const recordSheet = page.getByRole("dialog", { name: "记录详情" });
	await expect(recordSheet).toBeVisible();
	await expect.poll(() => activityRequests.length).toBe(1);
	await expect(
		page.locator('section[aria-label="内容处理活动"] h3'),
	).toHaveText("最近 12 小时活动暂不可用");
	expect(listRequests).toHaveLength(0);

	await recordSheet.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(recordSheet).toHaveCount(0);
	await expect(page.getByRole("table")).toBeVisible();
	await expect(
		page.locator('section[aria-label="内容处理活动"] h3'),
	).toHaveText("最近 12 小时活动暂不可用");
	expect(activityRequests).toHaveLength(1);
	expect(listRequests).toHaveLength(1);
	await page.locator('section[aria-label="内容处理活动"] button').click();
	const activityCell = page.locator(
		`[data-activity-cell-id="${record.id}:2026-09-24T11:30:00.000Z"]`,
	);
	await expect(activityCell).toBeVisible();
	expect(activityRequests).toHaveLength(2);
	expect(listRequests).toHaveLength(1);
});

test("content processing attempt filter stays full-width without mobile overflow", async ({
	page,
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const record = {
		id: "release-mobile-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "移动端来源记录",
		occurred_at: "2026-04-15T03:20:00Z",
		detected_at: null,
		generated_at: null,
		polish: {
			status: "not_recorded",
			attempt_count: 0,
			started_at: null,
			last_attempt_at: null,
			finished_at: null,
		},
	};
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname === "/api/admin/jobs/ai-records/release") {
			return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
		}
		return route.fallback();
	});

	await page.goto("/admin/jobs/ai-records", { waitUntil: "domcontentloaded" });
	await expect(
		page.getByRole("button", { name: /移动端来源记录/ }),
	).toBeVisible();
	await page.getByRole("button", { name: /移动端来源记录/ }).click();
	const mobileDetail = page.getByRole("dialog", { name: "记录详情" });
	await expect(mobileDetail).toBeVisible();
	const mobileDetailBox = await mobileDetail.boundingBox();
	expect(mobileDetailBox).not.toBeNull();
	expect(mobileDetailBox?.height ?? 0).toBeLessThan(844 * 0.9);
	await mobileDetail.getByRole("button", { name: "关闭", exact: true }).click();
	await expect(mobileDetail).toHaveCount(0);
	const filter = page.getByRole("group", { name: "尝试次数筛选" });
	const filterBox = await filter.boundingBox();
	expect(filterBox).not.toBeNull();
	expect(filterBox?.width ?? 0).toBeLessThanOrEqual(358);
	expect(
		await page.evaluate(
			() => document.documentElement.scrollWidth <= window.innerWidth,
		),
	).toBe(true);
});

test("content processing empty state explains filter recovery", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname === "/api/admin/jobs/ai-records/release") {
			return json(route, { items: [], page: 1, page_size: 20, total: 0 });
		}
		return route.fallback();
	});

	await page.goto("/admin/jobs/ai-records?ai_polish_status=failed", {
		waitUntil: "domcontentloaded",
	});
	const emptyState = page.locator('[data-collection-empty-state="true"]');
	await expect(emptyState).toBeVisible();
	await expect(
		emptyState.getByRole("heading", { name: "没有符合条件的记录" }),
	).toBeVisible();
	await expect(
		emptyState.getByRole("button", { name: "清除筛选", exact: true }),
	).toBeVisible();

	await emptyState
		.getByRole("button", { name: "清除筛选", exact: true })
		.click();
	await expect(page).toHaveURL(/\/admin\/jobs\/ai-records(?:\?|$)/);
	await expect(
		emptyState.getByRole("heading", {
			name: "当前时间范围暂无采集记录",
		}),
	).toBeVisible();
	await expect(
		emptyState.getByRole("button", { name: "清除筛选", exact: true }),
	).toHaveCount(0);
});

test("content processing keeps the last list visible after a refresh timeout", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const record = {
		id: "release-stale-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "v2.32.0",
		occurred_at: "2026-04-15T03:20:00Z",
		detected_at: "2026-04-15T03:21:00Z",
		generated_at: null,
		polish: {
			status: "ready",
			display_status: "succeeded",
			status_origin: "task",
			attempt_count: 1,
			started_at: null,
			last_attempt_at: null,
			finished_at: null,
		},
	};
	let listCalls = 0;
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const pathname = new URL(route.request().url()).pathname;
		if (pathname !== "/api/admin/jobs/ai-records/release") {
			return route.fallback();
		}
		listCalls += 1;
		if (listCalls === 1) {
			return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
		}
		return json(
			route,
			{
				error: {
					code: "admin_collection_records_timeout",
					message: "admin collection records read timed out",
				},
			},
			503,
		);
	});

	await page.goto("/admin/jobs/ai-records", { waitUntil: "domcontentloaded" });
	const recordsTable = page.getByRole("table");
	await expect(
		recordsTable.getByText("v2.32.0", { exact: true }),
	).toBeVisible();
	await expect.poll(() => listCalls).toBe(1);
	await page.getByRole("button", { name: "刷新记录" }).first().click();
	await expect.poll(() => listCalls).toBe(2);
	await expect(
		page.getByRole("heading", { name: "记录暂时无法读取" }),
	).toBeVisible();
	await expect(
		recordsTable.getByText("v2.32.0", { exact: true }),
	).toBeVisible();
	await expect(
		recordsTable.getByRole("button", { name: "查看 v2.32.0 详情" }),
	).toBeDisabled();
});

test("content processing hides the previous query after a filter read failure", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	const record = {
		id: "release-filter-failure-1",
		kind: "release" as const,
		repository: "octo-demo/release-lab",
		title: "v2.33.0",
		occurred_at: "2026-04-15T03:20:00Z",
		detected_at: "2026-04-15T03:21:00Z",
		generated_at: null,
		polish: {
			status: "ready",
			attempt_count: 1,
			started_at: "2026-04-15T03:22:00Z",
			last_attempt_at: "2026-04-15T03:22:01Z",
			finished_at: "2026-04-15T03:22:01Z",
		},
	};
	await page.route("**/api/admin/jobs/ai-records/**", async (route) => {
		const url = new URL(route.request().url());
		if (url.pathname !== "/api/admin/jobs/ai-records/release") {
			return route.fallback();
		}
		if (url.searchParams.get("polish_status") === "failed") {
			return json(
				route,
				{
					error: {
						code: "admin_collection_records_timeout",
						message: "admin collection records read timed out",
					},
				},
				503,
			);
		}
		return json(route, { items: [record], page: 1, page_size: 20, total: 1 });
	});

	await page.goto("/admin/jobs/ai-records", { waitUntil: "domcontentloaded" });
	const recordsTable = page.getByRole("table");
	await expect(recordsTable.getByText("v2.33.0", { exact: true })).toHaveCount(
		1,
	);
	await page.getByRole("button", { name: "润色筛选" }).click();
	await page.getByRole("checkbox", { name: "失败" }).check();

	await expect(
		page.getByRole("heading", { name: "记录暂时无法读取" }),
	).toHaveCount(1);
	await expect(page.getByRole("table")).toHaveCount(0);
	await expect(page.getByRole("button", { name: "润色筛选" })).toContainText(
		"1 项已选",
	);
});

test("admin requests grouped LLM call ordering and renders the response", async ({
	page,
}) => {
	const callRequests: URL[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/llm/calls") callRequests.push(url);
	});
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });

	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(page.getByRole("heading", { name: "LLM 调度" })).toBeVisible();
	await expect(page.getByText("调度器状态")).toHaveCount(0);
	await expect(page.getByText("等待 / 进行中")).toHaveCount(0);

	const llmCallIds = await page
		.locator("p")
		.filter({ hasText: /^ID: llm-call-/ })
		.allTextContents();
	expect(llmCallIds).toEqual([
		"ID: llm-call-2",
		"ID: llm-call-3",
		"ID: llm-call-1",
	]);
	expect(
		callRequests.some(
			(request) =>
				request.searchParams.get("sort") === "status_grouped" &&
				request.searchParams.get("page") === "1" &&
				request.searchParams.get("page_size") === "20",
		),
	).toBe(true);
});

test("admin keeps rapid LLM filter edits in the shareable URL", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	await page
		.getByRole("textbox", { name: "LLM 调用来源筛选" })
		.fill("job.api.summarize_release_smart");
	await page
		.getByRole("textbox", { name: "LLM 调用模型筛选" })
		.pressSequentially("gpt-4o-mini");

	await expect
		.poll(() => {
			const search = new URL(page.url()).searchParams;
			return {
				model: search.get("llm_model"),
				source: search.get("llm_source"),
			};
		})
		.toEqual({
			model: "gpt-4o-mini",
			source: "job.api.summarize_release_smart",
		});
});

test("admin llm activity defaults to chart and keeps list filters independent", async ({
	page,
}) => {
	const activityRequests: URL[] = [];
	page.on("request", (request) => {
		const url = new URL(request.url());
		if (url.pathname === "/api/admin/jobs/llm/activity") {
			activityRequests.push(url);
		}
	});
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	await expect(grid).toBeVisible({ timeout: 10_000 });
	const filterHeights = await Promise.all(
		[
			page.getByRole("combobox", { name: "LLM 调用状态筛选" }),
			page.getByRole("textbox", { name: "LLM 调用模型筛选" }),
			page.getByRole("button", { name: "LLM 开始时间范围" }),
			page.getByRole("button", { name: "LLM 结束时间范围" }),
		].map((filter) =>
			filter.evaluate((element) =>
				Math.round(element.getBoundingClientRect().height),
			),
		),
	);
	expect(filterHeights).toEqual([36, 36, 36, 36]);
	const activityViewButton = page.getByRole("button", {
		name: "显示模型活动图",
	});
	const cardsViewButton = page.getByRole("button", {
		name: "显示模型状态卡片",
	});
	await expect(activityViewButton).toHaveAttribute("aria-pressed", "true");
	await expect(activityViewButton).toHaveClass(/bg-primary/);
	await expect(cardsViewButton).toHaveAttribute("aria-pressed", "false");
	await expect(cardsViewButton).not.toHaveClass(/bg-primary/);
	const latestCell = grid.getByRole("button", {
		name: /gpt-4o-mini，成功 8，失败 2/,
	});
	await latestCell.click();
	const summary = page.getByTestId("llm-activity-summary");
	await expect(
		page.getByRole("dialog", { name: /起 1 小时的调用摘要$/ }),
	).toBeVisible();
	await expect(
		summary.getByTestId("activity-grid-preview-title"),
	).not.toContainText("gpt-");
	await expect(summary).toContainText("80%");
	await expect(summary).toContainText("67%");
	await latestCell.press("ArrowLeft");
	await expect(summary).toBeVisible();
	await page.keyboard.press("Escape");
	await expect(summary).toHaveCount(0);

	await page.getByRole("combobox", { name: "LLM 调用状态筛选" }).click();
	await page.getByRole("option", { name: "状态：失败" }).click();
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	expect(activityRequests.length).toBeGreaterThan(0);
	expect(activityRequests.every((request) => request.search === "")).toBe(true);

	await cardsViewButton.click();
	await expect(grid).toHaveCount(0);
	await expect(cardsViewButton).toHaveAttribute("aria-pressed", "true");
	await expect(cardsViewButton).toHaveClass(/bg-primary/);
	await expect(activityViewButton).not.toHaveClass(/bg-primary/);
	await expect(page.getByText("冷却中")).toBeVisible();
	await page.reload({ waitUntil: "domcontentloaded" });
	await expect(page.getByTestId("llm-activity-grid")).toBeVisible();
});

test("admin drills from LLM activity and model cards into shareable call filters", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto(
		"/admin/jobs/llm?llm_status=succeeded&llm_source=obsolete-source&llm_requested_by=obsolete-user&llm_time_field=started&llm_time_from=2026-02-26T00%3A00%3A00Z",
		{ waitUntil: "domcontentloaded" },
	);

	const grid = page.getByTestId("llm-activity-grid");
	const latestCell = grid.getByRole("button", {
		name: /gpt-4o-mini，成功 8，失败 2/,
	});
	await expect(latestCell).toBeVisible({ timeout: 10_000 });
	await latestCell.focus();
	await page.keyboard.press("ContextMenu");
	await expect(
		page.getByRole("menuitem", { name: "查看失败调用" }),
	).toBeVisible();
	await page.keyboard.press("Escape");

	await latestCell.click({ button: "right" });
	await page.getByRole("menuitem", { name: "查看失败调用" }).click();
	await expect
		.poll(() => {
			const search = new URL(page.url()).searchParams;
			return {
				status: search.get("llm_status"),
				model: search.get("llm_model"),
				source: search.get("llm_source"),
				requestedBy: search.get("llm_requested_by"),
				startedFrom: search.get("llm_started_from"),
				startedTo: search.get("llm_started_to"),
				finishedFrom: search.get("llm_finished_from"),
				finishedBefore: search.get("llm_finished_before"),
				legacyField: search.get("llm_time_field"),
			};
		})
		.toEqual({
			status: "failed",
			model: "gpt-4o-mini",
			source: null,
			requestedBy: null,
			startedFrom: null,
			startedTo: null,
			finishedFrom: "2026-02-26T02:00:00.000Z",
			finishedBefore: "2026-02-26T03:00:00.000Z",
			legacyField: null,
		});
	const results = page.getByRole("region", { name: "LLM 调用记录结果" });
	await expect(results).toBeFocused();
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	await latestCell.focus();
	await latestCell.click({ button: "right" });
	await page.getByRole("menuitem", { name: "查看失败调用" }).click();
	await expect(results).toBeFocused();
	await page.getByRole("button", { name: "LLM 结束时间范围" }).click();
	await expect(
		page.getByRole("group", { name: "LLM 结束时间后日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("group", { name: "LLM 结束时间前（不含）日历" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 结束时间后" }),
	).toHaveValue(
		await page.evaluate(() => {
			const value = new Date("2026-02-26T02:00:00.000Z");
			const pad = (part: number) => String(part).padStart(2, "0");
			return `${value.getFullYear()}/${pad(value.getMonth() + 1)}/${pad(value.getDate())} ${pad(value.getHours())}:${pad(value.getMinutes())}`;
		}),
	);
	await expect(
		page.getByRole("textbox", { name: "LLM 结束时间前（不含）" }),
	).toHaveValue(
		await page.evaluate(() => {
			const value = new Date("2026-02-26T03:00:00.000Z");
			const pad = (part: number) => String(part).padStart(2, "0");
			return `${value.getFullYear()}/${pad(value.getMonth() + 1)}/${pad(value.getDate())} ${pad(value.getHours())}:${pad(value.getMinutes())}`;
		}),
	);
	await page.keyboard.press("Escape");
	await page.getByRole("button", { name: "LLM 开始时间范围" }).click();
	await page
		.getByRole("textbox", { name: "LLM 开始时间后" })
		.fill("2026/02/26 01:00");
	await expect
		.poll(() => {
			const search = new URL(page.url()).searchParams;
			return {
				startedFrom: search.get("llm_started_from"),
				finishedFrom: search.get("llm_finished_from"),
				finishedBefore: search.get("llm_finished_before"),
			};
		})
		.toEqual({
			startedFrom: new Date("2026-02-26T01:00").toISOString(),
			finishedFrom: "2026-02-26T02:00:00.000Z",
			finishedBefore: "2026-02-26T03:00:00.000Z",
		});
	await page.keyboard.press("Escape");

	await page.goBack();
	await expect(page).toHaveURL(/llm_source=obsolete-source/);
	const restoredCell = page
		.getByTestId("llm-activity-grid")
		.getByRole("button", { name: /gpt-4o-mini，成功 8，失败 2/ });
	await restoredCell.click();
	await page.getByRole("button", { name: /gpt-4o-mini 的调用操作/ }).click();
	await page.getByRole("menuitem", { name: "查看全部调用" }).click();
	await expect
		.poll(() => {
			const search = new URL(page.url()).searchParams;
			return [
				search.get("llm_status"),
				search.get("llm_model"),
				search.get("llm_finished_from"),
				search.get("llm_finished_before"),
			];
		})
		.toEqual([
			null,
			"gpt-4o-mini",
			"2026-02-26T02:00:00.000Z",
			"2026-02-26T03:00:00.000Z",
		]);

	await page.getByRole("button", { name: "显示模型状态卡片" }).click();
	const modelStatusActions = page.getByRole("button", {
		name: /gpt-4o-mini 的调用操作/,
	});
	await modelStatusActions.focus();
	await page.keyboard.press("Shift+F10");
	await expect(
		page.getByRole("menuitem", { name: "查看失败调用" }),
	).toBeVisible();
	await page.keyboard.press("Escape");
	await modelStatusActions.dispatchEvent("pointerdown", {
		button: 0,
		isPrimary: true,
		pointerId: 1,
		pointerType: "touch",
	});
	await expect(page.getByRole("menu")).toHaveCount(1);
	await page.waitForTimeout(800);
	await expect(page.getByRole("menu")).toHaveCount(1);
	await page
		.locator('button[aria-label="gpt-4o-mini 的调用操作"]')
		.dispatchEvent("pointerup", {
			button: 0,
			isPrimary: true,
			pointerId: 1,
			pointerType: "touch",
		});
	await page.keyboard.press("Escape");
	await modelStatusActions.click();
	await page.getByRole("menuitem", { name: "查看全部调用" }).click();
	await expect
		.poll(() => {
			const search = new URL(page.url()).searchParams;
			return {
				model: search.get("llm_model"),
				startedFrom: search.get("llm_started_from"),
				startedTo: search.get("llm_started_to"),
				finishedFrom: search.get("llm_finished_from"),
				finishedBefore: search.get("llm_finished_before"),
			};
		})
		.toEqual({
			model: "gpt-4o-mini",
			startedFrom: null,
			startedTo: null,
			finishedFrom: null,
			finishedBefore: null,
		});
});

test("admin llm activity keeps context-menu hit targets spaced", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1200, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	const firstModelCells = grid.getByRole("button", { name: /gpt-4o-mini/ });
	const secondModelCells = grid.getByRole("button", { name: /gpt-4\.1-mini/ });
	await expect(firstModelCells.first()).toBeVisible({ timeout: 10_000 });
	const [firstCellBox, secondCellBox, nextRowCellBox] = await Promise.all([
		firstModelCells.nth(0).boundingBox(),
		firstModelCells.nth(1).boundingBox(),
		secondModelCells.nth(0).boundingBox(),
	]);
	expect(firstCellBox).not.toBeNull();
	expect(secondCellBox).not.toBeNull();
	expect(nextRowCellBox).not.toBeNull();
	expect(
		Math.abs(
			(firstCellBox?.x ?? 0) +
				(firstCellBox?.width ?? 0) -
				(secondCellBox?.x ?? 0),
		),
	).toBeGreaterThanOrEqual(1.5);
	expect(
		Math.abs(
			(firstCellBox?.y ?? 0) +
				(firstCellBox?.height ?? 0) -
				(nextRowCellBox?.y ?? 0),
		),
	).toBeGreaterThanOrEqual(1.5);

	await page.mouse.click(
		secondCellBox?.x ?? 0,
		(firstCellBox?.y ?? 0) + (firstCellBox?.height ?? 0) / 2,
		{ button: "right" },
	);
	await expect(
		page.getByRole("menuitem", { name: "查看失败调用" }),
	).toBeVisible();
});

test("admin llm activity keeps the pointer tooltip clear of the grid", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1200, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	const cells = grid.getByRole("button", { name: /gpt-4o-mini/ });
	await expect(cells.first()).toBeVisible({ timeout: 10_000 });
	await cells.nth(20).hover();

	const summary = page.getByTestId("llm-activity-summary");
	await expect(summary).toBeVisible();
	const [summaryBox, cellBoxes] = await Promise.all([
		summary.boundingBox(),
		cells.evaluateAll((nodes) =>
			nodes
				.filter((node) => {
					const style = window.getComputedStyle(node);
					return style.display !== "none" && style.visibility !== "hidden";
				})
				.map((node) => {
					const box = node.getBoundingClientRect();
					return {
						left: box.left,
						right: box.right,
						top: box.top,
						bottom: box.bottom,
					};
				}),
		),
	]);
	expect(summaryBox).not.toBeNull();
	expect(
		cellBoxes.some(
			(cell) =>
				(summaryBox?.x ?? 0) < cell.right &&
				(summaryBox?.x ?? 0) + (summaryBox?.width ?? 0) > cell.left &&
				(summaryBox?.y ?? 0) < cell.bottom &&
				(summaryBox?.y ?? 0) + (summaryBox?.height ?? 0) > cell.top,
		),
	).toBe(false);

	// 悬停预览不接收指针：穿过浮窗落到页面上仍按离开网格处理。
	await expect(summary).toHaveAttribute("role", "tooltip");
	await page.mouse.move((summaryBox?.x ?? 0) + 12, (summaryBox?.y ?? 0) + 12);
	await expect(summary).toHaveCount(0, { timeout: 800 });
});

test("admin llm activity keeps the preview across cell gaps", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1200, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	const cells = grid.getByRole("button", { name: /gpt-4o-mini/ });
	await expect(cells.first()).toBeVisible({ timeout: 10_000 });
	const summary = page.getByTestId("llm-activity-summary");
	const title = page.getByTestId("activity-grid-preview-title");

	// 该行最左侧的格子：只有行标签空白在它左边，最近格子唯一。
	const firstCell = cells.first();
	const box = await firstCell.boundingBox();
	expect(box).not.toBeNull();
	await firstCell.hover();
	await expect(summary).toBeVisible();
	const firstTitle = (await title.textContent()) ?? "";
	expect(firstTitle).toMatch(/起 1 小时的调用摘要$/);

	// 格子间隙（本例约 9px）仍属于网格：预览保持同一格数据，不得关闭或跳格。
	await page.mouse.move(
		(box?.x ?? 0) + (box?.width ?? 0) + 0.5,
		(box?.y ?? 0) + (box?.height ?? 0) / 2,
	);
	await page.waitForTimeout(300);
	await expect(summary).toBeVisible();
	await expect(title).toHaveText(firstTitle);

	// 指针离开网格：悬浮预览必须在需求上界（200ms + 余量）内消失。
	await page.mouse.move(4, 4);
	const leftAt = Date.now();
	await expect(summary).toHaveCount(0, { timeout: 2_000 });
	expect(Date.now() - leftAt).toBeLessThan(800);

	// 从网格外直接落进同行左侧的行标签空白：按最近格子显示，而不是留空。
	await page.mouse.move(
		(box?.x ?? 0) - 20,
		(box?.y ?? 0) + (box?.height ?? 0) / 2,
	);
	await expect(summary).toBeVisible();
	await expect(title).toHaveText(firstTitle);
});

test("admin llm activity returns a pinned preview to its cell after the pointer leaves", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1200, height: 900 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	const cells = grid.getByRole("button", { name: /gpt-4o-mini/ });
	await expect(cells.first()).toBeVisible({ timeout: 10_000 });
	const summary = page.getByTestId("llm-activity-summary");
	const title = page.getByTestId("activity-grid-preview-title");
	const pinnedCell = cells.first();
	const hoverCell = cells.nth(1);
	const pinnedBox = await pinnedCell.boundingBox();
	const hoverBox = await hoverCell.boundingBox();
	expect(pinnedBox).not.toBeNull();
	expect(hoverBox).not.toBeNull();

	await pinnedCell.click();
	await expect(summary).toHaveAttribute("role", "dialog");
	const pinnedTitle = (await title.textContent()) ?? "";
	expect(pinnedTitle).toMatch(/起 1 小时的调用摘要$/);

	// 指针进入其他格子：预览临时跟随指针，但仍保持固定态。
	await hoverCell.hover();
	await expect(summary).toHaveAttribute("role", "dialog");
	await expect(title).not.toHaveText(pinnedTitle);

	// 经行标签空白离开网格（焦点仍留在固定格子上）：预览必须回到被固定的格子。
	await page.mouse.move(
		(pinnedBox?.x ?? 0) - 20,
		(pinnedBox?.y ?? 0) + (pinnedBox?.height ?? 0) / 2,
	);
	await expect(title).not.toHaveText(pinnedTitle);
	await page.mouse.move(4, 4);
	await expect(title).toHaveText(pinnedTitle, { timeout: 800 });
	await expect(summary).toBeVisible();
});

test("admin llm activity reanchors a pinned tooltip after activity refresh", async ({
	page,
}) => {
	await page.setViewportSize({ width: 1200, height: 900 });
	await installAdminJobsMocks(page, {
		emitStreamEvents: false,
		activityRefreshOnSecondRequest: true,
		delayRules: [
			{
				pathname: "/api/admin/jobs/llm/activity",
				afterCount: 1,
				times: 1,
				delayMs: 500,
			},
		],
	});
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	const cells = grid.locator('button[aria-label*="gpt-4o-mini"]');
	await expect(cells.first()).toBeVisible({ timeout: 10_000 });
	await expect(cells).toHaveCount(50, { timeout: 10_000 });
	const pinnedCell = cells.nth(20);
	const pinnedLabel = await pinnedCell.getAttribute("aria-label");
	expect(pinnedLabel).not.toBeNull();
	await pinnedCell.click();
	// 固定后把指针移出网格：预览应回到被固定的格子，而不是残留的悬浮格子。
	await page.mouse.move(4, 4);

	const summary = page.getByTestId("llm-activity-summary");
	await expect(summary).toBeVisible();
	const activeCellSelector =
		'button[aria-expanded="true"][aria-label*="gpt-4o-mini"]';
	const beforeActiveCell = await grid.locator(activeCellSelector).boundingBox();
	const beforeTooltip = await summary.boundingBox();
	await page
		.getByRole("button", { name: "刷新" })
		.first()
		.dispatchEvent("click");
	await expect(summary).toBeVisible();
	await expect(
		grid.getByRole("button", { name: pinnedLabel ?? "" }),
	).toBeVisible();
	await page.waitForTimeout(700);
	const afterActiveCell = await grid.locator(activeCellSelector).boundingBox();
	const afterTooltip = await summary.boundingBox();
	expect(beforeActiveCell).not.toBeNull();
	expect(afterActiveCell).not.toBeNull();
	expect(beforeTooltip).not.toBeNull();
	expect(afterTooltip).not.toBeNull();
	expect(
		Math.abs((afterActiveCell?.x ?? 0) - (beforeActiveCell?.x ?? 0)),
	).toBeGreaterThan(0);
	expect(
		Math.abs((afterTooltip?.x ?? 0) - (beforeTooltip?.x ?? 0)),
	).toBeGreaterThan(0);
	const activeCellShift =
		(afterActiveCell?.x ?? 0) +
		(afterActiveCell?.width ?? 0) / 2 -
		((beforeActiveCell?.x ?? 0) + (beforeActiveCell?.width ?? 0) / 2);
	const tooltipShift =
		(afterTooltip?.x ?? 0) +
		(afterTooltip?.width ?? 0) / 2 -
		((beforeTooltip?.x ?? 0) + (beforeTooltip?.width ?? 0) / 2);
	expect(Math.abs(tooltipShift - activeCellShift)).toBeLessThan(1);
	const refreshedCellBoxes = await cells.evaluateAll((nodes) =>
		nodes
			.filter((node) => {
				const style = window.getComputedStyle(node);
				return style.display !== "none" && style.visibility !== "hidden";
			})
			.map((node) => {
				const box = node.getBoundingClientRect();
				return {
					left: box.left,
					right: box.right,
					top: box.top,
					bottom: box.bottom,
				};
			}),
	);
	expect(
		refreshedCellBoxes.some(
			(cell) =>
				(afterTooltip?.x ?? 0) < cell.right &&
				(afterTooltip?.x ?? 0) + (afterTooltip?.width ?? 0) > cell.left &&
				(afterTooltip?.y ?? 0) < cell.bottom &&
				(afterTooltip?.y ?? 0) + (afterTooltip?.height ?? 0) > cell.top,
		),
	).toBe(false);
});

test("admin llm activity handles tooltip edges across rows and viewports", async ({
	page,
}) => {
	for (const viewport of [
		{ width: 1200, height: 500 },
		{ width: 393, height: 852 },
	]) {
		await page.setViewportSize(viewport);
		await installAdminJobsMocks(page, { emitStreamEvents: false });
		await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

		const grid = page.getByTestId("llm-activity-grid");
		await expect(grid).toBeVisible({ timeout: 10_000 });
		await grid.scrollIntoViewIfNeeded();
		const visibleCells = grid.locator(
			'button[aria-controls="llm-activity-summary"]:visible',
		);
		await expect(visibleCells.first()).toBeVisible();
		await visibleCells.first().hover();

		const summary = page.getByTestId("llm-activity-summary");
		await expect(summary).toBeVisible();
		const [summaryBox, viewportOverflow] = await Promise.all([
			summary.boundingBox(),
			page.evaluate(() => ({
				documentOverflow:
					document.documentElement.scrollWidth -
					document.documentElement.clientWidth,
				viewportWidth: window.innerWidth,
				viewportHeight: window.innerHeight,
			})),
		]);
		expect(summaryBox).not.toBeNull();
		expect(summaryBox?.x ?? -1).toBeGreaterThanOrEqual(0);
		expect(summaryBox?.y ?? -1).toBeGreaterThanOrEqual(0);
		expect((summaryBox?.x ?? 0) + (summaryBox?.width ?? 0)).toBeLessThanOrEqual(
			viewportOverflow.viewportWidth,
		);
		expect(
			(summaryBox?.y ?? 0) + (summaryBox?.height ?? 0),
		).toBeLessThanOrEqual(viewportOverflow.viewportHeight);
		expect(viewportOverflow.documentOverflow).toBeLessThanOrEqual(1);

		const cellBoxes = await visibleCells.evaluateAll((nodes) =>
			nodes.map((node) => {
				const rect = node.getBoundingClientRect();
				return {
					left: rect.left,
					right: rect.right,
					top: rect.top,
					bottom: rect.bottom,
				};
			}),
		);
		expect(
			cellBoxes.some(
				(cell) =>
					(summaryBox?.x ?? 0) < cell.right &&
					(summaryBox?.x ?? 0) + (summaryBox?.width ?? 0) > cell.left &&
					(summaryBox?.y ?? 0) < cell.bottom &&
					(summaryBox?.y ?? 0) + (summaryBox?.height ?? 0) > cell.top,
			),
		).toBe(false);

		await visibleCells.last().click();
		await page.mouse.wheel(0, 120);
		await expect(summary).toBeVisible();
		await page.keyboard.press("Escape");
		await expect(summary).toHaveCount(0);
	}
});

test("admin llm activity fits a dynamic recent window without horizontal overflow", async ({
	page,
}) => {
	const visibleBucketCounts: number[] = [];
	for (const width of [1200, 960, 640, 393, 320]) {
		await page.setViewportSize({ width, height: 852 });
		await installAdminJobsMocks(page, { emitStreamEvents: false });
		await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

		const grid = page.getByTestId("llm-activity-grid");
		const cells = grid.getByRole("button", { name: /gpt-4o-mini/ });
		await expect(cells.first()).toBeVisible({ timeout: 10_000 });
		const [visibleCells, layout] = await Promise.all([
			cells.evaluateAll(
				(nodes) =>
					nodes.filter((node) => {
						const style = window.getComputedStyle(node);
						return (
							style.display !== "none" &&
							style.visibility !== "hidden" &&
							node.getBoundingClientRect().width > 0
						);
					}).length,
			),
			page.evaluate(() => ({
				documentOverflow:
					document.documentElement.scrollWidth -
					document.documentElement.clientWidth,
			})),
		]);
		visibleBucketCounts.push(visibleCells);
		expect(visibleCells).toBeGreaterThan(0);
		expect(visibleCells).toBeLessThanOrEqual(50);
		expect(layout.documentOverflow).toBeLessThanOrEqual(1);
		expect(
			await grid.evaluate((node) => node.scrollWidth - node.clientWidth),
		).toBeLessThanOrEqual(1);
		expect(
			await grid.evaluate((node) => {
				const surface = node.querySelector<HTMLElement>(
					'[data-testid="llm-activity-surface"]',
				);
				const rowCells = Array.from(
					node.querySelectorAll<HTMLButtonElement>(
						'button[aria-label*="gpt-4o-mini"]',
					),
				);
				const lastCell = rowCells.at(-1);
				if (!surface || !lastCell) return Number.POSITIVE_INFINITY;
				return (
					surface.getBoundingClientRect().right -
					lastCell.getBoundingClientRect().right
				);
			}),
		).toBeLessThanOrEqual(2);
		if (width >= 640) {
			const timeLabels = grid.getByTestId("llm-activity-time-label");
			const surfaceBox = await grid
				.getByTestId("llm-activity-surface")
				.boundingBox();
			const [firstTimeLabel, lastTimeLabel] = await Promise.all([
				timeLabels.first().boundingBox(),
				timeLabels.last().boundingBox(),
			]);
			const timeLabelBoxes = await timeLabels.evaluateAll((nodes) =>
				nodes
					.map((node) => node.getBoundingClientRect())
					.filter((rect) => rect.width > 0)
					.map((rect) => ({ left: rect.left, right: rect.right }))
					.sort((left, right) => left.left - right.left),
			);
			expect(await timeLabels.count()).toBeGreaterThan(1);
			expect(surfaceBox).not.toBeNull();
			for (const labelBox of [firstTimeLabel, lastTimeLabel]) {
				expect(labelBox).not.toBeNull();
				expect(labelBox?.x ?? 0).toBeGreaterThanOrEqual(
					(surfaceBox?.x ?? 0) - 1,
				);
				expect((labelBox?.x ?? 0) + (labelBox?.width ?? 0)).toBeLessThanOrEqual(
					(surfaceBox?.x ?? 0) + (surfaceBox?.width ?? 0) + 1,
				);
			}
			for (let index = 1; index < timeLabelBoxes.length; index += 1) {
				expect(timeLabelBoxes[index - 1].right).toBeLessThanOrEqual(
					timeLabelBoxes[index].left + 1,
				);
			}
		}
		const visibleCellBoxes = await cells.evaluateAll((nodes) =>
			nodes
				.filter((node) => {
					const style = window.getComputedStyle(node);
					return (
						style.display !== "none" &&
						style.visibility !== "hidden" &&
						node.getBoundingClientRect().width > 0
					);
				})
				.map((node) => {
					const box = node.getBoundingClientRect();
					return { left: box.left, right: box.right };
				}),
		);
		if (visibleCellBoxes.length >= 2) {
			expect(
				visibleCellBoxes[1].left - visibleCellBoxes[0].right,
			).toBeGreaterThanOrEqual(2);
		}

		if (width < 640) {
			await expect(grid.getByRole("list", { name: "模型图例" })).toBeVisible();
		}
	}

	expect(visibleBucketCounts[0]).toBeGreaterThan(visibleBucketCounts[2]);
	expect(visibleBucketCounts[1]).toBeGreaterThan(visibleBucketCounts[2]);
	expect(visibleBucketCounts[3]).toBeGreaterThan(visibleBucketCounts[4]);
});

test("admin llm activity prioritizes the grid on mobile", async ({ page }) => {
	await page.setViewportSize({ width: 393, height: 852 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	const grid = page.getByTestId("llm-activity-grid");
	await expect(grid).toBeVisible({ timeout: 10_000 });
	await expect(grid.getByText(/最近 \d+ 小时/, { exact: false })).toBeVisible();
	await expect(grid.getByTestId("llm-activity-mobile-range")).toContainText(
		"至",
	);
	const modelLabel = grid.locator('span[title="gpt-4o-mini"]');
	await expect(modelLabel).toBeHidden();
	const mobileModelCells = grid.getByRole("button", { name: /gpt-4o-mini/ });
	expect(await mobileModelCells.count()).toBeGreaterThan(0);
	expect(await mobileModelCells.count()).toBeLessThan(50);
	const [firstCellBox, secondCellBox] = await Promise.all([
		mobileModelCells.nth(0).boundingBox(),
		mobileModelCells.nth(1).boundingBox(),
	]);
	expect(firstCellBox).not.toBeNull();
	expect(secondCellBox).not.toBeNull();
	expect(
		Math.abs(
			(firstCellBox?.x ?? 0) +
				(firstCellBox?.width ?? 0) -
				(secondCellBox?.x ?? 0),
		),
	).toBeGreaterThanOrEqual(1.5);

	await expect(grid.getByRole("list", { name: "模型图例" })).toContainText(
		"gpt-4o-mini",
	);
});

test("admin llm mobile filters keep context around the time range panel", async ({
	page,
}) => {
	await page.setViewportSize({ width: 393, height: 852 });
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/llm", { waitUntil: "domcontentloaded" });

	await expect(
		page.getByRole("button", { name: "打开 LLM 调用筛选" }),
	).toBeVisible();
	await expect(
		page.getByRole("textbox", { name: "LLM 调用模型筛选" }),
	).toHaveCount(0);
	await page.getByRole("button", { name: "打开 LLM 调用筛选" }).click();
	const filters = page.getByRole("dialog", { name: "筛选调用记录" });
	await expect(filters).toBeVisible();
	await expect(filters).toHaveClass(/right-0/);
	await expect(
		filters.getByRole("textbox", { name: "LLM 调用模型筛选" }),
	).toBeVisible();
	await filters.getByRole("button", { name: "LLM 开始时间范围" }).click();
	const drawer = filters.getByRole("region", {
		name: "LLM 开始时间范围设置",
	});
	await expect(drawer).toBeVisible();
	await expect(filters).toBeVisible();
	await expect(page.getByRole("dialog")).toHaveCount(1);
	await expect(drawer).toHaveClass(/bottom-0/);
	await expect(
		drawer.getByRole("group", { name: "LLM 开始时间后日历" }),
	).toBeVisible();
	await expect(
		drawer.getByRole("group", { name: "LLM 开始时间前日历" }),
	).toHaveCount(0);
	await drawer.getByRole("textbox", { name: "LLM 开始时间前" }).click();
	await expect(
		drawer.getByRole("group", { name: "LLM 开始时间后日历" }),
	).toHaveCount(0);
	await expect(
		drawer.getByRole("group", { name: "LLM 开始时间前日历" }),
	).toBeVisible();
	const scrollMetrics = await drawer
		.getByTestId("llm-time-range-drawer-scroll")
		.evaluate((element) => ({
			clientHeight: element.clientHeight,
			scrollHeight: element.scrollHeight,
		}));
	expect(scrollMetrics.scrollHeight).toBeLessThanOrEqual(
		scrollMetrics.clientHeight + 1,
	);
	await page.keyboard.press("Escape");
	await expect(drawer).toHaveCount(0);
	await expect(filters).toBeVisible();
	await expect(
		filters.getByRole("button", { name: "LLM 开始时间范围" }),
	).toBeFocused();
	await expect(
		filters.getByRole("textbox", { name: "LLM 调用模型筛选" }),
	).toBeVisible();
});

test("admin keeps llm calls visible during sse refresh", async ({ page }) => {
	test.slow();
	const delayedRefreshTimeoutMs = 12_000;
	await installAdminJobsMocks(page, {
		responseDelayMs: 4000,
		delayedPaths: ["/api/admin/jobs/llm/calls", "/api/admin/jobs/llm/activity"],
		emitStreamEvents: true,
	});
	await page.goto("/admin/jobs");

	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible({
		timeout: delayedRefreshTimeoutMs,
	});
	await expect(page.getByText("LLM 调度更新中...")).toBeVisible({
		timeout: delayedRefreshTimeoutMs,
	});
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible({
		timeout: delayedRefreshTimeoutMs,
	});
	await expect(page.getByText("正在加载调用记录...")).toHaveCount(0);
	await expect(page.getByTestId("llm-activity-grid")).toBeVisible();
	await expect(page.getByText("更新中", { exact: true })).toBeVisible();
});

test("admin keeps newest llm filter results after overlapping refreshes", async ({
	page,
}) => {
	test.slow();
	await installAdminJobsMocks(page, {
		delayRules: [
			{
				pathname: "/api/admin/jobs/llm/calls",
				search: "status=all",
				afterCount: 2,
				times: 2,
				delayMs: 1200,
			},
			{
				pathname: "/api/admin/jobs/llm/calls",
				search: "status=failed",
				times: 1,
				delayMs: 2200,
			},
		],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs");

	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible();
	const refreshButton = page.getByRole("button", { name: "刷新" });
	await refreshButton.click();
	await page.getByRole("combobox", { name: "LLM 调用状态筛选" }).click();
	await page.getByRole("option", { name: "状态：失败" }).click();

	await expect(page.getByText("LLM 调度更新中...")).toBeVisible();
	await expect(page.getByText("正在加载调用记录...")).toHaveCount(0);
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible();
	const staleLlmCard = page
		.getByText("ID: llm-call-2")
		.locator("xpath=ancestor::div[.//button[normalize-space()='详情']][1]");
	await expect(
		staleLlmCard.getByRole("button", { name: "详情" }),
	).toBeDisabled();
	await expect(refreshButton).toBeDisabled();

	await page.waitForTimeout(2400);
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toHaveCount(0);
	await expect(refreshButton).toBeEnabled();
});

test("admin keeps blocking loader before first realtime load completes", async ({
	page,
}) => {
	test.slow();
	await installAdminJobsMocks(page, {
		delayRules: [
			{
				pathname: "/api/admin/jobs/realtime",
				search: "status=all&task_group=realtime",
				times: 1,
				delayMs: 1200,
			},
		],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs", { waitUntil: "domcontentloaded" });

	await expect(
		page.locator('[data-list-state="initial-loading"]').first(),
	).toBeVisible();
	await expect(page.getByText(/^SSE (已连接|重连中\.\.\.)$/)).toBeVisible();
	await expect(page.getByText("任务列表更新中...")).toHaveCount(0);
	await expect(page.getByText("暂无任务")).toHaveCount(0);
	await expect(page.getByText("sync.repo_release")).toBeVisible();
});

test("admin ignores stale llm refresh errors after filter change", async ({
	page,
}) => {
	test.slow();
	await installAdminJobsMocks(page, {
		delayRules: [
			{
				pathname: "/api/admin/jobs/llm/calls",
				search: "status=all",
				afterCount: 1,
				times: 1,
				delayMs: 1200,
			},
			{
				pathname: "/api/admin/jobs/llm/calls",
				search: "status=failed",
				times: 1,
				delayMs: 750,
			},
		],
		failureRules: [
			{
				pathname: "/api/admin/jobs/llm/calls",
				search: "status=all",
				afterCount: 1,
				times: 1,
				message: "stale llm refresh failed",
			},
		],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs");

	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(
		page.getByRole("combobox", { name: "LLM 调用状态筛选" }),
	).toBeVisible();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible();
	const refreshButton = page.getByRole("button", { name: "刷新" });
	await refreshButton.click();
	await page.getByRole("combobox", { name: "LLM 调用状态筛选" }).click();
	const filteredLlmRequest = page.waitForRequest((request) => {
		const url = new URL(request.url());
		return (
			request.method() === "GET" &&
			url.pathname === "/api/admin/jobs/llm/calls" &&
			url.searchParams.get("status") === "failed"
		);
	});
	await page.getByRole("option", { name: "状态：失败" }).click();
	await filteredLlmRequest;
	await expect(refreshButton).toBeDisabled();

	await expect(page.getByText("正在加载调用记录...")).toHaveCount(0);
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	await expect(page.getByText("stale llm refresh failed")).toHaveCount(0);

	await page.waitForTimeout(1300);
	await expect(page.getByText("job.api.summarize_release_smart")).toBeVisible();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toHaveCount(0);
	await expect(refreshButton).toBeEnabled();
	await expect(page.getByText("stale llm refresh failed")).toHaveCount(0);
});

test("admin keeps realtime tasks visible while status filter refreshes", async ({
	page,
}) => {
	test.slow();
	await installAdminJobsMocks(page, {
		delayRules: [
			{
				pathname: "/api/admin/jobs/realtime",
				search: "status=running",
				times: 1,
				delayMs: 600,
			},
		],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs");

	await expect(page.getByText("sync.repo_release")).toBeVisible();
	await expect(page.getByText("sync.access_refresh")).toBeVisible();
	await page.getByRole("combobox", { name: "实时异步任务状态筛选" }).click();
	await page.getByRole("option", { name: "状态：运行中" }).click();

	await expect(page.getByText("sync.repo_release")).toBeVisible();
	await expect(page.getByText("sync.access_refresh")).toHaveCount(0);
	await page.waitForTimeout(700);
	await expect(page.getByText("sync.repo_release")).toBeVisible();
});

test("admin task drawer opens related LLM calls for brief tasks", async ({
	page,
}) => {
	await installAdminJobsMocks(page, { emitStreamEvents: false });
	await page.goto("/admin/jobs/tasks/task-failed-1");
	const taskSheet = page.getByRole("dialog", { name: "任务详情" });
	await expect(taskSheet).toBeVisible();
	await expect(
		taskSheet.getByRole("button", { name: "查看 LLM 详情" }),
	).toBeVisible();
	await taskSheet.getByRole("button", { name: "查看 LLM 详情" }).click();
	await expect(page).toHaveURL(
		/\/admin\/jobs\/tasks\/task-failed-1\/llm\/llm-call-3/,
	);
	await expect(page.getByText("来源：")).toBeVisible();
	await page.getByRole("button", { name: "返回任务详情" }).click();
	await expect(page).toHaveURL(/\/admin\/jobs\/tasks\/task-failed-1/);
});

test("admin refresh keeps scheduled runs visible", async ({ page }) => {
	test.slow();
	await installAdminJobsMocks(page, {
		responseDelayMs: 1200,
		delayedPaths: ["/api/admin/jobs/realtime"],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs");

	await page.getByRole("tab", { name: "计划任务" }).click();
	await expect(page.getByText("定时日报").first()).toBeVisible();
	const refreshButton = page.getByRole("button", { name: "刷新" });
	await refreshButton.click();

	await expect(refreshButton).toBeDisabled();
	await expect(page.getByText("定时日报").first()).toBeVisible();
	await expect(page.getByText("运行记录更新中...")).toBeVisible();
	await expect(page.getByText("正在加载运行记录...")).toHaveCount(0);
	await expect(refreshButton).toBeEnabled();
	await expect(page.getByText("运行记录更新中...")).toHaveCount(0);
});

test("admin refresh keeps existing jobs and llm calls visible", async ({
	page,
}) => {
	test.slow();
	await installAdminJobsMocks(page, {
		responseDelayMs: 1200,
		delayedPaths: ["/api/admin/jobs/realtime", "/api/admin/jobs/llm/calls"],
		emitStreamEvents: false,
	});
	await page.goto("/admin/jobs");

	await expect(page.getByText("sync.repo_release")).toBeVisible();
	const refreshButton = page.getByRole("button", { name: "刷新" });
	await refreshButton.click();

	await expect(refreshButton).toBeDisabled();
	await expect(page.getByText("sync.repo_release")).toBeVisible();
	await expect(page.getByText("正在加载任务...")).toHaveCount(0);

	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(
		page.getByText("api.summarize_releases_smart_batch"),
	).toBeVisible();
	await expect(page.getByText("正在加载调用记录...")).toHaveCount(0);

	await expect(refreshButton).toBeEnabled();
	await expect(page.getByText("任务列表更新中...")).toHaveCount(0);
	await expect(page.getByText("LLM 调度更新中...")).toHaveCount(0);
});

test("admin can update llm runtime settings from settings dialog", async ({
	page,
}) => {
	await installAdminJobsMocks(page);
	await page.goto("/admin/jobs");
	await page.getByRole("tab", { name: "LLM调度" }).click();

	await page.getByRole("button", { name: "配置 LLM 运行参数" }).click();
	const dialog = page.getByRole("dialog", { name: "配置 LLM 运行参数" });
	await expect(dialog).toBeVisible();
	const concurrencyInput = dialog.getByLabel("最大并发数");
	const modelInput = dialog.getByLabel("LLM 输入长度上限（tokens）");
	const firstModelInput = dialog.getByPlaceholder("例如 gpt-4o-mini").first();
	await expect(concurrencyInput).toHaveValue("2");
	await expect(modelInput).toHaveValue("");
	await expect(firstModelInput).toHaveValue("gpt-4o-mini");
	await concurrencyInput.fill("0");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog.getByText("并发上限必须是大于 0 的整数。")).toBeVisible();
	await concurrencyInput.fill("5");
	await dialog.getByRole("button", { name: "新增模型" }).click();
	const modelInputs = dialog.getByPlaceholder("例如 gpt-4o-mini");
	await firstModelInput.fill("gpt-4.1-mini");
	await modelInputs.nth(1).fill("gpt-4o-mini");
	await dialog.getByRole("button", { name: "删除模型 3" }).click();
	await modelInput.fill("65536");
	await dialog.getByRole("button", { name: "保存设置" }).click();
	await expect(dialog).toHaveCount(0);
	await expect(
		page.getByText("并发上限 5 · 可用 4 · 输入 65,536 tokens"),
	).toBeVisible();
	await expect(page.getByText("当前优先模型：")).toBeVisible();
	await page.getByRole("button", { name: "显示模型状态卡片" }).click();
	await expect(page.getByText("1. gpt-4.1-mini")).toBeVisible();
});

test("admin refreshes llm scheduler via shared sse stream", async ({
	page,
}) => {
	await installAdminJobsMocks(page, {
		emitLlmSchedulerEvents: true,
		delayRules: [
			{
				pathname: "/api/admin/jobs/llm/status",
				afterCount: 1,
				times: 1,
				delayMs: 1200,
			},
		],
	});

	await page.goto("/admin/jobs");
	await page.getByRole("tab", { name: "LLM调度" }).click();
	await expect(
		page.getByText("并发上限 5 · 可用 4 · 输入 1,047,576 tokens"),
	).toBeVisible();
});

test("admin jobs keeps header utilities inline on tablet widths", async ({
	page,
}) => {
	await installAdminJobsMocks(page, {
		currentUserLogin: LONG_ADMIN_LOGIN,
	});

	for (const viewport of [
		{ width: 640, height: 960 },
		{ width: 757, height: 827 },
		{ width: 853, height: 1280 },
		{ width: 1023, height: 1280 },
	]) {
		await test.step(`${viewport.width}x${viewport.height}`, async () => {
			await page.setViewportSize(viewport);

			await page.goto("/admin/jobs");
			await expect(
				page.getByRole("navigation", { name: "管理员导航" }),
			).toBeVisible();
			await expect(
				page.getByRole("link", { name: "返回前台首页" }),
			).toBeVisible();

			const layout = await page.evaluate(() => {
				const mainRowElement = document.querySelector(
					"[data-admin-header-main-row]",
				);
				const navBlockElement = document.querySelector(
					"[data-admin-nav-block]",
				);
				const actionClusterElement = document.querySelector(
					"[data-admin-primary-actions]",
				);
				const loginLabelElement = document.querySelector(
					"[data-admin-login-label]",
				);
				if (
					!(mainRowElement instanceof HTMLElement) ||
					!(navBlockElement instanceof HTMLElement) ||
					!(actionClusterElement instanceof HTMLElement) ||
					!(loginLabelElement instanceof HTMLElement)
				) {
					throw new Error("Expected admin header layout anchors");
				}

				const mainRect = mainRowElement.getBoundingClientRect();
				const navRect = navBlockElement.getBoundingClientRect();
				const actionRect = actionClusterElement.getBoundingClientRect();
				const loginRect = loginLabelElement.getBoundingClientRect();
				return {
					rowOverflow: mainRowElement.scrollWidth - mainRowElement.clientWidth,
					actionTopDelta: actionRect.top - mainRect.top,
					actionVsNavTopDelta: actionRect.top - navRect.top,
					actionRight: actionRect.right,
					rowRightGap: mainRect.right - actionRect.right,
					loginRight: loginRect.right,
					rowRight: mainRect.right,
				};
			});

			expect(layout.rowOverflow).toBeLessThanOrEqual(1);
			expect(layout.actionTopDelta).toBeLessThanOrEqual(12);
			expect(layout.actionVsNavTopDelta).toBeLessThanOrEqual(12);
			expect(layout.actionRight).toBeLessThanOrEqual(layout.rowRight + 1);
			expect(layout.rowRightGap).toBeLessThanOrEqual(12);
			expect(layout.loginRight).toBeLessThanOrEqual(layout.rowRight + 1);
		});
	}
});

test("skipped subscription workflow renders skipped semantics", async ({
	page,
}) => {
	await installAdminJobsMocks(page);
	await page.goto("/admin/jobs/subscriptions");

	const skippedWorkflowCard = page
		.locator('[data-testid="subscription-run-card"]')
		.filter({
			has: page.locator('[data-task-id="task-subscriptions-skipped"]'),
		});
	await expect(skippedWorkflowCard).toBeVisible();
	await expect(skippedWorkflowCard.getByText("已跳过")).toBeVisible();
	await expect(skippedWorkflowCard.getByText("旧 SQLite 期")).toHaveCount(0);

	await page.goto("/admin/jobs/subscriptions/task-subscriptions-skipped");

	await expect(
		page.getByRole("heading", { name: "订阅同步工作流详情" }),
	).toBeVisible();
	await expect(
		page.locator("[data-slot='badge']").getByText("已跳过"),
	).toHaveCount(5);
	await expect(page.getByText("业务结果")).toBeVisible();
	await expect(
		page.getByText("上一轮订阅同步仍在执行，本轮仅记录跳过结果。"),
	).toBeVisible();
	await expect(
		page.locator("#subscription-stage-repo").getByText("上一轮仍在执行", {
			exact: true,
		}),
	).toBeVisible();
	// The queue view above the tabs renders "最老等待" too; this assertion is
	// about the workflow's own stage badges, so scope it to them.
	await expect(
		page.locator("[data-slot='badge']").getByText("等待"),
	).toHaveCount(0);
	await expect(
		page.locator("[data-slot='badge']").getByText("成功"),
	).toHaveCount(0);
});

test.describe("localized admin diagnostics timestamps", () => {
	test.use({ timezoneId: "Asia/Shanghai" });

	test("task detail recent events render in the browser timezone", async ({
		page,
	}) => {
		await installAdminJobsMocks(page);
		await page.goto("/admin/jobs/subscriptions/task-subscriptions-1");

		await expect(
			page.getByRole("heading", { name: "订阅同步工作流详情" }),
		).toBeVisible();
		await expect(page.getByText("最近关键事件", { exact: true })).toBeVisible();
		await expect(page.getByText("02/26, 22:31:40")).toBeVisible();
		await expect(
			page.getByText(
				"release sync candidate failed for octo/private-repo with user #4h6p9s3t5z8e2x4c",
			),
		).toBeVisible();
	});
});
