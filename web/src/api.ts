import { appendDemoRuntimeRequestMarker } from "@/demo/requestMarker";
import { isDemoMode } from "@/demo/runtime";
import type { RepoVisual } from "@/lib/repoVisual";
import type { ReleaseReading } from "@/releaseReading";
import { openAppEventSource } from "@/demo/eventSource";

export class ApiError extends Error {
	public status: number;
	public code: string;
	public payload?: unknown;
	constructor(
		status: number,
		message: string,
		code = "unknown_error",
		payload?: unknown,
	) {
		super(message);
		this.status = status;
		this.code = code;
		this.payload = payload;
	}
}
async function parseJson(res: Response) {
	const text = await res.text();
	if (!text) return null;
	try {
		return JSON.parse(text) as unknown;
	} catch {
		return text;
	}
}
function toApiError(res: Response, body: unknown) {
	if (typeof body === "object" && body && "error" in body) {
		const payload = body as {
			error?: { code?: string; message?: string };
		};
		return new ApiError(
			res.status,
			String(payload.error?.message ?? res.statusText),
			String(payload.error?.code ?? "unknown_error"),
			body,
		);
	}
	if (typeof body === "string" && body.trim()) {
		return new ApiError(res.status, body.trim(), "unknown_error", body);
	}
	const statusText = res.statusText.trim();
	return new ApiError(
		res.status,
		statusText && statusText.toLowerCase() !== "unknown"
			? statusText
			: `Request failed (HTTP ${res.status})`,
		"unknown_error",
		body,
	);
}

function resolveApiRequestPath(path: string) {
	return isDemoMode() ? appendDemoRuntimeRequestMarker(path) : path;
}

