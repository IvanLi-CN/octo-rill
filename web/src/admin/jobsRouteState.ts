export type AdminJobsPrimaryTab =
	| "realtime"
	| "scheduled"
	| "user_sync"
	| "subscriptions"
	| "llm"
	| "ai_records";

export type LlmCallRouteStatus =
	| "all"
	| "queued"
	| "running"
	| "succeeded"
	| "failed";

export type LlmCallRouteFilters = {
	status: LlmCallRouteStatus;
	model: string;
	source: string;
	requestedBy: string;
	startedFrom: string;
	startedTo: string;
	finishedFrom: string;
	finishedBefore: string;
};

export const AI_RECORD_STATUS_VALUES = [
	"not_started",
	"queued",
	"running",
	"succeeded",
	"failed",
	"missing",
	"disabled",
	"historical_unknown",
	"legacy_cached",
	"legacy_conflict",
	"deferred_provider",
	"blocked_config",
	"cancelled",
	"superseded",
	"not_applicable",
] as const;
export type AiRecordStatus = (typeof AI_RECORD_STATUS_VALUES)[number];
export type AiRecordTimePreset = "24h" | "7d" | "30d" | "custom";
export type AiRecordRouteFilters = {
	kind: "release" | "announcement" | "notification" | "brief";
	preset: AiRecordTimePreset;
	from: string;
	before: string;
	polishStatus: AiRecordStatus[];
	attemptMin: number;
	attemptMax: number | null;
};

export const DEFAULT_AI_RECORD_ROUTE_FILTERS: AiRecordRouteFilters = {
	kind: "release",
	preset: "24h",
	from: "",
	before: "",
	polishStatus: [],
	attemptMin: 0,
	attemptMax: null,
};

export type RealtimeRouteFilters = {
	status: string;
	consumerGroup: string;
};

export const DEFAULT_REALTIME_ROUTE_FILTERS: RealtimeRouteFilters = {
	status: "all",
	consumerGroup: "",
};

export function parseRealtimeRouteFilters(
	search: Pick<AdminJobsSearchInput, "rt_status" | "consumer_group">,
): RealtimeRouteFilters {
	return {
		status:
			typeof search.rt_status === "string" && search.rt_status
				? search.rt_status
				: DEFAULT_REALTIME_ROUTE_FILTERS.status,
		consumerGroup:
			typeof search.consumer_group === "string"
				? search.consumer_group
				: DEFAULT_REALTIME_ROUTE_FILTERS.consumerGroup,
	};
}

export function realtimeRouteFiltersToSearch(
	filters: RealtimeRouteFilters,
): AdminJobsSearchInput {
	return {
		rt_status:
			filters.status === DEFAULT_REALTIME_ROUTE_FILTERS.status
				? undefined
				: filters.status,
		consumer_group: filters.consumerGroup || undefined,
	};
}

export type AdminJobsSearchInput = {
	from?: string;
	rt_status?: string;
	consumer_group?: string;
	llm_status?: string;
	llm_model?: string;
	llm_source?: string;
	llm_requested_by?: string;
	llm_started_from?: string;
	llm_started_to?: string;
	llm_finished_from?: string;
	llm_finished_before?: string;
	// Legacy single-axis time range parameters. Parsed for shared-link compatibility.
	llm_time_field?: string;
	llm_time_from?: string;
	llm_time_to?: string;
	ai_attempt?: string;
	ai_llm?: string;
	ai_kind?: string;
	ai_preset?: string;
	ai_from?: string;
	ai_before?: string;
	ai_polish_status?: string;
	ai_attempt_min?: string;
	ai_attempt_max?: string;
};

export type TaskDrawerRoute = {
	taskId: string;
	llmCallId: string | null;
};

export type AiRecordDetailRoute = {
	kind: "release" | "announcement" | "notification" | "brief";
	id: string;
	attemptId?: string | null;
	llmCallId?: string | null;
};