export async function apiGet<T>(path: string, init?: RequestInit): Promise<T> {
	const res = await fetch(resolveApiRequestPath(path), {
		...init,
		credentials: "include",
	});
	if (!res.ok) {
		const body = await parseJson(res);
		throw toApiError(res, body);
	}
	return (await res.json()) as T;
}
export async function apiHead(path: string): Promise<number> {
	const res = await fetch(resolveApiRequestPath(path), {
		method: "HEAD",
		credentials: "include",
	});
	if (!res.ok && res.status !== 202 && res.status !== 204) {
		throw toApiError(res, await parseJson(res));
	}
	return res.status;
}
export async function apiPost<T>(path: string): Promise<T> {
	return apiPostJson<T>(path);
}
export async function apiPostJson<T>(
	path: string,
	body?: unknown,
	init?: RequestInit,
): Promise<T> {
	const headers = new Headers(init?.headers);
	headers.set("content-type", "application/json");
	const res = await fetch(resolveApiRequestPath(path), {
		...init,
		method: "POST",
		credentials: "include",
		headers,
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	return (await res.json()) as T;
}
type TaskSseTerminalEvent = {
	task_id: string;
	status: string;
	error?: string;
};

function parseSseEventBlock(block: string) {
	let eventType = "message";
	const dataLines: string[] = [];
	for (const rawLine of block.split(/\r?\n/)) {
		const line = rawLine.trimEnd();
		if (!line || line.startsWith(":")) continue;
		if (line.startsWith("event:")) {
			eventType = line.slice("event:".length).trim();
			continue;
		}
		if (line.startsWith("data:")) {
			dataLines.push(line.slice("data:".length).trimStart());
		}
	}
	return {
		eventType,
		data: dataLines.join("\n"),
	};
}

export async function apiPostTaskSse(
	path: string,
	body?: unknown,
	init?: RequestInit,
): Promise<TaskSseTerminalEvent> {
	const headers = new Headers(init?.headers);
	headers.set("content-type", "application/json");
	const res = await fetch(resolveApiRequestPath(path), {
		...init,
		method: "POST",
		credentials: "include",
		headers,
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	if (!res.body) {
		throw new ApiError(500, "任务流响应为空", "task_stream_missing");
	}

	const reader = res.body.getReader();
	const decoder = new TextDecoder();
	let buffer = "";

	const consumeBlocks = () => {
		const parts = buffer.split(/\r?\n\r?\n/);
		buffer = parts.pop() ?? "";
		return parts;
	};

	try {
		while (true) {
			const { value, done } = await reader.read();
			buffer += decoder.decode(value ?? new Uint8Array(), { stream: !done });

			for (const block of consumeBlocks()) {
				const event = parseSseEventBlock(block);
				if (
					(event.eventType !== "task.completed" &&
						event.eventType !== "task.canceled" &&
						event.eventType !== "task.recovered_failed") ||
					!event.data
				)
					continue;
				const payload = JSON.parse(event.data) as TaskSseTerminalEvent;
				if (payload.status === "succeeded") return payload;
				throw new ApiError(
					500,
					payload.error ??
						(payload.status === "canceled" ? "同步任务已取消" : "同步任务失败"),
					"task_stream_failed",
				);
			}

			if (done) break;
		}
	} finally {
		reader.releaseLock();
	}

	throw new ApiError(
		500,
		"同步任务未返回完成事件，请稍后重试。",
		"task_stream_incomplete",
	);
}
export async function apiPutJson<T>(path: string, body?: unknown): Promise<T> {
	const res = await fetch(resolveApiRequestPath(path), {
		method: "PUT",
		credentials: "include",
		headers: { "content-type": "application/json" },
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	return (await res.json()) as T;
}
export async function apiPatchJson<T>(
	path: string,
	body?: unknown,
): Promise<T> {
	const res = await fetch(resolveApiRequestPath(path), {
		method: "PATCH",
		credentials: "include",
		headers: { "content-type": "application/json" },
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	return (await res.json()) as T;
}
export async function apiDeleteJson<T>(
	path: string,
	body?: unknown,
): Promise<T> {
	const res = await fetch(resolveApiRequestPath(path), {
		method: "DELETE",
		credentials: "include",
		headers:
			body === undefined ? undefined : { "content-type": "application/json" },
		body: body === undefined ? undefined : JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	return (await res.json()) as T;
}
export type LocalUserId = string;
export type MeResponse = {
	user: {
		id: LocalUserId;
		github_user_id: number;
		login: string;
		name: string | null;
		avatar_url: string | null;
		email: string | null;
		is_admin: boolean;
		account_status?: "enabled" | "paused" | "disabled";
		paused_at?: string | null;
	};
	access_sync?: {
		task_id: string | null;
		task_type: string | null;
		event_path: string | null;
		reason: "first_visit" | "inactive_over_1h" | "reused_inflight" | "none";
	};
	dashboard: {
		daily_boundary_local: string;
		daily_boundary_time_zone: string | null;
		daily_boundary_utc_offset_minutes: number;
		include_own_releases: boolean;
	};
};

export type SearchLane = "original" | "translated" | "smart";
export type SearchIndexStatus = "building" | "ready" | "paused_low_disk";
export type SearchResultType =
	| "release"
	| "announcement"
	| "brief"
	| "notification"
	| "repository";

export type SearchResult = {
	id: string;
	resource_type?: SearchResultType;
	type?: SearchResultType;
	title: string;
	snippet?: string | null;
	excerpt?: string | null;
	repo_full_name?: string | null;
	repository?: {
		owner: string;
		name: string;
		full_name: string;
	} | null;
	source_time?: string | null;
	updated_at?: string | null;
	unread: boolean | null;
	is_following?: boolean | null;
	matched_lane?: SearchLane | null;
	matched_lanes?: SearchLane[];
	target_path?: string;
	target_url?: string | null;
	target?: { href?: string | null; lane?: SearchLane | null };
};

export type SearchResponse = {
	query?: string;
	items: SearchResult[];
	remaining?: number;
	remaining_requests?: number;
	reset_at: string | null;
	index_status?: SearchIndexStatus;
};

export async function apiSearch(
	query: string,
	signal?: AbortSignal,
): Promise<SearchResponse> {
	const params = new URLSearchParams({ q: query });
	return apiGet<SearchResponse>(`/api/search?${params.toString()}`, {
		cache: "no-store",
		signal,
	});
}
export type AccountResumeResponse = {
	status: "enabled";
	access_sync: {
		task_id: string | null;
		task_type: string | null;
		event_path: string | null;
		reason: "account_resumed" | "reused_inflight" | "none";
	};
	sync_enqueue_error: "access_sync_enqueue_failed" | null;
};
export function apiResumeAccount() {
	return apiPost<AccountResumeResponse>("/api/me/resume");
}
export type PersonalRepoItem = {
	repo_id: number;
	full_name: string;
	owner_login: string;
	name: string;
	html_url: string;
	updated_at: string;
	release_count: number;
	repo_visual: RepoVisual | null;
};
export type PersonalReposResponse = {
	owner_login: string;
	total_count: number;
	repos: PersonalRepoItem[];
};
export type FollowingRepoItem = {
	repo_id: number | null;
	full_name: string;
	owner_login: string;
	name: string;
	html_url: string;
	description: string | null;
	is_private: boolean | null;
	first_source: string;
	first_associated_at: string;
	last_seen_at: string;
	is_following: boolean;
	follow_state_source: string;
	repo_visual: RepoVisual | null;
	sources: {
		personal_owned: boolean;
		github_star: boolean;
		manual_feed: boolean;
	};
};
export type FollowingReposResponse = {
	following_count: number;
	associated_count: number;
	items: FollowingRepoItem[];
	associated_items: FollowingRepoItem[];
};
export type DashboardUpdateList = {
	changed: boolean;
	new_count: number;
	latest_keys: string[];
};
export type DashboardUpdatesResponse = {
	token: string;
	generated_at: string;
	lists: {
		feed?: DashboardUpdateList;
		briefs?: DashboardUpdateList;
		notifications?: DashboardUpdateList;
	};
};
export type AdminUserProfileResponse = {
	user_id: LocalUserId;
	daily_brief_schedule_local_time: string;
	daily_brief_time_zone: string;
	include_own_releases: boolean;
	last_active_at: string | null;
};
export type MeProfileResponse = {
	user_id: LocalUserId;
	daily_brief_schedule_local_time: string;
	daily_brief_time_zone: string;
	include_own_releases: boolean;
	last_active_at: string | null;
};
export type WebhookPushRepoStatusValue =
	| "registered"
	| "missing"
	| "waiting_registration"
	| "registering"
	| "processing"
	| "delete_pending"
	| "permission_paused"
	| "archived"
	| "pat_scope_excluded"
	| "out_of_scope"
	| "not_configured"
	| "error"
	| "conflict";
export type WebhookPushRepoStatus = {
	repo_id: number;
	owner_login: string;
	repo_name: string;
	repo_full_name: string;
	is_private: boolean | null;
	hook_id: number | null;
	status: WebhookPushRepoStatusValue;
	error_kind: string | null;
	error_message: string | null;
	permission_paused: boolean;
	last_checked_at: string | null;
	last_registered_at: string | null;
};
export type WebhookPushDesiredState = "enabled" | "paused" | "deleted";
export type WebhookPushOperation = {
	task_id: string;
	status: string;
	operation: string;
	available_at: string | null;
};
export type WebhookPushOwnerGroup = {
	owner_login: string;
	repo_count: number;
	pending_count: number;
	repos: WebhookPushRepoStatus[];
};
export type WebhookPushSettingsResponse = {
	desired_state: WebhookPushDesiredState;
	enabled: boolean;
	include_own_releases: boolean;
	callback_ready: boolean;
	pat: {
		configured: boolean;
		valid: boolean;
		owner_login: string | null;
	};
	summary: {
		total: number;
		registered: number;
		missing: number;
		permission_paused: number;
		errors: number;
		removable: number;
		pending: number;
	};
	schedule: {
		audit_interval_days: number;
		last_started_at: string | null;
		next_started_at: string | null;
	};
	operation: WebhookPushOperation | null;
	last_operation_failure: {
		task_id: string;
		operation: string;
		error_message: string;
		failed_at: string;
		retry_count: number;
	} | null;
	last_completed_check_at: string | null;
	owner_groups: WebhookPushOwnerGroup[];
};
export type WebhookPushTaskResponse = {
	task_id: string;
	status: string;
	reused: boolean;
	operation: string;
};
export type WebhookPushPatchResponse = {
	desired_state: WebhookPushDesiredState;
	enabled: boolean;
	task_id: string;
	status: string;
	operation: string;
};
export type AdminWebhookPushRuntimeConfigResponse = {
	audit_interval_days: number;
	last_started_at: string | null;
	next_started_at: string | null;
};
export type SyncAutoFetchTaskItem = {
	id: string;
	task_type: string;
	label?: string | null;
	task_group: string;
	legacy: boolean;
	status: string;
	source: string;
	skipped?: boolean;
	duration_ms: number | null;
	created_at: string;
	started_at: string | null;
	finished_at: string | null;
};
export type AdminSyncRuntimeConfigResponse = {
	sync_auto_fetch_interval_minutes: number;
	sync_auto_fetch_effective_at?: string | null;
	star_sync_delta_interval_minutes?: number;
	star_sync_full_sweep_interval_minutes?: number;
	star_sync?: {
		last_delta_completed_at: string | null;
		last_full_sweep_completed_at: string | null;
		active_epochs: Array<{
			github_connection_id: string;
			processed_pages: number;
			processed_items: number;
			total_count_at_start: number | null;
			completion_percent: number | null;
			next_slice_not_before: string | null;
		}>;
	};
	retry_recent_failures_interval_minutes: number;
	repo_release_worker_concurrency: number;
	repo_refresh_system_budget_per_window: number;
	dashboard_release_freshness_profile?: "latest" | "balanced" | "capacity";
	daily_brief_schedule_local_time: string;
	recent_sync_tasks: SyncAutoFetchTaskItem[];
};
export type AdminRepoGovernanceGridCell = {
	repo_id: number;
	age_bucket: string;
	band_label: string;
	urgency_score: number;
	system_attempt_status: string | null;
};
export type AdminRepoGovernanceOverviewResponse = {
	summary: {
		dedup_repo_count: number;
		pressure_windows: number;
		last_full_cycle_completed_at: string | null;
	};
	cycle: {
		active_cycle_id: string | null;
		active_cycle_started_at: string | null;
		active_cycle_repo_count: number;
		active_cycle_completed_count: number;
		active_cycle_window_minutes?: number | null;
		active_cycle_window_budget?: number | null;
		active_cycle_last_selection_window_index?: number | null;
	};
	settings: AdminSyncRuntimeConfigResponse;
	grid_cells: AdminRepoGovernanceGridCell[];
};
export type AdminRepoGovernanceListItem = {
	repo_id: number;
	repo_full_name: string;
	watcher_user_count: number;
	watcher_repo_total_sum: number;
	cached_stargazer_count: number | null;
	priority_rank: number;
	target_window: number;
	target_interval_minutes: number;
	urgency_score: number;
	urgency_bucket: string;
	system_last_selected_at: string | null;
	system_last_success_at: string | null;
	system_last_attempt_at: string | null;
	system_last_attempt_status: string | null;
	system_last_attempt_error: string | null;
	actual_last_success_at: string | null;
	actual_last_success_source: string | null;
};
export type AdminRepoGovernanceListResponse = {
	items: AdminRepoGovernanceListItem[];
	page: number;
	page_size: number;
	total: number;
	target_window_options: {
		target_window: number;
		repo_count: number;
	}[];
};
export type AdminPublicReleaseRepoItem = {
	id: string;
	repo_id: number | null;
	full_name: string;
	first_registered_at: string;
	last_requested_at: string;
	last_list_requested_at: string | null;
	last_detail_requested_at: string | null;
	api_list_requests: number;
	api_detail_requests: number;
	page_list_requests: number;
	page_detail_requests: number;
	last_sync_status: "pending" | "ready" | "failed" | "inaccessible";
	last_sync_error: string | null;
	release_count: number;
	translated_ready_count: number;
	translated_missing_count: number;
	polished_ready_count: number;
	polished_missing_count: number;
	created_at: string;
	updated_at: string;
};
export type AdminPublicReleaseCacheCleanup = {
	repo_id: number | null;
	full_name: string;
	deleted_release_count: number;
	deleted_ai_cache_count: number;
	skipped_reason: string | null;
};
export type RepoPublicReleasePublicationStatusResponse = {
	repo_full_name: string;
	public_path: string;
	visibility: "github_public" | "private" | "unknown";
	publication_state:
		| "github_public"
		| "private_owner_published"
		| "private_owner_unpublished"
		| "not_publishable";
	can_publish: boolean;
	can_unpublish: boolean;
	last_sync_status: "pending" | "ready" | "failed" | "inaccessible" | null;
	published_at: string | null;
	reason: string | null;
	cache_cleanup?: AdminPublicReleaseCacheCleanup | null;
};

export async function apiGetFollowingRepos() {
	return apiGet<FollowingReposResponse>("/api/repos/following");
}

export async function apiFollowRepo(scope: { owner: string; repo: string }) {
	return apiPutJson<FollowingRepoItem>(
		`/api/repos/${encodeURIComponent(scope.owner)}/${encodeURIComponent(scope.repo)}/following`,
	);
}

export async function apiUnfollowRepo(scope: { owner: string; repo: string }) {
	return apiDeleteJson<FollowingRepoItem>(
		`/api/repos/${encodeURIComponent(scope.owner)}/${encodeURIComponent(scope.repo)}/following`,
	);
}
export type AdminPublicReleaseReposResponse = {
	items: AdminPublicReleaseRepoItem[];
	page: number;
	page_size: number;
	total: number;
	cache_cleanup?: AdminPublicReleaseCacheCleanup | null;
};
export type AdminSyncRuntimeConfigUpdateRequest = {
	sync_auto_fetch_interval_minutes?: number;
	star_sync_delta_interval_minutes?: number;
	star_sync_full_sweep_interval_minutes?: number;
	retry_recent_failures_interval_minutes?: number;
	repo_release_worker_concurrency?: number;
	repo_refresh_system_budget_per_window?: number;
	dashboard_release_freshness_profile?: "latest" | "balanced" | "capacity";
	daily_brief_schedule_local_time?: string;
};
export type DailyBriefProfilePatchRequest = {
	daily_brief_time_zone: string;
	include_own_releases?: boolean;
};
export type LinuxDoConnectionResponse = {
	linuxdo_user_id: number;
	username: string;
	name: string | null;
	avatar_url: string | null;
	trust_level: number;
	active: boolean;
	silenced: boolean;
	linked_at: string;
	updated_at: string;
};
export type MeLinuxDoResponse = {
	available: boolean;
	connection: LinuxDoConnectionResponse | null;
};
export type GitHubConnectionResponse = {
	id: string;
	github_user_id: number;
	login: string;
	name: string | null;
	avatar_url: string | null;
	email: string | null;
	scopes: string;
	linked_at: string;
	updated_at: string;
};
export type MeGitHubConnectionsResponse = {
	items: GitHubConnectionResponse[];
};
export type PasskeySummary = {
	id: string;
	label: string;
	created_at: string;
	last_used_at: string | null;
};
export type MePasskeysResponse = {
	items: PasskeySummary[];
};
export type ApiKeySummary = {
	id: string;
	name: string;
	api_key: string;
	masked_key: string;
	created_at: string;
	last_used_at: string | null;
};
export type MeApiKeysResponse = {
	items: ApiKeySummary[];
};
export type CreateApiKeyRequest = {
	name?: string;
};
export type CreateApiKeyResponse = {
	item: ApiKeySummary;
	api_key: string;
};
export type PasskeyCredentialDescriptorJSON = {
	id: string;
	type: PublicKeyCredentialType;
	transports?: AuthenticatorTransport[];
};
export type PasskeyCreationOptionsJSON = {
	publicKey: {
		rp: PublicKeyCredentialRpEntity;
		user: {
			id: string;
			name: string;
			displayName: string;
		};
		challenge: string;
		pubKeyCredParams: PublicKeyCredentialParameters[];
		timeout?: number;
		excludeCredentials?: PasskeyCredentialDescriptorJSON[];
		authenticatorSelection?: AuthenticatorSelectionCriteria & {
			residentKey?: ResidentKeyRequirement;
		};
		attestation?: AttestationConveyancePreference;
		extensions?: Record<string, unknown>;
	};
};
export type PasskeyRequestOptionsJSON = {
	publicKey: {
		challenge: string;
		timeout?: number;
		rpId: string;
		allowCredentials: PasskeyCredentialDescriptorJSON[];
		userVerification: UserVerificationRequirement;
		hints?: string[];
		extensions?: Record<string, unknown>;
	};
	mediation?: "conditional";
};
export type PasskeyRegisterVerifyResponse = {
	status: "registered" | "pending_github_bind";
	next_path: string | null;
};
export type PasskeyAuthenticateVerifyResponse = {
	status: "authenticated";
	next_path: string;
};
export type AuthBindContextResponse = {
	linuxdo_available: boolean;
	pending_linuxdo: {
		linuxdo_user_id: number;
		username: string;
		name: string | null;
		avatar_url: string;
		trust_level: number;
		active: boolean;
		silenced: boolean;
	} | null;
	pending_passkey: {
		label: string;
		created_at: string;
	} | null;
};
export type ReactionTokenOwnerSummary = {
	github_connection_id: string;
	github_user_id: number;
	login: string;
};
export type ReactionTokenStatusResponse = {
	configured: boolean;
	masked_token: string | null;
	check: {
		state: "idle" | "valid" | "invalid" | "error";
		message: string | null;
		checked_at: string | null;
	};
	owner: ReactionTokenOwnerSummary | null;
};
export type ReactionTokenCheckResponse = {
	state: "valid" | "invalid";
	message: string;
	owner: ReactionTokenOwnerSummary | null;
};
export type AdminJobsOverviewResponse = {
	queued: number;
	running: number;
	failed_24h: number;
	succeeded_24h: number;
	enabled_scheduled_slots: number;
	total_scheduled_slots: number;
};
export type AdminDashboardBusinessCounts = {
	ok: number;
	partial: number;
	failed: number;
	disabled: number;
};
export type AdminDashboardTaskStatusItem = {
	task_type: string;
	task_group: string;
	task_group_label: string;
	label: string;
	queued: number;
	running: number;
	succeeded: number;
	failed: number;
	canceled: number;
	business_counts: AdminDashboardBusinessCounts;
	total: number;
	success_rate: number;
	business_success_rate: number;
};
export type AdminDashboardTaskShareItem = {
	task_type: string;
	task_group: string;
	task_group_label: string;
	label: string;
	total: number;
	share_ratio: number;
	success_rate: number;
	business_counts: AdminDashboardBusinessCounts;
	business_success_rate: number;
};
export type AdminDashboardTrendPoint = {
	date: string;
	label: string;
	total_users: number;
	active_users: number;
	translations_total: number;
	translations_failed: number;
	translations_partial: number;
	translations_business_failed: number;
	sync_total: number;
	sync_failed: number;
	sync_partial: number;
	sync_business_failed: number;
	briefs_total: number;
	briefs_failed: number;
	briefs_partial: number;
	briefs_business_failed: number;
	operations_total: number;
	operations_failed: number;
	operations_partial: number;
	operations_business_failed: number;
};
export type AdminDashboardWindowValue = "7d" | "30d";
export type AdminDashboardLlmHealthBucket = {
	label: string;
	count: number;
};
export type AdminDashboardResponse = {
	generated_at: string;
	time_zone: string;
	summary: {
		total_users: number;
		active_users_today: number;
		ongoing_tasks_total: number;
		queued_tasks: number;
		running_tasks: number;
		ongoing_by_task: {
			translations: number;
			sync: number;
			briefs: number;
			operations: number;
		};
	};
	today_live: {
		date: string;
		total_users: number;
		active_users: number;
		ongoing_tasks_total: number;
		queued_tasks: number;
		running_tasks: number;
	};
	status_breakdown: {
		queued_total: number;
		running_total: number;
		succeeded_total: number;
		failed_total: number;
		canceled_total: number;
		business_counts: AdminDashboardBusinessCounts;
		total: number;
		items: AdminDashboardTaskStatusItem[];
	};
	task_share: AdminDashboardTaskShareItem[];
	trend_points: AdminDashboardTrendPoint[];
	llm_health: {
		calls_24h: number;
		failed_24h: number;
		last_failure_at: string | null;
		top_failure_reasons: AdminDashboardLlmHealthBucket[];
		top_failure_sources: AdminDashboardLlmHealthBucket[];
	};
	window_meta: {
		selected_window: AdminDashboardWindowValue;
		available_windows: AdminDashboardWindowValue[];
		window_start: string;
		window_end: string;
		point_count: number;
	};
};
export type AdminRealtimeTaskItem = {
	id: string;
	task_type: string;
	label?: string | null;
	task_group: string | null;
	legacy: boolean;
	status: string;
	source: string;
	skipped?: boolean;
	requested_by: LocalUserId | null;
	parent_task_id: string | null;
	cancel_requested: boolean;
	error_message: string | null;
	result_json?: string | null;
	created_at: string;
	started_at: string | null;
	finished_at: string | null;
	updated_at: string;
	diagnostics?: AdminTaskDiagnostics | null;
};
export type AdminRealtimeTasksResponse = {
	items: AdminRealtimeTaskItem[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminSubscriptionRunStatus =
	| "queued"
	| "running"
	| "succeeded"
	| "partial"
	| "skipped"
	| "failed";
export type AdminSubscriptionRunTaskItem = {
	id: string;
	task_type: string;
	label?: string | null;
	status: string;
	user_id: string | null;
	created_at: string;
	finished_at: string | null;
	error_message: string | null;
	repositories?: number;
	releases?: number;
	notifications?: number;
};
export type AdminSubscriptionRunReleaseStats = {
	tasks: number;
	succeeded: number;
	failed: number;
	running: number;
	repositories: number;
	releases: number;
	failed_repositories: number;
	degraded_tasks: number;
};
export type AdminSubscriptionRunNotificationStats = {
	tasks: number;
	succeeded: number;
	failed: number;
	running: number;
	notifications: number;
};
export type AdminSubscriptionRunItem = {
	schedule_key: string;
	created_at: string;
	finished_at: string | null;
	status: AdminSubscriptionRunStatus;
	users: number;
	releases: AdminSubscriptionRunReleaseStats;
	notifications: AdminSubscriptionRunNotificationStats;
	tasks: AdminSubscriptionRunTaskItem[];
};
export type AdminSubscriptionRunsResponse = {
	items: AdminSubscriptionRunItem[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminTaskEventItem = {
	id: string;
	event_type: string;
	payload_json: string;
	created_at: string;
};
export type AdminTaskEventMeta = {
	returned: number;
	total: number;
	limit: number;
	truncated: boolean;
};
export type AdminBusinessOutcome = {
	code: "ok" | "partial" | "failed" | "disabled" | "unknown";
	label: string;
	message: string;
};
export type AdminTranslateReleaseBatchDiagnostics = {
	target_user_id: LocalUserId | null;
	release_total: number;
	summary: {
		total: number;
		ready: number;
		missing: number;
		disabled: number;
		error: number;
	};
	progress: {
		processed: number;
		last_stage: string | null;
	};
	items: Array<{
		release_id: string;
		item_status: string;
		item_error: string | null;
		last_event_at: string;
	}>;
};
export type AdminBriefDailySlotDiagnostics = {
	hour_utc: number | null;
	summary: {
		total_users: number;
		progressed_users: number;
		succeeded_users: number;
		failed_users: number;
		canceled: boolean;
	};
	users: Array<{
		user_id: LocalUserId;
		key_date: string | null;
		state: "succeeded" | "failed" | "running";
		error: string | null;
		local_boundary: string | null;
		scheduled_local_time?: string | null;
		time_zone: string | null;
		window_start_utc: string | null;
		window_end_utc: string | null;
		last_event_at: string;
	}>;
};
export type AdminBriefGenerateDiagnostics = {
	target_user_id: LocalUserId | null;
	content_length: number | null;
	key_date: string | null;
	brief_id: string | null;
	date: string | null;
	scheduled_local_time?: string | null;
	window_start_utc: string | null;
	window_end_utc: string | null;
	effective_time_zone: string | null;
	effective_local_boundary: string | null;
	release_count: number | null;
};
export type AdminBriefHistoryRecomputeDiagnostics = {
	total: number;
	processed: number;
	succeeded: number;
	failed: number;
	current_brief_id: string | null;
	last_error: string | null;
};
export type AdminBriefRefreshContentDiagnostics = {
	total: number;
	processed: number;
	succeeded: number;
	failed: number;
	current_brief_id: string | null;
	last_error: string | null;
	canceled: boolean;
};
export type AdminRetryRecentFailuresKindDiagnostics = {
	total: number;
	processed: number;
	succeeded: number;
	failed: number;
	skipped: number;
	timed_out: boolean;
	duration_ms: number;
	current_id: string | null;
	last_error: string | null;
};
export type AdminRetryRecentFailuresDiagnostics = {
	skipped: boolean;
	skip_reason: string | null;
	canceled: boolean;
	schedule_key: string | null;
	interval_minutes: number | null;
	daily_brief: AdminRetryRecentFailuresKindDiagnostics;
	polish: AdminRetryRecentFailuresKindDiagnostics;
	translation: AdminRetryRecentFailuresKindDiagnostics;
};
export type AdminSyncSubscriptionsDiagnostics = {
	trigger: string | null;
	schedule_key: string | null;
	skipped: boolean;
	skip_reason: string | null;
	log_available: boolean;
	log_download_path: string | null;
	collect: {
		total_users: number;
	};
	release: {
		total_repos: number;
		succeeded_repos: number;
		failed_repos: number;
		candidate_failures: number;
		fetched_count: number;
		inserted_count: number;
		updated_count: number;
		unchanged_count: number;
		pages_fetched: number;
	};
	governance?: {
		window_minutes: number;
		window_budget: number;
		cycle_id: string | null;
		selection_window_index: number | null;
		selected_repos: number;
	} | null;
	social: {
		total_users: number;
		succeeded_users: number;
		failed_users: number;
		repo_stars: number;
		followers: number;
		events: number;
	};
	notifications: {
		total_users: number;
		succeeded_users: number;
		failed_users: number;
		notifications: number;
	};
	releases_written: number;
	critical_events: number;
	recent_events: Array<{
		id: string;
		stage: string;
		event_type: string;
		severity: string;
		recoverable: boolean;
		attempt: number;
		user_id: LocalUserId | null;
		repo_id: number | null;
		repo_full_name: string | null;
		message: string | null;
		created_at: string;
	}>;
};
export type AdminSyncAccessRefreshDiagnostics = {
	log_available: boolean;
	log_download_path: string | null;
	star_repos: number;
	release_repos: number;
	releases: number;
	current_run_releases?: number;
	fetched_count?: number;
	inserted_count?: number;
	updated_count?: number;
	unchanged_count?: number;
	pages_fetched?: number;
	reused_fresh_count?: number;
	reused_running_count?: number;
	release_freshness_assessment?: AdminReleaseFreshnessAssessment | null;
	social_repo_stars: number;
	social_followers: number;
	social_events: number;
	notifications: number;
	social_error: string | null;
	notifications_error: string | null;
	failure?: {
		operation: string | null;
		error_kind: string | null;
		error_stage: string | null;
		retryable: boolean;
		http_status: number | null;
		timeout_ms: number | null;
		elapsed_ms: number | null;
		attempts: number | null;
		retry_limit: number | null;
		error_chain: string | null;
	} | null;
};
export type AdminReleaseFreshnessPressure = {
	queued_work_items: number;
	running_work_items: number;
	repo_release_worker_concurrency: number;
	queue_ratio: number;
	active_dashboard_tasks: number;
	queue_pressure_level: string;
	active_task_pressure_level: string;
	pressure_level: string;
};
export type AdminReleaseFreshnessAssessment = {
	policy_version: number;
	profile: "latest" | "balanced" | "capacity";
	evaluated_at: string;
	effective_repo_count: number;
	pressure: AdminReleaseFreshnessPressure;
	min_window_minutes: number;
	max_window_minutes: number;
	fetched_count: number;
	reused_fresh_count: number;
	reused_running_count: number;
	queued_count: number;
	decision_counts: Record<string, number>;
};
export type AdminReleaseFreshnessStatus =
	| "pending"
	| "succeeded"
	| "failed"
	| "deferred";
export type AdminReleaseFreshnessAuditItem = {
	repo_id: number;
	repo_full_name: string;
	status: AdminReleaseFreshnessStatus;
	reused_fresh: boolean;
	freshness_window_minutes: number | null;
	freshness_decision: "fetch" | "reused_fresh" | "reused_running" | null;
	assessment: {
		reason_codes?: string[];
		watcher_user_count?: number;
		last_success_at?: string | null;
		[key: string]: unknown;
	} | null;
	last_success_at: string | null;
	error_text: string | null;
};
export type AdminReleaseFreshnessAuditResponse = {
	items: AdminReleaseFreshnessAuditItem[];
	page: number;
	page_size: number;
	total: number;
	status_counts?: Partial<Record<AdminReleaseFreshnessStatus, number>>;
};
export type AdminTaskDiagnostics = {
	business_outcome: AdminBusinessOutcome;
	translate_release_batch?: AdminTranslateReleaseBatchDiagnostics | null;
	brief_daily_slot?: AdminBriefDailySlotDiagnostics | null;
	brief_generate?: AdminBriefGenerateDiagnostics | null;
	brief_history_recompute?: AdminBriefHistoryRecomputeDiagnostics | null;
	brief_refresh_content?: AdminBriefRefreshContentDiagnostics | null;
	retry_recent_failures?: AdminRetryRecentFailuresDiagnostics | null;
	sync_access_refresh?: AdminSyncAccessRefreshDiagnostics | null;
	sync_subscriptions?: AdminSyncSubscriptionsDiagnostics | null;
};
export type AdminRealtimeTaskDetailItem = AdminRealtimeTaskItem & {
	payload_json?: string | null;
	result_json?: string | null;
};
export type AdminRealtimeTaskDetailResponse = {
	task: AdminRealtimeTaskDetailItem;
	events: AdminTaskEventItem[];
	event_meta?: AdminTaskEventMeta | null;
	diagnostics?: AdminTaskDiagnostics | null;
};
export type AdminTaskActionResponse = {
	task_id: string;
	status: string;
};
export type AdminJobsStreamEvent = {
	event_id: string;
	task_id: string;
	task_type: string;
	status: string;
	event_type: string;
	created_at: string;
};
export type AdminLlmCallStreamEvent = {
	event_id: string;
	call_id: string;
	status: string;
	source: string;
	requested_by: LocalUserId | null;
	parent_task_id: string | null;
	event_type: string;
	created_at: string;
};
export type AdminTranslationStreamEvent = {
	event_id: string;
	resource_type: "request" | "batch" | "worker";
	resource_id: string;
	status: string;
	event_type: string;
	created_at: string;
};
export type AdminScheduledSlotItem = {
	hour_utc: number;
	enabled: boolean;
	last_dispatch_at: string | null;
	updated_at: string;
};
export type AdminScheduledSlotsResponse = {
	items: AdminScheduledSlotItem[];
};
export type AdminLlmSchedulerStatusResponse = {
	scheduler_enabled: boolean;
	llm_models: string[];
	selected_model_for_new_calls: string | null;
	max_concurrency: number;
	ai_model_context_limit: number | null;
	effective_model_input_limit: number;
	effective_model_input_limit_source: string;
	model_statuses: {
		model: string;
		priority: number;
		status: string;
		consecutive_final_failures: number;
		relevant_failure_count: number;
		cooldown_until: string | null;
		effective_input_limit: number;
		effective_input_limit_source: string;
	}[];
	available_slots: number;
	waiting_calls: number;
	in_flight_calls: number;
	calls_24h: number;
	failed_24h: number;
	avg_wait_ms_24h: number | null;
	avg_duration_ms_24h: number | null;
	last_success_at: string | null;
	last_failure_at: string | null;
	llm_recovery_enabled: boolean;
	llm_recovery_rollout_percent: number;
};
export type AdminLlmActivityResponse = {
	bucket_minutes: 60;
	bucket_count: 50;
	window_started_at: string;
	window_ended_at: string;
	models: {
		model: string;
		priority: number | null;
		configured: boolean;
	}[];
	buckets: {
		started_at: string;
		ended_at: string;
		counts: {
			model: string;
			succeeded: number;
			failed: number;
		}[];
	}[];
};
export type AdminLlmRuntimeConfigUpdateRequest = {
	max_concurrency: number;
	ai_model_context_limit?: number | null;
	llm_models?: string[];
	llm_recovery_enabled?: boolean;
	llm_recovery_rollout_percent?: number;
};
export type AdminLlmCallItem = {
	id: string;
	status: string;
	source: string;
	model: string;
	requested_by: LocalUserId | null;
	parent_task_id: string | null;
	parent_task_type: string | null;
	max_tokens: number;
	attempt_count: number;
	scheduler_wait_ms: number;
	first_token_wait_ms: number | null;
	duration_ms: number | null;
	input_tokens: number | null;
	output_tokens: number | null;
	finish_reason?: string | null;
	provider_request_id?: string | null;
	provider_http_status?: number | null;
	cached_input_tokens: number | null;
	total_tokens: number | null;
	failure_class: string | null;
	final_model: string | null;
	fallback_count: number;
	retry_scheduled_at: string | null;
	recovery_attempt_count: number;
	created_at: string;
	started_at: string | null;
	finished_at: string | null;
	updated_at: string;
};
export type AdminLlmCallDetailResponse = AdminLlmCallItem & {
	processing_stage?: string | null;
	provider_status?: string | null;
	output_contract_status?: string | null;
	retry_disposition?: string | null;
	relation_role?: string | null;
	evidence_availability?: string | null;
	input_messages_json: string | null;
	output_messages_json: string | null;
	prompt_text: string;
	response_text: string | null;
	error_text: string | null;
	attempt_history: {
		event_type: string;
		status: string;
		model: string | null;
		attempt: number | null;
		failure_class: string | null;
		retry_after_ms: number | null;
		from_model: string | null;
		to_model: string | null;
		fallback_count: number | null;
		finish_reason?: string | null;
		provider_request_id?: string | null;
		provider_http_status?: number | null;
		created_at: string;
	}[];
};
export type AdminLlmCallsResponse = {
	items: AdminLlmCallItem[];
	page: number;
	page_size: number;
	total: number;
};
export async function apiGetAdminUserProfile(
	userId: LocalUserId,
): Promise<AdminUserProfileResponse> {
	return apiGet<AdminUserProfileResponse>(
		`/api/admin/users/${encodeURIComponent(userId)}/profile`,
	);
}
export async function apiPatchAdminUserProfile(
	userId: LocalUserId,
	body: DailyBriefProfilePatchRequest,
): Promise<AdminUserProfileResponse> {
	return apiPatchJson<AdminUserProfileResponse>(
		`/api/admin/users/${encodeURIComponent(userId)}/profile`,
		body,
	);
}
export async function apiGetMeProfile(): Promise<MeProfileResponse> {
	return apiGet<MeProfileResponse>("/api/me/profile");
}
export async function apiPatchMeProfile(
	body: DailyBriefProfilePatchRequest,
): Promise<MeProfileResponse> {
	return apiPatchJson<MeProfileResponse>("/api/me/profile", body);
}
export async function apiGetAdminDashboard(
	window: AdminDashboardWindowValue,
): Promise<AdminDashboardResponse> {
	const params = new URLSearchParams();
	params.set("window", window);
	return apiGet<AdminDashboardResponse>(
		`/api/admin/dashboard${params.size > 0 ? `?${params.toString()}` : ""}`,
	);
}
export async function apiGetMeLinuxDo(): Promise<MeLinuxDoResponse> {
	return apiGet<MeLinuxDoResponse>("/api/me/linuxdo");
}
export async function apiDeleteMeLinuxDo(): Promise<MeLinuxDoResponse> {
	return apiDeleteJson<MeLinuxDoResponse>("/api/me/linuxdo");
}
export async function apiGetAuthBindContext(): Promise<AuthBindContextResponse> {
	return apiGet<AuthBindContextResponse>("/api/auth/bind-context");
}
export async function apiGetMePasskeys(): Promise<MePasskeysResponse> {
	return apiGet<MePasskeysResponse>("/api/me/passkeys");
}
export async function apiGetMeWebhookPush(): Promise<WebhookPushSettingsResponse> {
	return apiGet<WebhookPushSettingsResponse>("/api/me/webhook-push");
}
export async function apiPatchMeWebhookPush(
	desiredState: WebhookPushDesiredState,
): Promise<WebhookPushPatchResponse> {
	return apiPatchJson<WebhookPushPatchResponse>("/api/me/webhook-push", {
		desired_state: desiredState,
	});
}
export async function apiReconcileMeWebhookPush(
	repoId?: number,
): Promise<WebhookPushTaskResponse> {
	return apiPostJson<WebhookPushTaskResponse>(
		"/api/me/webhook-push/reconcile",
		{
			repo_id: repoId,
		},
	);
}
export async function apiGetAdminWebhookPushRuntimeConfig(): Promise<AdminWebhookPushRuntimeConfigResponse> {
	return apiGet<AdminWebhookPushRuntimeConfigResponse>(
		"/api/admin/jobs/webhook-push/runtime-config",
	);
}
export async function apiPatchAdminWebhookPushRuntimeConfig(
	auditIntervalDays: number,
): Promise<AdminWebhookPushRuntimeConfigResponse> {
	return apiPatchJson<AdminWebhookPushRuntimeConfigResponse>(
		"/api/admin/jobs/webhook-push/runtime-config",
		{ audit_interval_days: auditIntervalDays },
	);
}
export async function apiGetMeApiKeys(): Promise<MeApiKeysResponse> {
	return apiGet<MeApiKeysResponse>("/api/me/api-keys");
}
export async function apiCreateMeApiKey(
	body: CreateApiKeyRequest,
): Promise<CreateApiKeyResponse> {
	return apiPostJson<CreateApiKeyResponse>("/api/me/api-keys", body);
}
export async function apiDeleteMeApiKey(
	apiKeyId: string,
): Promise<MeApiKeysResponse> {
	return apiDeleteJson<MeApiKeysResponse>(
		`/api/me/api-keys/${encodeURIComponent(apiKeyId)}`,
	);
}
export async function apiDeleteMePasskey(
	passkeyId: string,
): Promise<MePasskeysResponse> {
	return apiDeleteJson<MePasskeysResponse>(
		`/api/me/passkeys/${encodeURIComponent(passkeyId)}`,
	);
}
export async function apiGetMeGitHubConnections(): Promise<MeGitHubConnectionsResponse> {
	return apiGet<MeGitHubConnectionsResponse>("/api/me/github-connections");
}
export async function apiDeleteMeGitHubConnection(
	connectionId: string,
): Promise<MeGitHubConnectionsResponse> {
	return apiDeleteJson<MeGitHubConnectionsResponse>(
		`/api/me/github-connections/${encodeURIComponent(connectionId)}`,
	);
}
export async function apiPostPasskeyRegisterOptions(): Promise<PasskeyCreationOptionsJSON> {
	return apiPostJson<PasskeyCreationOptionsJSON>(
		"/api/auth/passkeys/register/options",
		{},
	);
}
export async function apiPostPasskeyRegisterVerify(
	credential: unknown,
): Promise<PasskeyRegisterVerifyResponse> {
	return apiPostJson<PasskeyRegisterVerifyResponse>(
		"/api/auth/passkeys/register/verify",
		{ credential },
	);
}
export async function apiPostPasskeyAuthenticateOptions(): Promise<PasskeyRequestOptionsJSON> {
	return apiPostJson<PasskeyRequestOptionsJSON>(
		"/api/auth/passkeys/authenticate/options",
		{},
	);
}
export async function apiPostPasskeyAuthenticateVerify(
	credential: unknown,
): Promise<PasskeyAuthenticateVerifyResponse> {
	return apiPostJson<PasskeyAuthenticateVerifyResponse>(
		"/api/auth/passkeys/authenticate/verify",
		{ credential },
	);
}
export async function apiGetReactionTokenStatus(): Promise<ReactionTokenStatusResponse> {
	return apiGet<ReactionTokenStatusResponse>("/api/reaction-token/status");
}
export async function apiCheckReactionToken(
	token: string,
): Promise<ReactionTokenCheckResponse> {
	return apiPostJson<ReactionTokenCheckResponse>("/api/reaction-token/check", {
		token,
	});
}
export async function apiPutReactionToken(
	token: string,
): Promise<ReactionTokenStatusResponse> {
	return apiPutJson<ReactionTokenStatusResponse>("/api/reaction-token", {
		token,
	});
}
export async function apiGetAdminJobsOverview(): Promise<AdminJobsOverviewResponse> {
	return apiGet<AdminJobsOverviewResponse>("/api/admin/jobs/overview");
}
export type AdminPlanTaskTriggerParam = {
	name: string;
	label: string;
	kind: "integer";
	min: number | null;
	max: number | null;
	default: number | null;
};

export type AdminPlanTaskType = {
	task_type: string;
	label: string;
	group_key: string;
	group_label: string;
	lane: "scheduled" | "user_sync" | "realtime";
	triggerable: boolean;
	trigger_params: AdminPlanTaskTriggerParam[];
};

export type AdminPlanTasksResponse = { items: AdminPlanTaskType[] };

export type AdminTriggerPlanTaskResponse = {
	task_id: string;
	task_type: string;
	status: string;
};

export async function apiGetAdminPlanTasks(): Promise<AdminPlanTasksResponse> {
	return apiGet<AdminPlanTasksResponse>("/api/admin/jobs/plan-tasks");
}

export async function apiTriggerAdminPlanTask(
	taskType: string,
	params: Record<string, number>,
): Promise<AdminTriggerPlanTaskResponse> {
	return apiPostJson<AdminTriggerPlanTaskResponse>("/api/admin/jobs/trigger", {
		task_type: taskType,
		params,
	});
}

export async function apiGetAdminRealtimeTasks(
	params: URLSearchParams,
): Promise<AdminRealtimeTasksResponse> {
	return apiGet<AdminRealtimeTasksResponse>(
		`/api/admin/jobs/realtime?${params.toString()}`,
	);
}
export async function apiGetAdminSubscriptionRuns(
	params: URLSearchParams,
): Promise<AdminSubscriptionRunsResponse> {
	return apiGet<AdminSubscriptionRunsResponse>(
		`/api/admin/jobs/subscriptions/runs?${params.toString()}`,
	);
}
export async function apiGetAdminRealtimeTaskDetail(
	taskId: string,
): Promise<AdminRealtimeTaskDetailResponse> {
	return apiGet<AdminRealtimeTaskDetailResponse>(
		`/api/admin/jobs/realtime/${encodeURIComponent(taskId)}`,
	);
}
export function buildAdminRealtimeTaskLogDownloadPath(taskId: string): string {
	return `/api/admin/jobs/realtime/${encodeURIComponent(taskId)}/log`;
}
export async function apiRetryAdminRealtimeTask(
	taskId: string,
): Promise<AdminTaskActionResponse> {
	return apiPostJson<AdminTaskActionResponse>(
		`/api/admin/jobs/realtime/${encodeURIComponent(taskId)}/retry`,
	);
}
export async function apiGetAdminReleaseFreshnessAudit(
	taskId: string,
	params: URLSearchParams,
): Promise<AdminReleaseFreshnessAuditResponse> {
	return apiGet<AdminReleaseFreshnessAuditResponse>(
		`/api/admin/jobs/realtime/${encodeURIComponent(taskId)}/release-freshness?${params.toString()}`,
	);
}
export async function apiCancelAdminRealtimeTask(
	taskId: string,
): Promise<AdminTaskActionResponse> {
	return apiPostJson<AdminTaskActionResponse>(
		`/api/admin/jobs/realtime/${encodeURIComponent(taskId)}/cancel`,
	);
}
export function apiOpenAdminJobsEventsStream(): EventSource {
	return openAppEventSource("/api/admin/jobs/events", {
		withCredentials: true,
	});
}
export async function apiGetAdminScheduledSlots(): Promise<AdminScheduledSlotsResponse> {
	return apiGet<AdminScheduledSlotsResponse>("/api/admin/jobs/scheduled");
}
export async function apiPatchAdminScheduledSlot(
	hourUtc: number,
	enabled: boolean,
): Promise<AdminScheduledSlotItem> {
	return apiPatchJson<AdminScheduledSlotItem>(
		`/api/admin/jobs/scheduled/${hourUtc}`,
		{ enabled },
	);
}
export async function apiGetAdminSyncRuntimeConfig(): Promise<AdminSyncRuntimeConfigResponse> {
	return apiGet<AdminSyncRuntimeConfigResponse>(
		"/api/admin/jobs/sync/runtime-config",
	);
}
export async function apiGetAdminRepoGovernanceOverview(): Promise<AdminRepoGovernanceOverviewResponse> {
	return apiGet<AdminRepoGovernanceOverviewResponse>(
		"/api/admin/repos/overview",
	);
}
export async function apiGetAdminRepoGovernanceList(
	params: URLSearchParams,
): Promise<AdminRepoGovernanceListResponse> {
	return apiGet<AdminRepoGovernanceListResponse>(
		`/api/admin/repos?${params.toString()}`,
	);
}
export async function apiGetAdminPublicReleaseRepos(
	params: URLSearchParams,
): Promise<AdminPublicReleaseReposResponse> {
	return apiGet<AdminPublicReleaseReposResponse>(
		`/api/admin/public-release-repos?${params.toString()}`,
	);
}
export async function apiDeleteAdminPublicReleaseRepo(
	usageId: string,
): Promise<AdminPublicReleaseReposResponse> {
	return apiDeleteJson<AdminPublicReleaseReposResponse>(
		`/api/admin/public-release-repos/${encodeURIComponent(usageId)}`,
	);
}
export async function apiPatchAdminSyncRuntimeConfig(
	body: AdminSyncRuntimeConfigUpdateRequest,
): Promise<AdminSyncRuntimeConfigResponse> {
	return apiPatchJson<AdminSyncRuntimeConfigResponse>(
		"/api/admin/jobs/sync/runtime-config",
		body,
	);
}
export async function apiGetAdminLlmSchedulerStatus(
	signal?: AbortSignal,
): Promise<AdminLlmSchedulerStatusResponse> {
	return apiGet<AdminLlmSchedulerStatusResponse>("/api/admin/jobs/llm/status", {
		signal,
	});
}
export async function apiGetAdminLlmActivity(
	signal?: AbortSignal,
): Promise<AdminLlmActivityResponse> {
	return apiGet<AdminLlmActivityResponse>("/api/admin/jobs/llm/activity", {
		signal,
	});
}
export async function apiPatchAdminLlmRuntimeConfig(
	body: AdminLlmRuntimeConfigUpdateRequest,
): Promise<AdminLlmSchedulerStatusResponse> {
	return apiPatchJson<AdminLlmSchedulerStatusResponse>(
		"/api/admin/jobs/llm/runtime-config",
		body,
	);
}
export async function apiGetAdminLlmCalls(
	params: URLSearchParams,
	signal?: AbortSignal,
): Promise<AdminLlmCallsResponse> {
	return apiGet<AdminLlmCallsResponse>(
		`/api/admin/jobs/llm/calls?${params.toString()}`,
		{ signal },
	);
}
export async function apiGetAdminLlmCallDetail(
	callId: string,
	signal?: AbortSignal,
): Promise<AdminLlmCallDetailResponse> {
	return apiGet<AdminLlmCallDetailResponse>(
		`/api/admin/jobs/llm/calls/${encodeURIComponent(callId)}`,
		{ signal },
	);
}
export async function apiAuditAdminLlmDiagnosticAccess(
	callId: string,
	action: "reveal" | "copy",
): Promise<{ ok: boolean }> {
	return apiPostJson<{ ok: boolean }>(
		`/api/admin/jobs/llm/calls/${encodeURIComponent(callId)}/diagnostic-access`,
		{ action },
	);
}
export type ReleaseDetailTranslated = {
	lang: string;
	status:
		| "ready"
		| "missing"
		| "disabled"
		| "error"
		| "not_applicable"
		| "queued"
		| "running"
		| "deferred_provider"
		| "blocked_config"
		| "cancelled"
		| "superseded";
	title: string | null;
	summary: string | null;
	error_code?: string | null;
	error_summary?: string | null;
	error_detail?: string | null;
	request_id?: string | null;
	auto_translate?: boolean;
};
export type ReleaseDetailSmart = {
	lang: string;
	status:
		| "ready"
		| "missing"
		| "disabled"
		| "error"
		| "insufficient"
		| "incompatible"
		| "not_applicable"
		| "queued"
		| "running"
		| "deferred_provider"
		| "blocked_config"
		| "cancelled"
		| "superseded";
	title: string | null;
	summary: string | null;
	error_code?: string | null;
	error_summary?: string | null;
	error_detail?: string | null;
	request_id?: string | null;
	auto_translate?: boolean;
	reading?: ReleaseReading | null;
};
export type ReleaseDetailResponse = {
	release_id: string;
	repo_full_name: string | null;
	repo_visual: RepoVisual | null;
	tag_name: string;
	previous_tag_name: string | null;
	name: string | null;
	body: string | null;
	html_url: string;
	published_at: string | null;
	is_prerelease: number;
	is_draft: number;
	translated: ReleaseDetailTranslated | null;
	smart: ReleaseDetailSmart | null;
};
export type AnnouncementDetailTranslated = ReleaseDetailTranslated;
export type AnnouncementDetailSmart = ReleaseDetailSmart;
export type AnnouncementDetailResponse = {
	repo_full_name: string;
	discussion_number: number;
	discussion_key: string;
	repo_visual: RepoVisual | null;
	title: string;
	body: string | null;
	html_url: string;
	occurred_at: string | null;
	actor: {
		login: string;
		avatar_url?: string | null;
		html_url?: string | null;
	} | null;
	translated: AnnouncementDetailTranslated | null;
	smart: AnnouncementDetailSmart | null;
};
export async function apiGetReleaseDetail(
	releaseId: string,
): Promise<ReleaseDetailResponse> {
	return apiGet<ReleaseDetailResponse>(
		`/api/releases/${encodeURIComponent(releaseId)}/detail`,
	);
}
export async function apiGetReleaseDetailByRepoTag(input: {
	owner: string;
	repo: string;
	tag: string;
}): Promise<ReleaseDetailResponse> {
	return apiGet<ReleaseDetailResponse>(
		`/api/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/releases/tag/${encodeURIComponent(input.tag)}/detail`,
	);
}
export async function apiGetAnnouncementDetail(input: {
	owner: string;
	repo: string;
	number: number | string;
}): Promise<AnnouncementDetailResponse> {
	return apiGet<AnnouncementDetailResponse>(
		`/api/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/discussions/${encodeURIComponent(String(input.number))}/detail`,
	);
}
export async function apiGetRepoPublicReleasePublication(input: {
	owner: string;
	repo: string;
}): Promise<RepoPublicReleasePublicationStatusResponse> {
	return apiGet<RepoPublicReleasePublicationStatusResponse>(
		`/api/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/public-release`,
	);
}
export async function apiPublishRepoPublicRelease(input: {
	owner: string;
	repo: string;
}): Promise<RepoPublicReleasePublicationStatusResponse> {
	return apiPostJson<RepoPublicReleasePublicationStatusResponse>(
		`/api/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/public-release`,
	);
}
export async function apiUnpublishRepoPublicRelease(input: {
	owner: string;
	repo: string;
}): Promise<RepoPublicReleasePublicationStatusResponse> {
	return apiDeleteJson<RepoPublicReleasePublicationStatusResponse>(
		`/api/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/public-release`,
	);
}
export type PublicReleaseListItem = {
	release_id: string;
	repo_full_name: string;
	repo_visual: RepoVisual | null;
	tag_name: string;
	previous_tag_name: string | null;
	name: string | null;
	body: string | null;
	html_url: string;
	published_at: string | null;
	is_prerelease: number;
	is_draft: number;
	is_highlighted?: boolean;
	is_active_highlight?: boolean;
	translated: ReleaseDetailTranslated | null;
	smart: ReleaseDetailSmart | null;
};
export type PublicReleaseHighlightTarget = {
	selector: string;
	release_id: string;
	tag_name: string;
	ordinal: number;
};
export type PublicReleaseHighlight = {
	mode: "discrete" | "range" | "invalid";
	status: "complete" | "partial" | "invalid";
	requested: string[];
	resolved: PublicReleaseHighlightTarget[];
	unresolved: string[];
	total: number;
	active_release_id: string | null;
	active_index: number | null;
	message?: string | null;
};
export type PublicReleaseSegment = {
	first_release_id: string;
	last_release_id: string;
};
export type PublicReleaseGap = {
	newer_cursor: string;
	older_cursor: string;
	remaining_count: number;
};
export type PublicReleaseListResponse = {
	status: "ready";
	repo_full_name: string;
	next_cursor: string | null;
	previous_cursor?: string | null;
	highlight?: PublicReleaseHighlight;
	segments?: PublicReleaseSegment[];
	gaps?: PublicReleaseGap[];
	items: PublicReleaseListItem[];
};
export type PublicReleasePendingResponse = {
	status: "pending_sync";
	message: string;
	reason: string;
	retry_after_seconds: number;
	repo_full_name: string;
	last_requested_at: string;
};
export type PublicReleaseResponse =
	| PublicReleaseListResponse
	| PublicReleasePendingResponse;
export async function apiGetPublicRepoReleases(input: {
	owner: string;
	repo: string;
	source?: "page";
	limit?: number;
	cursor?: string | null;
	until_cursor?: string | null;
	highlight?: string[];
	highlight_start?: string;
	highlight_end?: string;
	highlight_active?: string;
	focus?: string;
	direction?: "older" | "newer";
	content?: "original" | "translated" | "polished" | "all";
	include_original?: boolean;
}): Promise<PublicReleaseResponse> {
	const params = new URLSearchParams();
	params.set("content", input.content ?? "all");
	params.set("lang", "zh-CN");
	if (input.source) params.set("source", input.source);
	if (input.limit) params.set("limit", String(input.limit));
	if (input.cursor) params.set("cursor", input.cursor);
	if (input.until_cursor) params.set("until_cursor", input.until_cursor);
	for (const selector of input.highlight ?? []) {
		params.append("highlight", selector);
	}
	if (input.highlight_start !== undefined) {
		params.set("highlight_start", input.highlight_start);
	}
	if (input.highlight_end !== undefined) {
		params.set("highlight_end", input.highlight_end);
	}
	if (input.highlight_active !== undefined) {
		params.set("highlight_active", input.highlight_active);
	}
	if (input.focus !== undefined) params.set("focus", input.focus);
	if (input.direction) params.set("direction", input.direction);
	if (input.include_original) params.set("include_original", "true");
	const path = `/api/public/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/releases?${params.toString()}`;
	const res = await fetch(resolveApiRequestPath(path), {
		credentials: "include",
	});
	const body = await parseJson(res);
	if (res.status === 202) return body as PublicReleasePendingResponse;
	if (!res.ok) throw toApiError(res, body);
	return body as PublicReleaseResponse;
}
export async function apiGetPublicRepoReleaseDetail(input: {
	owner: string;
	repo: string;
	tag: string;
	source?: "page";
	content?: "original" | "translated" | "polished" | "all";
	include_original?: boolean;
}): Promise<ReleaseDetailResponse | PublicReleasePendingResponse> {
	const params = new URLSearchParams();
	params.set("content", input.content ?? "all");
	params.set("lang", "zh-CN");
	if (input.source) params.set("source", input.source);
	if (input.include_original) params.set("include_original", "true");
	const path = `/api/public/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/releases/tag/${encodeURIComponent(input.tag)}?${params.toString()}`;
	const res = await fetch(resolveApiRequestPath(path), {
		credentials: "include",
	});
	const body = (await res.json()) as unknown;
	if (res.status === 202) return body as PublicReleasePendingResponse;
	if (!res.ok) throw toApiError(res, body);
	return body as ReleaseDetailResponse;
}

export async function apiGetPublicRepoReleaseContent(input: {
	owner: string;
	repo: string;
	release_ids: string[];
	content: "translated" | "polished";
}): Promise<{
	items: Array<
		Pick<PublicReleaseListItem, "release_id" | "translated" | "smart">
	>;
}> {
	const params = new URLSearchParams();
	params.set("release_ids", input.release_ids.join(","));
	params.set("content", input.content);
	params.set("lang", "zh-CN");
	const path = `/api/public/repos/${encodeURIComponent(input.owner)}/${encodeURIComponent(input.repo)}/releases/content?${params.toString()}`;
	return apiGet(path);
}
export type TranslationSourceBlock = {
	slot: "title" | "excerpt" | "body_markdown" | "metadata";
	text: string;
};
export type TranslationRequestItemInput = {
	producer_ref: string;
	kind:
		| "release_summary"
		| "release_smart"
		| "release_detail"
		| "announcement_summary"
		| "announcement_smart"
		| "announcement_detail"
		| "notification"
		| "notification_smart";
	variant: string;
	entity_id: string;
	target_lang: string;
	max_wait_ms: number;
	source_blocks: TranslationSourceBlock[];
	target_slots: Array<"title_zh" | "summary_md" | "body_md" | "reading">;
};
export type TranslationAsyncSingleSubmitRequest = {
	mode: "async";
	item: TranslationRequestItemInput;
	items?: never;
};
export type TranslationWaitSubmitRequest = {
	mode: "wait";
	item: TranslationRequestItemInput;
	items?: never;
};
export type TranslationStreamSubmitRequest = {
	mode: "stream";
	item: TranslationRequestItemInput;
	items?: never;
};
export type TranslationSingleSubmitRequest =
	| TranslationAsyncSingleSubmitRequest
	| TranslationWaitSubmitRequest
	| TranslationStreamSubmitRequest;
export type TranslationBatchSubmitRequest = {
	mode: "async";
	items: TranslationRequestItemInput[];
	item?: never;
};
export type TranslationResolveRequest = {
	items: TranslationRequestItemInput[];
	request_ids?: Record<string, string>;
	retry_on_error?: boolean;
};
export type TranslationSubmitRequest =
	| TranslationSingleSubmitRequest
	| TranslationBatchSubmitRequest;
export type TranslationResultItem = {
	request_id?: string;
	producer_ref: string;
	entity_id: string;
	kind: string;
	variant: string;
	status:
		| "queued"
		| "running"
		| "failed"
		| "not_applicable"
		| "ready"
		| "disabled"
		| "missing"
		| "error"
		| "deferred_provider"
		| "blocked_config"
		| "cancelled"
		| "superseded"
		| "incompatible";
	title_zh: string | null;
	summary_md: string | null;
	body_md: string | null;
	reading?: ReleaseReading | null;
	error: string | null;
	error_code: string | null;
	error_summary: string | null;
	error_detail: string | null;
	work_item_id: string | null;
	batch_id: string | null;
};
export type TranslationRequestResponse = {
	request_id: string;
	status:
		| "queued"
		| "running"
		| "ready"
		| "completed"
		| "failed"
		| "not_applicable"
		| "deferred_provider"
		| "blocked_config"
		| "cancelled"
		| "superseded";
	result: TranslationResultItem;
};

export function isPendingTranslationResultStatus(
	status: TranslationResultItem["status"],
) {
	return (
		status === "queued" ||
		status === "running" ||
		status === "deferred_provider" ||
		status === "blocked_config"
	);
}

export async function apiRetryTranslationRequest(
	requestId: string,
): Promise<TranslationRequestResponse> {
	try {
		return await apiPostJson<TranslationRequestResponse>(
			`/api/translate/requests/${encodeURIComponent(requestId)}/retry`,
			{},
		);
	} catch (error) {
		if (
			error instanceof ApiError &&
			error.status === 409 &&
			error.code === "content_processing_active" &&
			error.payload &&
			typeof error.payload === "object" &&
			"request_id" in error.payload
		) {
			return error.payload as TranslationRequestResponse;
		}
		throw error;
	}
}

export function mapTranslationResultToReleaseDetailTranslated(
	result: TranslationResultItem,
): ReleaseDetailTranslated | null {
	if (
		result.status !== "ready" &&
		result.status !== "disabled" &&
		result.status !== "missing" &&
		result.status !== "error" &&
		result.status !== "failed" &&
		result.status !== "not_applicable" &&
		result.status !== "queued" &&
		result.status !== "running" &&
		result.status !== "deferred_provider" &&
		result.status !== "blocked_config" &&
		result.status !== "cancelled" &&
		result.status !== "superseded"
	) {
		return null;
	}
	return {
		lang: "zh-CN",
		status: result.status === "failed" ? "error" : result.status,
		title: result.title_zh,
		summary: result.body_md,
		error_code: result.error_code,
		error_summary: result.error_summary,
		error_detail: result.error_detail,
	};
}
export function mapTranslationResultToReleaseDetailSmart(
	result: TranslationResultItem,
): ReleaseDetailSmart | null {
	if (
		result.status !== "ready" &&
		result.status !== "disabled" &&
		result.status !== "missing" &&
		result.status !== "error" &&
		result.status !== "failed" &&
		result.status !== "not_applicable" &&
		result.status !== "queued" &&
		result.status !== "running" &&
		result.status !== "deferred_provider" &&
		result.status !== "blocked_config" &&
		result.status !== "cancelled" &&
		result.status !== "superseded" &&
		result.status !== "incompatible"
	) {
		return null;
	}
	const retrySignal = result.error_detail ?? result.error;
	const retryable =
		typeof retrySignal === "string" &&
		/runtime_lease_expired|repo scope required; re-login via github oauth|database is locked|busy|timeout|timed out|temporarily unavailable|connection reset|connection refused/i.test(
			retrySignal,
		);
	const status =
		result.status === "incompatible"
			? "incompatible"
			: result.status === "ready" && result.reading?.outcome === "insufficient"
				? "insufficient"
				: result.status === "missing" &&
						result.error === "no_valuable_version_info"
					? "insufficient"
					: (result.status === "error" || result.status === "failed") &&
							retryable
						? "missing"
						: result.status === "failed"
							? "error"
							: result.status;
	return {
		lang: "zh-CN",
		status,
		title: result.title_zh,
		summary: result.body_md ?? result.summary_md,
		reading: status === "incompatible" ? null : result.reading,
		error_code: result.error_code,
		error_summary: result.error_summary,
		error_detail: result.error_detail,
		auto_translate:
			status === "insufficient" ||
			((result.status === "error" || result.status === "failed") && !retryable)
				? false
				: retryable || undefined,
	};
}
export function mapTranslationResultToAnnouncementDetailTranslated(
	result: TranslationResultItem,
): AnnouncementDetailTranslated | null {
	return mapTranslationResultToReleaseDetailTranslated(result);
}
export function mapTranslationResultToAnnouncementDetailSmart(
	result: TranslationResultItem,
): AnnouncementDetailSmart | null {
	return mapTranslationResultToReleaseDetailSmart(result);
}
export type TranslationBatchSubmitItemResponse = {
	request_id: string;
	status:
		| "queued"
		| "running"
		| "completed"
		| "failed"
		| "not_applicable"
		| "ready"
		| "deferred_provider"
		| "blocked_config"
		| "cancelled"
		| "superseded";
	producer_ref?: string;
	entity_id?: string;
	kind?: string;
	variant?: string;
	work_item_id?: string;
	poll_url?: string;
	result?: TranslationResultItem;
};
export type TranslationBatchSubmitResponse = {
	requests: TranslationBatchSubmitItemResponse[];
};
export type TranslationResolveResponse = {
	items: TranslationResultItem[];
};
export type TranslationRequestStreamEvent = {
	event: "queued" | "batched" | "running" | "completed" | "failed";
	request_id: string;
	status:
		| "queued"
		| "running"
		| "deferred_provider"
		| "completed"
		| "failed"
		| "ready"
		| "not_applicable"
		| "blocked_config"
		| "cancelled"
		| "superseded";
	batch_id?: string | null;
	result?: TranslationResultItem | null;
	error?: string | null;
};
export type AdminTranslationWorkerStatus = {
	worker_id: string;
	worker_slot: number;
	worker_kind: "general" | "user_dedicated";
	status: "idle" | "running" | "error";
	current_batch_id: string | null;
	request_count: number;
	work_item_count: number;
	trigger_reason: string | null;
	updated_at: string;
	error_text: string | null;
	error_code: string | null;
	error_summary: string | null;
	error_detail: string | null;
};
export type AdminTranslationStatusResponse = {
	scheduler_enabled: boolean;
	llm_enabled: boolean;
	scan_interval_ms: number;
	batch_token_threshold: number;
	ai_model_context_limit: number | null;
	effective_model_input_limit: number;
	effective_model_input_limit_source: string;
	general_worker_concurrency: number;
	dedicated_worker_concurrency: number;
	worker_concurrency: number;
	target_general_worker_concurrency: number;
	target_dedicated_worker_concurrency: number;
	target_worker_concurrency: number;
	idle_workers: number;
	busy_workers: number;
	workers: AdminTranslationWorkerStatus[];
	queued_requests: number;
	queued_work_items: number;
	running_batches: number;
	requests_24h: number;
	completed_batches_24h: number;
	clean_completed_batches_24h: number;
	completed_with_issues_batches_24h: number;
	failed_batches_24h: number;
	error_work_items_24h: number;
	missing_work_items_24h: number;
	avg_wait_ms_24h: number | null;
	last_batch_finished_at: string | null;
};
export type AdminTranslationRuntimeConfigUpdateRequest = {
	general_worker_concurrency: number;
	dedicated_worker_concurrency: number;
};
export type AdminTranslationRequestListItem = {
	id: string;
	status: string;
	source: string;
	request_origin: "user" | "system" | string;
	requested_by: LocalUserId | null;
	scope_user_id: LocalUserId;
	producer_ref: string;
	kind: string;
	variant: string;
	entity_id: string;
	batch_id: string | null;
	retry_count: number;
	created_at: string;
	started_at: string | null;
	last_attempt_at: string | null;
	finished_at: string | null;
	updated_at: string;
};
export type AdminTranslationRequestsResponse = {
	items: AdminTranslationRequestListItem[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminTranslationAttemptEvent = {
	id: number;
	work_item_id: string;
	request_id: string | null;
	batch_id: string | null;
	scope_user_id: LocalUserId;
	kind: string;
	variant: string;
	entity_id: string;
	target_lang: string;
	attempt_no: number;
	trigger:
		| "initial"
		| "manual_retry"
		| "automatic_recovery"
		| "system_requeue"
		| string;
	event_type:
		| "attempt_queued"
		| "attempt_started"
		| "attempt_completed"
		| "retry_scheduled"
		| string;
	result_status: string | null;
	error_code: string | null;
	error_summary: string | null;
	failure_class: string | null;
	processing_stage?: string | null;
	provider_status?: string | null;
	output_contract_status?: string | null;
	retry_disposition?: string | null;
	retry_eligible: boolean;
	next_retry_at: string | null;
	llm_call_ids: string[];
	llm_calls: AdminTranslationLinkedLlmCall[];
	created_at: string;
};
export type AdminTranslationAttemptEventsResponse = {
	items: AdminTranslationAttemptEvent[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminTranslationRequestDetailResponse = {
	request: AdminTranslationRequestListItem;
	result: TranslationResultItem & {
		error_code: string | null;
		error_summary: string | null;
		error_detail: string | null;
	};
	attempts: AdminTranslationAttemptEvent[];
};
export type AdminCollectionTaskSummary = {
	status: string;
	display_status: string;
	status_origin: string;
	attempt_count: number;
	started_at: string | null;
	last_attempt_at: string | null;
	finished_at: string | null;
	global_work?: AdminContentProcessingEvidence | null;
	result_projection?: AdminContentProcessingEvidence | null;
	legacy_evidence?: AdminContentProcessingEvidence | null;
};
export type AdminContentProcessingEvidence = {
	status: string;
	status_origin: string;
	work_item_id: string | null;
	source_hash: string | null;
	updated_at: string | null;
	legacy_table?: string | null;
	legacy_primary_key?: string | null;
};
export type AdminCollectionLlmLink = {
	id: string;
	status: string;
	source: string;
	model: string;
	stage?: string | null;
	relation_role?: string | null;
	evidence_availability?: string | null;
};
export type AdminCollectionRecordItem = {
	id: string;
	kind: "release" | "announcement" | "notification" | "brief";
	repository: string | null;
	title: string;
	occurred_at: string | null;
	detected_at: string | null;
	generated_at: string | null;
	translation: AdminCollectionTaskSummary | null;
	polish: AdminCollectionTaskSummary;
};
export type AdminCollectionRecordsResponse = {
	items: AdminCollectionRecordItem[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminCollectionActivityStatus =
	| "completed"
	| "processing"
	| "exception"
	| "neutral";
export type AdminCollectionActivityCell = {
	id: string;
	title: string;
	repository: string | null;
	source_time: string;
	translation_status: string | null;
	polish_status: string;
	composite_status: AdminCollectionActivityStatus;
};
export type AdminCollectionActivityBucket = {
	started_at: string;
	ended_at: string;
	cells: AdminCollectionActivityCell[];
};
export type AdminCollectionActivityResponse = {
	kind: AdminCollectionRecordItem["kind"];
	bucket_minutes: 60;
	bucket_count: 12;
	window_started_at: string;
	window_ended_at: string;
	summary: {
		content_count: number;
		completed_count: number;
		processing_count: number;
		exception_count: number;
		neutral_count: number;
	};
	buckets: AdminCollectionActivityBucket[];
};
export type AdminCollectionAttempt = {
	id: string;
	pipeline: "translation" | "polish";
	attempt_no: number;
	trigger: string;
	status: string;
	started_at: string | null;
	last_attempt_at: string | null;
	finished_at: string | null;
	error_code: string | null;
	error_summary: string | null;
	failure_class: string | null;
	processing_stage?: string | null;
	provider_status?: string | null;
	output_contract_status?: string | null;
	retry_disposition?: string | null;
	retry_eligible: boolean;
	next_retry_at: string | null;
	llm_calls: AdminCollectionLlmLink[];
};
export type AdminCollectionRecordDetail = {
	record: AdminCollectionRecordItem;
	attempts: AdminCollectionAttempt[];
};
export type AdminTranslationBatchListItem = {
	id: string;
	status: string;
	trigger_reason: string;
	worker_slot: number;
	request_count: number;
	item_count: number;
	estimated_input_tokens: number;
	created_at: string;
	started_at: string | null;
	finished_at: string | null;
	updated_at: string;
	result_summary: {
		ready: number;
		error: number;
		missing: number;
		disabled: number;
		queued: number;
		running: number;
	};
	business_outcome: AdminBusinessOutcome;
};
export type AdminTranslationBatchesResponse = {
	items: AdminTranslationBatchListItem[];
	page: number;
	page_size: number;
	total: number;
};
export type AdminTranslationLinkedLlmCall = {
	id: string;
	status: string;
	source: string;
	model: string;
	scheduler_wait_ms: number;
	duration_ms: number | null;
	stage?: string | null;
	relation_role?: string | null;
	evidence_availability?: string | null;
	created_at: string;
};
export type AdminTranslationBatchResultItem = TranslationResultItem & {
	error_code: string | null;
	error_summary: string | null;
	error_detail: string | null;
};
export type AdminTranslationBatchDetailResponse = {
	batch: AdminTranslationBatchListItem;
	items: AdminTranslationBatchResultItem[];
	llm_calls: AdminTranslationLinkedLlmCall[];
};
export async function apiSubmitTranslationRequest(
	body: TranslationSingleSubmitRequest,
	init?: RequestInit,
): Promise<TranslationRequestResponse>;
export async function apiSubmitTranslationRequest(
	body: TranslationBatchSubmitRequest,
	init?: RequestInit,
): Promise<TranslationBatchSubmitResponse>;
export async function apiSubmitTranslationRequest(
	body: TranslationSubmitRequest,
	init?: RequestInit,
): Promise<TranslationRequestResponse | TranslationBatchSubmitResponse> {
	try {
		return await apiPostJson<
			TranslationRequestResponse | TranslationBatchSubmitResponse
		>("/api/translate/requests", body, init);
	} catch (error) {
		if (
			error instanceof ApiError &&
			error.status === 409 &&
			error.code === "content_processing_active" &&
			error.payload &&
			typeof error.payload === "object" &&
			("request_id" in error.payload || "requests" in error.payload)
		) {
			return error.payload as
				| TranslationRequestResponse
				| TranslationBatchSubmitResponse;
		}
		throw error;
	}
}
export async function apiOpenTranslationRequestStream(
	body: TranslationStreamSubmitRequest,
): Promise<Response> {
	const res = await fetch(resolveApiRequestPath("/api/translate/requests"), {
		method: "POST",
		credentials: "include",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(body),
	});
	if (!res.ok) {
		throw toApiError(res, await parseJson(res));
	}
	return res;
}
export async function apiGetTranslationRequest(
	requestId: string,
): Promise<TranslationRequestResponse> {
	return apiGet<TranslationRequestResponse>(
		`/api/translate/requests/${encodeURIComponent(requestId)}`,
	);
}
export async function apiResolveTranslationResults(
	body: TranslationResolveRequest,
	init?: RequestInit,
): Promise<TranslationResolveResponse> {
	return apiPostJson<TranslationResolveResponse>(
		"/api/translate/results",
		body,
		init,
	);
}
export async function apiGetAdminTranslationStatus(): Promise<AdminTranslationStatusResponse> {
	return apiGet<AdminTranslationStatusResponse>(
		"/api/admin/jobs/translations/status",
	);
}
export async function apiPatchAdminTranslationRuntimeConfig(
	body: AdminTranslationRuntimeConfigUpdateRequest,
): Promise<AdminTranslationStatusResponse> {
	return apiPatchJson<AdminTranslationStatusResponse>(
		"/api/admin/jobs/translations/runtime-config",
		body,
	);
}
export async function apiGetAdminTranslationRequests(
	params: URLSearchParams,
): Promise<AdminTranslationRequestsResponse> {
	return apiGet<AdminTranslationRequestsResponse>(
		`/api/admin/jobs/translations/requests?${params.toString()}`,
	);
}
export async function apiGetAdminTranslationAttemptEvents(
	params: URLSearchParams,
): Promise<AdminTranslationAttemptEventsResponse> {
	return apiGet<AdminTranslationAttemptEventsResponse>(
		`/api/admin/jobs/translations/attempt-events?${params.toString()}`,
	);
}
export async function apiGetAdminCollectionRecords(
	kind: AdminCollectionRecordItem["kind"],
	params: URLSearchParams,
	signal?: AbortSignal,
): Promise<AdminCollectionRecordsResponse> {
	return apiGet<AdminCollectionRecordsResponse>(
		`/api/admin/jobs/ai-records/${kind}?${params.toString()}`,
		{ signal },
	);
}
export async function apiGetAdminCollectionActivity(
	kind: AdminCollectionRecordItem["kind"],
	signal?: AbortSignal,
): Promise<AdminCollectionActivityResponse> {
	return apiGet<AdminCollectionActivityResponse>(
		`/api/admin/jobs/ai-records/${kind}/activity`,
		{ signal },
	);
}
export async function apiGetAdminCollectionRecordDetail(
	kind: AdminCollectionRecordItem["kind"],
	id: string,
	signal?: AbortSignal,
): Promise<AdminCollectionRecordDetail> {
	return apiGet<AdminCollectionRecordDetail>(
		`/api/admin/jobs/ai-records/${kind}/${encodeURIComponent(id)}`,
		{ signal },
	);
}
export async function apiGetAdminTranslationRequestDetail(
	requestId: string,
): Promise<AdminTranslationRequestDetailResponse> {
	return apiGet<AdminTranslationRequestDetailResponse>(
		`/api/admin/jobs/translations/requests/${encodeURIComponent(requestId)}`,
	);
}
export async function apiGetAdminTranslationBatches(
	params: URLSearchParams,
): Promise<AdminTranslationBatchesResponse> {
	return apiGet<AdminTranslationBatchesResponse>(
		`/api/admin/jobs/translations/batches?${params.toString()}`,
	);
}
export async function apiGetAdminTranslationBatchDetail(
	batchId: string,
): Promise<AdminTranslationBatchDetailResponse> {
	return apiGet<AdminTranslationBatchDetailResponse>(
		`/api/admin/jobs/translations/batches/${encodeURIComponent(batchId)}`,
	);
}
export async function apiTranslateReleaseDetail(
	detail: ReleaseDetailResponse,
): Promise<TranslationRequestResponse> {
	const originalTitle = detail.name?.trim() || detail.tag_name;
	const body = detail.body?.trim();
	const metadata = [detail.repo_full_name, detail.published_at]
		.filter((value): value is string => Boolean(value?.trim()))
		.join("\n");
	const source_blocks: TranslationSourceBlock[] = [
		{ slot: "title", text: originalTitle },
		...(body ? [{ slot: "body_markdown" as const, text: body }] : []),
		...(metadata ? [{ slot: "metadata" as const, text: metadata }] : []),
	];
	const requestItem: TranslationRequestItemInput = {
		producer_ref: `release_detail:${detail.release_id}`,
		kind: "release_detail",
		variant: "detail_card",
		entity_id: detail.release_id,
		target_lang: "zh-CN",
		max_wait_ms: 5_000,
		source_blocks,
		target_slots: ["title_zh", "body_md"],
	};
	return apiSubmitTranslationRequest({
		mode: "wait",
		item: requestItem,
	});
}
export async function apiTranslateAnnouncementDetail(
	detail: AnnouncementDetailResponse,
): Promise<TranslationRequestResponse> {
	const originalTitle =
		detail.title.trim() || `discussion:${detail.discussion_number}`;
	const body = detail.body?.trim();
	const metadata = [
		detail.repo_full_name,
		`discussion_number=${detail.discussion_number}`,
	]
		.filter((value): value is string => Boolean(value?.trim()))
		.join("\n");
	const source_blocks: TranslationSourceBlock[] = [
		{ slot: "title", text: originalTitle },
		...(body ? [{ slot: "body_markdown" as const, text: body }] : []),
		...(metadata ? [{ slot: "metadata" as const, text: metadata }] : []),
	];
	const requestItem: TranslationRequestItemInput = {
		producer_ref: `announcement_detail:${detail.discussion_key}`,
		kind: "announcement_detail",
		variant: "detail_card",
		entity_id: detail.discussion_key,
		target_lang: "zh-CN",
		max_wait_ms: 5_000,
		source_blocks,
		target_slots: ["title_zh", "body_md"],
	};
	return apiSubmitTranslationRequest({
		mode: "wait",
		item: requestItem,
	});
}