export type AdminJobsRouteState = {
	primaryTab: AdminJobsPrimaryTab;
	taskDrawerRoute: TaskDrawerRoute | null;
	drawerFromTab: AdminJobsPrimaryTab | null;
	realtimeFilters?: RealtimeRouteFilters;
	subscriptionDetailTaskId?: string | null;
	llmCallFilters?: LlmCallRouteFilters;
	aiRecordDetailRoute?: AiRecordDetailRoute | null;
	aiRecordFilters?: AiRecordRouteFilters;
};

export const ADMIN_JOBS_BASE_PATH = "/admin/jobs";
export const ADMIN_JOBS_SCHEDULED_PATH = `${ADMIN_JOBS_BASE_PATH}/scheduled`;
export const ADMIN_JOBS_USER_SYNC_PATH = `${ADMIN_JOBS_BASE_PATH}/user-sync`;
export const ADMIN_JOBS_SUBSCRIPTIONS_PATH = `${ADMIN_JOBS_BASE_PATH}/subscriptions`;
export const ADMIN_JOBS_LLM_PATH = `${ADMIN_JOBS_BASE_PATH}/llm`;
export const ADMIN_JOBS_AI_RECORDS_PATH = `${ADMIN_JOBS_BASE_PATH}/ai-records`;
export const ADMIN_SUBSCRIPTION_SETTINGS_AUTO_OPEN_SESSION_KEY =
	"admin.jobs.subscription-settings.auto-open";

const ADMIN_JOBS_ROUTE_QUERY_KEYS = [
	"from",
	"rt_status",
	"consumer_group",
	"llm_status",
	"llm_model",
	"llm_source",
	"llm_requested_by",
	"llm_started_from",
	"llm_started_to",
	"llm_finished_from",
	"llm_finished_before",
	"llm_time_field",
	"llm_time_from",
	"llm_time_to",
	"ai_attempt",
	"ai_llm",
	"ai_kind",
	"ai_preset",
	"ai_from",
	"ai_before",
	"ai_polish_status",
	"ai_attempt_min",
	"ai_attempt_max",
] as const;
const TASK_DRAWER_ROUTE_PATTERN =
	/^\/admin\/jobs\/tasks\/([^/]+?)(?:\/llm\/([^/]+))?$/;
const SUBSCRIPTION_DETAIL_ROUTE_PATTERN =
	/^\/admin\/jobs\/subscriptions\/([^/]+?)$/;
const AI_RECORD_DETAIL_ROUTE_PATTERN =
	/^\/admin\/jobs\/ai-records\/(release|announcement|notification|brief)\/([^/]+?)$/;

function normalizePathname(pathname: string) {
	return pathname.replace(/\/+$/, "") || "/";
}

function isPrimaryTab(
	value: string | null | undefined,
): value is AdminJobsPrimaryTab {
	return (
		value === "realtime" ||
		value === "scheduled" ||
		value === "user_sync" ||
		value === "subscriptions" ||
		value === "llm" ||
		value === "ai_records"
	);
}

function normalizeLlmRouteText(value: string | null | undefined) {
	return value?.trim() ?? "";
}

function normalizeLlmRouteTimestamp(value: string | null | undefined) {
	const normalized = normalizeLlmRouteText(value);
	if (!normalized || !/\dT\d.*(?:Z|[+-]\d{2}:\d{2})$/i.test(normalized)) {
		return "";
	}
	const timestamp = Date.parse(normalized);
	return Number.isNaN(timestamp) ? "" : new Date(timestamp).toISOString();
}

function parseAiRecordStatuses(
	value: string | null | undefined,
): AiRecordStatus[] {
	if (!value) return [];
	return value
		.split(",")
		.map((item) => item.trim())
		.filter((item): item is AiRecordStatus =>
			(AI_RECORD_STATUS_VALUES as readonly string[]).includes(item),
		)
		.sort();
}

function parseAiRecordAttempt(
	value: string | null | undefined,
	fallback: number | null,
) {
	if (!value) return fallback;
	const parsed = Number(value);
	return Number.isInteger(parsed) && parsed >= 0 && parsed <= 10
		? parsed
		: fallback;
}

export function parseAiRecordRouteFilters(
	search: Pick<
		AdminJobsSearchInput,
		| "ai_kind"
		| "ai_preset"
		| "ai_from"
		| "ai_before"
		| "ai_polish_status"
		| "ai_attempt_min"
		| "ai_attempt_max"
	>,
): AiRecordRouteFilters {
	const kind =
		search.ai_kind === "announcement" ||
		search.ai_kind === "notification" ||
		search.ai_kind === "brief"
			? search.ai_kind
			: "release";
	const preset: AiRecordTimePreset =
		search.ai_preset === "7d" ||
		search.ai_preset === "30d" ||
		search.ai_preset === "custom"
			? search.ai_preset
			: "24h";
	const attemptMin = parseAiRecordAttempt(
		search.ai_attempt_min,
		DEFAULT_AI_RECORD_ROUTE_FILTERS.attemptMin,
	) as number;
	const parsedMax = parseAiRecordAttempt(
		search.ai_attempt_max,
		DEFAULT_AI_RECORD_ROUTE_FILTERS.attemptMax,
	);
	return {
		kind,
		preset,
		from: search.ai_from ?? "",
		before: search.ai_before ?? "",
		polishStatus: parseAiRecordStatuses(search.ai_polish_status),
		attemptMin,
		attemptMax:
			parsedMax !== null && parsedMax < attemptMin ? attemptMin : parsedMax,
	};
}

export function aiRecordRouteFiltersToSearch(
	filters: AiRecordRouteFilters,
): AdminJobsSearchInput {
	return {
		ai_kind: filters.kind === "release" ? undefined : filters.kind,
		ai_preset: filters.preset === "24h" ? undefined : filters.preset,
		ai_from: filters.from || undefined,
		ai_before: filters.before || undefined,
		ai_polish_status: filters.polishStatus.join(",") || undefined,
		ai_attempt_min:
			filters.attemptMin > 0 ? String(filters.attemptMin) : undefined,
		ai_attempt_max:
			filters.attemptMax === null ? undefined : String(filters.attemptMax),
	};
}

export function parseLlmCallRouteFilters(
	search: Pick<
		AdminJobsSearchInput,
		| "llm_status"
		| "llm_model"
		| "llm_source"
		| "llm_requested_by"
		| "llm_started_from"
		| "llm_started_to"
		| "llm_finished_from"
		| "llm_finished_before"
		| "llm_time_field"
		| "llm_time_from"
		| "llm_time_to"
	>,
): LlmCallRouteFilters {
	const status = search.llm_status;
	const legacyTimeFrom = normalizeLlmRouteTimestamp(search.llm_time_from);
	const legacyTimeTo = normalizeLlmRouteTimestamp(search.llm_time_to);
	const useLegacyFinishedRange = search.llm_time_field === "finished";
	return {
		status:
			status === "queued" ||
			status === "running" ||
			status === "succeeded" ||
			status === "failed"
				? status
				: "all",
		model: normalizeLlmRouteText(search.llm_model),
		source: normalizeLlmRouteText(search.llm_source),
		requestedBy: normalizeLlmRouteText(search.llm_requested_by),
		startedFrom:
			normalizeLlmRouteTimestamp(search.llm_started_from) ||
			(useLegacyFinishedRange ? "" : legacyTimeFrom),
		startedTo:
			normalizeLlmRouteTimestamp(search.llm_started_to) ||
			(useLegacyFinishedRange ? "" : legacyTimeTo),
		finishedFrom:
			normalizeLlmRouteTimestamp(search.llm_finished_from) ||
			(useLegacyFinishedRange ? legacyTimeFrom : ""),
		finishedBefore:
			normalizeLlmRouteTimestamp(search.llm_finished_before) ||
			(useLegacyFinishedRange ? legacyTimeTo : ""),
	};
}

export function llmCallRouteFiltersToSearch(
	filters: LlmCallRouteFilters,
): AdminJobsSearchInput {
	return {
		llm_status: filters.status === "all" ? undefined : filters.status,
		llm_model: filters.model || undefined,
		llm_source: filters.source || undefined,
		llm_requested_by: filters.requestedBy || undefined,
		llm_started_from: filters.startedFrom || undefined,
		llm_started_to: filters.startedTo || undefined,
		llm_finished_from: filters.finishedFrom || undefined,
		llm_finished_before: filters.finishedBefore || undefined,
		llm_time_field: undefined,
		llm_time_from: undefined,
		llm_time_to: undefined,
	};
}

export function buildAdminJobsBasePath(primaryTab: AdminJobsPrimaryTab) {
	switch (primaryTab) {
		case "scheduled":
			return ADMIN_JOBS_SCHEDULED_PATH;
		case "user_sync":
			return ADMIN_JOBS_USER_SYNC_PATH;
		case "subscriptions":
			return ADMIN_JOBS_SUBSCRIPTIONS_PATH;
		case "llm":
			return ADMIN_JOBS_LLM_PATH;
		case "ai_records":
			return ADMIN_JOBS_AI_RECORDS_PATH;
		default:
			return ADMIN_JOBS_BASE_PATH;
	}
}

export function buildAiRecordDetailPath(
	kind: AiRecordDetailRoute["kind"],
	id: string,
) {
	return `${ADMIN_JOBS_AI_RECORDS_PATH}/${kind}/${encodeURIComponent(id)}`;
}

function parseAiRecordDetailRoute(
	pathname: string,
	searchParams: URLSearchParams,
): AiRecordDetailRoute | null {
	const matched = normalizePathname(pathname).match(
		AI_RECORD_DETAIL_ROUTE_PATTERN,
	);
	if (!matched) return null;
	try {
		return {
			kind: matched[1] as AiRecordDetailRoute["kind"],
			id: decodeURIComponent(matched[2] ?? ""),
			attemptId: searchParams.get("ai_attempt") || null,
			llmCallId: searchParams.get("ai_llm") || null,
		};
	} catch {
		return null;
	}
}

export function buildTaskDrawerPath(taskId: string, llmCallId?: string | null) {
	const base = `${ADMIN_JOBS_BASE_PATH}/tasks/${encodeURIComponent(taskId)}`;
	if (!llmCallId) return base;
	return `${base}/llm/${encodeURIComponent(llmCallId)}`;
}

export function parseTaskDrawerRoute(pathname: string): TaskDrawerRoute | null {
	const normalized = normalizePathname(pathname);
	const matched = normalized.match(TASK_DRAWER_ROUTE_PATTERN);
	if (!matched) return null;
	try {
		return {
			taskId: decodeURIComponent(matched[1] ?? ""),
			llmCallId: matched[2] ? decodeURIComponent(matched[2]) : null,
		};
	} catch {
		return null;
	}
}

export function parseAdminJobsRoute(
	pathname: string,
	search: string,
): AdminJobsRouteState {
	const searchParams = new URLSearchParams(search);
	const llmCallFilters = parseLlmCallRouteFilters({
		llm_status: searchParams.get("llm_status") ?? undefined,
		llm_model: searchParams.get("llm_model") ?? undefined,
		llm_source: searchParams.get("llm_source") ?? undefined,
		llm_requested_by: searchParams.get("llm_requested_by") ?? undefined,
		llm_started_from: searchParams.get("llm_started_from") ?? undefined,
		llm_started_to: searchParams.get("llm_started_to") ?? undefined,
		llm_finished_from: searchParams.get("llm_finished_from") ?? undefined,
		llm_finished_before: searchParams.get("llm_finished_before") ?? undefined,
		llm_time_field: searchParams.get("llm_time_field") ?? undefined,
		llm_time_from: searchParams.get("llm_time_from") ?? undefined,
		llm_time_to: searchParams.get("llm_time_to") ?? undefined,
	});
	const parsedAiRecordFilters = parseAiRecordRouteFilters({
		ai_kind: searchParams.get("ai_kind") ?? undefined,
		ai_preset: searchParams.get("ai_preset") ?? undefined,
		ai_from: searchParams.get("ai_from") ?? undefined,
		ai_before: searchParams.get("ai_before") ?? undefined,
		ai_polish_status: searchParams.get("ai_polish_status") ?? undefined,
		ai_attempt_min: searchParams.get("ai_attempt_min") ?? undefined,
		ai_attempt_max: searchParams.get("ai_attempt_max") ?? undefined,
	});
	const rawDrawerFromTab = searchParams.get("from");
	const drawerFromTab = isPrimaryTab(rawDrawerFromTab)
		? rawDrawerFromTab
		: null;
	const taskDrawerRoute = parseTaskDrawerRoute(pathname);
	const aiRecordDetailRoute = parseAiRecordDetailRoute(pathname, searchParams);
	const realtimeFilters = parseRealtimeRouteFilters({
		rt_status: searchParams.get("rt_status") ?? undefined,
		consumer_group: searchParams.get("consumer_group") ?? undefined,
	});
	const aiRecordFilters = {
		...parsedAiRecordFilters,
		kind: aiRecordDetailRoute?.kind ?? parsedAiRecordFilters.kind,
	};

	if (taskDrawerRoute) {
		return {
			primaryTab: drawerFromTab ?? "realtime",
			taskDrawerRoute,
			drawerFromTab,
			subscriptionDetailTaskId: null,
			llmCallFilters,
			aiRecordFilters,
			realtimeFilters,
		};
	}
	if (aiRecordDetailRoute) {
		return {
			primaryTab: "ai_records",
			taskDrawerRoute: null,
			drawerFromTab: null,
			subscriptionDetailTaskId: null,
			llmCallFilters,
			aiRecordDetailRoute,
			aiRecordFilters,
			realtimeFilters,
		};
	}

	const normalizedPath = normalizePathname(pathname);
	const subscriptionDetailMatch = normalizedPath.match(
		SUBSCRIPTION_DETAIL_ROUTE_PATTERN,
	);
	if (subscriptionDetailMatch) {
		return {
			primaryTab: "subscriptions",
			taskDrawerRoute: null,
			drawerFromTab: null,
			subscriptionDetailTaskId: decodeURIComponent(
				subscriptionDetailMatch[1] ?? "",
			),
			llmCallFilters,
			aiRecordFilters,
			realtimeFilters,
		};
	}

	let primaryTab: AdminJobsPrimaryTab = "realtime";
	if (normalizedPath === ADMIN_JOBS_SCHEDULED_PATH) {
		primaryTab = "scheduled";
	} else if (normalizedPath === ADMIN_JOBS_USER_SYNC_PATH) {
		primaryTab = "user_sync";
	} else if (normalizedPath === ADMIN_JOBS_SUBSCRIPTIONS_PATH) {
		primaryTab = "subscriptions";
	} else if (normalizedPath === ADMIN_JOBS_LLM_PATH) {
		primaryTab = "llm";
	} else if (normalizedPath === ADMIN_JOBS_AI_RECORDS_PATH) {
		primaryTab = "ai_records";
	}

	return {
		primaryTab,
		taskDrawerRoute: null,
		drawerFromTab: null,
		subscriptionDetailTaskId: null,
		llmCallFilters,
		aiRecordDetailRoute: null,
		aiRecordFilters,
		realtimeFilters,
	};
}

export function buildAdminJobsRouteUrl(
	route: AdminJobsRouteState,
	currentSearch = "",
) {
	const searchParams = new URLSearchParams(currentSearch);
	const pathname = route.aiRecordDetailRoute
		? buildAiRecordDetailPath(
				route.aiRecordDetailRoute.kind,
				route.aiRecordDetailRoute.id,
			)
		: route.subscriptionDetailTaskId
			? `${ADMIN_JOBS_SUBSCRIPTIONS_PATH}/${encodeURIComponent(
					route.subscriptionDetailTaskId,
				)}`
			: route.taskDrawerRoute
				? buildTaskDrawerPath(
						route.taskDrawerRoute.taskId,
						route.taskDrawerRoute.llmCallId,
					)
				: buildAdminJobsBasePath(route.primaryTab);

	for (const key of ADMIN_JOBS_ROUTE_QUERY_KEYS) {
		searchParams.delete(key);
	}

	if (route.taskDrawerRoute) {
		if (route.drawerFromTab) {
			searchParams.set("from", route.drawerFromTab);
			// The drawer sits on top of a filtered list; keep that list's
			// filters in the URL so closing the drawer restores it.
			const filters =
				route.drawerFromTab === "realtime"
					? realtimeRouteFiltersToSearch(
							route.realtimeFilters ?? DEFAULT_REALTIME_ROUTE_FILTERS,
						)
					: route.drawerFromTab === "llm"
						? llmCallRouteFiltersToSearch(
								route.llmCallFilters ?? parseLlmCallRouteFilters({}),
							)
						: route.drawerFromTab === "ai_records"
							? aiRecordRouteFiltersToSearch(
									route.aiRecordFilters ?? DEFAULT_AI_RECORD_ROUTE_FILTERS,
								)
							: {};
			for (const [key, value] of Object.entries(filters)) {
				if (value) searchParams.set(key, value);
			}
		}
	} else if (route.primaryTab === "llm") {
		const filters = llmCallRouteFiltersToSearch(
			route.llmCallFilters ?? parseLlmCallRouteFilters({}),
		);
		for (const [key, value] of Object.entries(filters)) {
			if (value) searchParams.set(key, value);
		}
	} else if (route.primaryTab === "ai_records" || route.aiRecordDetailRoute) {
		const filters = aiRecordRouteFiltersToSearch(
			route.aiRecordFilters ?? DEFAULT_AI_RECORD_ROUTE_FILTERS,
		);
		for (const [key, value] of Object.entries(filters)) {
			if (value) searchParams.set(key, value);
		}
		if (route.aiRecordDetailRoute?.attemptId) {
			searchParams.set("ai_attempt", route.aiRecordDetailRoute.attemptId);
		}
		if (route.aiRecordDetailRoute?.llmCallId) {
			searchParams.set("ai_llm", route.aiRecordDetailRoute.llmCallId);
		}
	} else if (route.primaryTab === "realtime") {
		const filters = realtimeRouteFiltersToSearch(
			route.realtimeFilters ?? DEFAULT_REALTIME_ROUTE_FILTERS,
		);
		for (const [key, value] of Object.entries(filters)) {
			if (value) searchParams.set(key, value);
		}
	}

	const query = searchParams.toString();
	return `${pathname}${query ? `?${query}` : ""}`;
}

export function buildAdminJobsRouteState(input: {
	primaryTab: AdminJobsPrimaryTab;
	search: AdminJobsSearchInput;
	taskId?: string;
	llmCallId?: string;
	subscriptionDetailTaskId?: string;
	aiRecordKind?: AiRecordDetailRoute["kind"];
	aiRecordId?: string;
	aiRecordAttemptId?: string;
	aiRecordLlmCallId?: string;
}): AdminJobsRouteState {
	const drawerFromTab = isPrimaryTab(input.search.from)
		? input.search.from
		: null;
	const llmCallFilters = parseLlmCallRouteFilters(input.search);
	const aiRecordFilters = parseAiRecordRouteFilters(input.search);
	const realtimeFilters = parseRealtimeRouteFilters(input.search);

	if (input.taskId) {
		return {
			primaryTab: drawerFromTab ?? "realtime",
			taskDrawerRoute: {
				taskId: input.taskId,
				llmCallId: input.llmCallId ?? null,
			},
			drawerFromTab,
			subscriptionDetailTaskId: null,
			llmCallFilters,
			aiRecordFilters,
			realtimeFilters,
		};
	}
	if (input.aiRecordKind && input.aiRecordId) {
		return {
			primaryTab: "ai_records",
			taskDrawerRoute: null,
			drawerFromTab: null,
			subscriptionDetailTaskId: null,
			llmCallFilters,
			aiRecordFilters,
			realtimeFilters,
			aiRecordDetailRoute: {
				kind: input.aiRecordKind,
				id: input.aiRecordId,
				attemptId: input.aiRecordAttemptId ?? null,
				llmCallId: input.aiRecordLlmCallId ?? null,
			},
		};
	}

	return {
		primaryTab: input.subscriptionDetailTaskId
			? "subscriptions"
			: input.primaryTab,
		taskDrawerRoute: null,
		drawerFromTab: null,
		subscriptionDetailTaskId: input.subscriptionDetailTaskId ?? null,
		llmCallFilters,
		aiRecordFilters,
		realtimeFilters,
	};
}

export function validateAdminJobsSearch(search: Record<string, unknown>) {
	return {
		from: typeof search.from === "string" ? search.from : undefined,
		rt_status:
			typeof search.rt_status === "string" ? search.rt_status : undefined,
		consumer_group:
			typeof search.consumer_group === "string"
				? search.consumer_group
				: undefined,
		llm_status:
			typeof search.llm_status === "string" ? search.llm_status : undefined,
		llm_model:
			typeof search.llm_model === "string" ? search.llm_model : undefined,
		llm_source:
			typeof search.llm_source === "string" ? search.llm_source : undefined,
		llm_requested_by:
			typeof search.llm_requested_by === "string"
				? search.llm_requested_by
				: undefined,
		llm_started_from:
			typeof search.llm_started_from === "string"
				? search.llm_started_from
				: undefined,
		llm_started_to:
			typeof search.llm_started_to === "string"
				? search.llm_started_to
				: undefined,
		llm_finished_from:
			typeof search.llm_finished_from === "string"
				? search.llm_finished_from
				: undefined,
		llm_finished_before:
			typeof search.llm_finished_before === "string"
				? search.llm_finished_before
				: undefined,
		llm_time_field:
			typeof search.llm_time_field === "string"
				? search.llm_time_field
				: undefined,
		llm_time_from:
			typeof search.llm_time_from === "string"
				? search.llm_time_from
				: undefined,
		llm_time_to:
			typeof search.llm_time_to === "string" ? search.llm_time_to : undefined,
		ai_attempt:
			typeof search.ai_attempt === "string" ? search.ai_attempt : undefined,
		ai_llm: typeof search.ai_llm === "string" ? search.ai_llm : undefined,
		ai_kind: typeof search.ai_kind === "string" ? search.ai_kind : undefined,
		ai_preset:
			typeof search.ai_preset === "string" ? search.ai_preset : undefined,
		ai_from: typeof search.ai_from === "string" ? search.ai_from : undefined,
		ai_before:
			typeof search.ai_before === "string" ? search.ai_before : undefined,
		ai_polish_status:
			typeof search.ai_polish_status === "string"
				? search.ai_polish_status
				: undefined,
		ai_attempt_min:
			typeof search.ai_attempt_min === "string"
				? search.ai_attempt_min
				: undefined,
		ai_attempt_max:
			typeof search.ai_attempt_max === "string"
				? search.ai_attempt_max
				: undefined,
	};
}
