import {
	ArrowDown,
	ArrowLeft,
	ArrowUp,
	ChartNoAxesColumnIncreasing,
	CircleHelp,
	LayoutGrid,
	Plus,
	Search,
	Settings2,
	Trash2,
} from "lucide-react";
import {
	type FormEvent,
	useCallback,
	useEffect,
	useMemo,
	useRef,
	useState,
} from "react";

import { TaskTypeDetailSection } from "@/admin/TaskTypeDetailSection";
import { AiOperationsRecordsSection } from "@/admin/AiOperationsRecordsSection";
import { useDemoSnapshot } from "@/demo/runtime";
import { LlmActivityGrid } from "@/admin/LlmActivityGrid";
import {
	LlmCallActionsMenu,
	LlmCallContextMenu,
	type LlmCallDrilldown,
} from "@/admin/LlmCallContextMenu";
import { LlmCallFilters, type LlmStatusFilter } from "@/admin/LlmCallFilters";
import { TranslationWorkerBoard } from "@/admin/TranslationWorkerBoard";
import {
	ADMIN_JOBS_BASE_PATH,
	ADMIN_SUBSCRIPTION_SETTINGS_AUTO_OPEN_SESSION_KEY,
	DEFAULT_AI_RECORD_ROUTE_FILTERS,
	buildAdminJobsRouteUrl,
	parseLlmCallRouteFilters,
	parseAdminJobsRoute,
	type AdminJobsPrimaryTab,
	type AdminJobsRouteState,
	type LlmCallRouteFilters,
	type TranslationViewTab,
} from "@/admin/jobsRouteState";
import {
	type AdminLlmCallDetailResponse,
	type AdminLlmCallItem,
	type AdminLlmCallStreamEvent,
	type AdminLlmActivityResponse,
	type AdminLlmSchedulerStatusResponse,
	type AdminJobsOverviewResponse,
	type AdminJobsStreamEvent,
	type AdminBusinessOutcome,
	type AdminRealtimeTaskDetailResponse,
	type AdminRealtimeTaskItem,
	type AdminSubscriptionRunItem,
	type AdminTaskEventItem,
	type AdminTranslationBatchDetailResponse,
	type AdminTranslationStreamEvent,
	type AdminTranslationAttemptEvent,
	type AdminTranslationBatchListItem,
	type AdminTranslationRequestDetailResponse,
	type AdminTranslationRequestListItem,
	type AdminTranslationStatusResponse,
	type AdminSyncRuntimeConfigResponse,
	type AdminWebhookPushRuntimeConfigResponse,
	type AdminSyncSubscriptionsDiagnostics,
	type SyncAutoFetchTaskItem,
	type LocalUserId,
	ApiError,
	apiCancelAdminRealtimeTask,
	apiGetAdminSyncRuntimeConfig,
	apiGetAdminWebhookPushRuntimeConfig,
	apiGetAdminLlmCallDetail,
	apiGetAdminLlmActivity,
	apiGetAdminLlmCalls,
	apiGetAdminLlmSchedulerStatus,
	apiGetAdminJobsOverview,
	apiGetAdminRealtimeTaskDetail,
	apiGetAdminPlanTasks,
	apiGetAdminRealtimeTasks,
	apiTriggerAdminPlanTask,
	type AdminPlanTaskType,
	apiGetAdminSubscriptionRuns,
	apiGetAdminTranslationBatchDetail,
	apiGetAdminTranslationBatches,
	apiGetAdminTranslationAttemptEvents,
	apiGetAdminTranslationRequestDetail,
	apiGetAdminTranslationRequests,
	apiGetAdminTranslationStatus,
	apiOpenAdminJobsEventsStream,
	apiPatchAdminLlmRuntimeConfig,
	apiPatchAdminSyncRuntimeConfig,
	apiPatchAdminWebhookPushRuntimeConfig,
	apiPatchAdminTranslationRuntimeConfig,
	apiRetryAdminRealtimeTask,
} from "@/api";
import { PlanTaskColumn } from "./PlanTaskColumn";
import {
	PLAN_TASK_RUN_RENDERERS,
	parsePlanTaskResult,
} from "./planTaskRenderers";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
	Dialog,
	DialogContent,
	DialogDescription,
	DialogFooter,
	DialogHeader,
	DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
	Select,
	SelectContent,
	SelectItem,
	SelectTrigger,
	SelectValue,
} from "@/components/ui/select";
import {
	Sheet,
	SheetContent,
	SheetDescription,
	SheetHeader,
	SheetTitle,
	SheetTrigger,
} from "@/components/ui/sheet";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
	Table,
	TableBody,
	TableCell,
	TableHead,
	TableHeader,
	TableRow,
} from "@/components/ui/table";
import {
	Tooltip,
	TooltipContent,
	TooltipTrigger,
} from "@/components/ui/tooltip";
import {
	ListBlockingErrorState,
	ListEmptyState,
	ListInlineError,
	ListRefreshingNotice,
	ListSurfaceShell,
} from "@/components/feedback/listSurface";
import { useListSurfaceState } from "@/hooks/useListSurfaceState";

const HM_FORMATTER = new Intl.DateTimeFormat(undefined, {
	hour: "2-digit",
	minute: "2-digit",
	hour12: false,
});

const DATETIME_FORMATTER = new Intl.DateTimeFormat(undefined, {
	month: "2-digit",
	day: "2-digit",
	hour: "2-digit",
	minute: "2-digit",
	second: "2-digit",
	hour12: false,
});
const NUMBER_FORMATTER = new Intl.NumberFormat();
const SYNC_AUTO_FETCH_INTERVAL_MIN = 1;
const SYNC_AUTO_FETCH_INTERVAL_MAX = 120;
const SYNC_AUTO_FETCH_INTERVAL_MARKS = [1, 5, 10, 15, 30, 60, 120];
const STAR_SYNC_FULL_SWEEP_INTERVAL_MIN = 60;
const STAR_SYNC_FULL_SWEEP_INTERVAL_MAX = 10_080;
const STAR_SYNC_FULL_SWEEP_INTERVAL_MARKS = [60, 360, 1_440, 4_320, 10_080];
const RETRY_RECENT_FAILURES_INTERVAL_DEFAULT = 10;
const REPO_RELEASE_WORKER_MIN = 1;
const REPO_RELEASE_WORKER_MAX = 32;
const REPO_RELEASE_WORKER_MARKS = [1, 5, 10, 16, 24, 32];
const REPO_REFRESH_SYSTEM_BUDGET_MIN = 1;
const REPO_REFRESH_SYSTEM_BUDGET_MAX = 20000;
const DAILY_BRIEF_SCHEDULE_OPTIONS = Array.from(
	{ length: 24 },
	(_, hour) => `${String(hour).padStart(2, "0")}:00`,
);
let llmModelInputIdCounter = 0;

type LlmModelInputRow = {
	id: string;
	value: string;
};

function formatLocalHm(value: string | null | undefined) {
	if (!value) return "-";
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) {
		return "-";
	}
	return HM_FORMATTER.format(parsed);
}

function formatLocalDateTime(value: string | null | undefined) {
	if (!value) return "-";
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) {
		return "-";
	}
	return DATETIME_FORMATTER.format(parsed);
}

function formatCount(value: number | null | undefined) {
	if (typeof value !== "number") return "-";
	return NUMBER_FORMATTER.format(value);
}

function formatDurationMs(value: number | null | undefined) {
	if (typeof value !== "number") return "-";
	if (value < 1000) return `${value}ms`;
	return `${(value / 1000).toFixed(2)}s`;
}

function formatElapsedDurationMs(value: number | null | undefined) {
	if (typeof value !== "number") return "-";
	if (value < 1000) return `${value}ms`;
	const totalSeconds = Math.round(value / 1000);
	if (totalSeconds < 60) return `${(value / 1000).toFixed(2)}s`;
	const totalMinutes = Math.floor(totalSeconds / 60);
	const seconds = totalSeconds % 60;
	if (totalMinutes < 60) {
		return seconds === 0
			? `${totalMinutes} 分钟`
			: `${totalMinutes} 分 ${seconds} 秒`;
	}
	const hours = Math.floor(totalMinutes / 60);
	const minutes = totalMinutes % 60;
	return minutes === 0 ? `${hours} 小时` : `${hours} 小时 ${minutes} 分`;
}

function parsePositiveIntegerInput(value: string) {
	if (!/^\d+$/.test(value.trim())) {
		return null;
	}
	const parsed = Number(value);
	if (!Number.isSafeInteger(parsed) || parsed <= 0) {
		return null;
	}
	return parsed;
}

function parseBoundedIntegerInput(value: string, min: number, max: number) {
	const parsed = parsePositiveIntegerInput(value);
	if (parsed === null || parsed < min || parsed > max) {
		return null;
	}
	return parsed;
}

function clampSyncAutoFetchInterval(value: number) {
	if (!Number.isFinite(value)) return 60;
	return Math.min(
		SYNC_AUTO_FETCH_INTERVAL_MAX,
		Math.max(SYNC_AUTO_FETCH_INTERVAL_MIN, Math.round(value)),
	);
}

function syncIntervalToSliderPosition(value: number) {
	const clamped = clampSyncAutoFetchInterval(value);
	const minLog = Math.log(SYNC_AUTO_FETCH_INTERVAL_MIN);
	const maxLog = Math.log(SYNC_AUTO_FETCH_INTERVAL_MAX);
	return Math.round(((Math.log(clamped) - minLog) / (maxLog - minLog)) * 100);
}

function syncSliderPositionToInterval(position: number) {
	const normalized = Math.min(100, Math.max(0, position)) / 100;
	const minLog = Math.log(SYNC_AUTO_FETCH_INTERVAL_MIN);
	const maxLog = Math.log(SYNC_AUTO_FETCH_INTERVAL_MAX);
	return clampSyncAutoFetchInterval(
		Math.exp(minLog + normalized * (maxLog - minLog)),
	);
}

function syncIntervalMarkPosition(value: number) {
	return `${syncIntervalToSliderPosition(value)}%`;
}

function clampStarSyncFullSweepInterval(value: number) {
	if (!Number.isFinite(value)) return 1_440;
	return Math.min(
		STAR_SYNC_FULL_SWEEP_INTERVAL_MAX,
		Math.max(STAR_SYNC_FULL_SWEEP_INTERVAL_MIN, Math.round(value)),
	);
}

function starSyncFullSweepToSliderPosition(value: number) {
	const clamped = clampStarSyncFullSweepInterval(value);
	const minLog = Math.log(STAR_SYNC_FULL_SWEEP_INTERVAL_MIN);
	const maxLog = Math.log(STAR_SYNC_FULL_SWEEP_INTERVAL_MAX);
	return Math.round(((Math.log(clamped) - minLog) / (maxLog - minLog)) * 100);
}

function starSyncSliderPositionToFullSweep(position: number) {
	const normalized = Math.min(100, Math.max(0, position)) / 100;
	const minLog = Math.log(STAR_SYNC_FULL_SWEEP_INTERVAL_MIN);
	const maxLog = Math.log(STAR_SYNC_FULL_SWEEP_INTERVAL_MAX);
	return clampStarSyncFullSweepInterval(
		Math.round(Math.exp(minLog + normalized * (maxLog - minLog)) / 60) * 60,
	);
}

function starSyncFullSweepMarkPosition(value: number) {
	return `${starSyncFullSweepToSliderPosition(value)}%`;
}

function formatStarSyncFullSweepInterval(value: number) {
	if (value % 1_440 === 0) return `${value / 1_440} 天`;
	if (value % 60 === 0) return `${value / 60} 小时`;
	return `${value} 分钟`;
}

function SyncTaskDurationButton(props: {
	task: SyncAutoFetchTaskItem;
	disabled: boolean;
	onOpen: (taskId: string) => void;
}) {
	const { task, disabled, onOpen } = props;
	const displayStatus = task.skipped ? "skipped" : task.status;
	return (
		<button
			type="button"
			disabled={disabled}
			onClick={() => onOpen(task.id)}
			className="group flex min-h-14 w-full items-center justify-between gap-3 rounded-lg border bg-card/70 px-3 py-2 text-left transition-colors hover:bg-card/90 disabled:pointer-events-none disabled:opacity-60"
			aria-label={`查看定时拉取任务 ${task.id} 详情`}
		>
			<span className="min-w-0">
				<span className="block text-xs font-medium">
					{taskTypeLabel(task.task_type)}
				</span>
				<span className="mt-0.5 block truncate font-mono text-[11px] text-muted-foreground">
					{task.id}
				</span>
				<span className="mt-1 block text-xs text-muted-foreground">
					{taskStatusLabel(displayStatus)} · 链路完成{" "}
					{formatLocalDateTime(task.finished_at)}
				</span>
			</span>
			<span className="shrink-0 rounded-md border bg-background px-2.5 py-1 font-mono text-xs font-semibold">
				{formatElapsedDurationMs(task.duration_ms)}
			</span>
		</button>
	);
}

function formatModelInputLimitSource(source: string | null | undefined) {
	switch (source) {
		case "admin_override":
			return "后台覆盖";
		case "synced_catalog":
			return "同步模型目录";
		case "builtin_catalog":
			return "内置模型目录";
		case "unknown_fallback":
			return "默认兜底";
		default:
			return source ?? "-";
	}
}

function normalizeLlmModelsForInput(models: string[]) {
	const normalized: string[] = [];
	for (const model of models) {
		const trimmed = model.trim();
		if (!trimmed) continue;
		if (normalized.includes(trimmed)) continue;
		normalized.push(trimmed);
	}
	return normalized;
}

function llmModelsValidationError(models: string[]) {
	const hasBlank = models.some((model) => model.trim().length === 0);
	if (hasBlank) {
		return "模型列表不能包含空白项。";
	}
	const normalized = normalizeLlmModelsForInput(models);
	if (normalized.length === 0) {
		return "至少需要保留一个模型。";
	}
	if (normalized.length !== models.length) {
		return "模型列表不能包含重复项。";
	}
	return null;
}

function createLlmModelInputRow(value = ""): LlmModelInputRow {
	llmModelInputIdCounter += 1;
	return {
		id: `llm-model-row-${llmModelInputIdCounter}`,
		value,
	};
}

function formatTranslationWorkerBoardDescription(
	generalWorkerConcurrency: number | null | undefined,
	dedicatedWorkerConcurrency: number | null | undefined,
) {
	if (
		typeof generalWorkerConcurrency !== "number" ||
		typeof dedicatedWorkerConcurrency !== "number"
	) {
		return "当前展示翻译工作者的实时槽位状态。";
	}
	return `目标配置为 ${generalWorkerConcurrency} 个通用 worker 与 ${dedicatedWorkerConcurrency} 个用户专用 worker；下方展示实时槽位状态。`;
}

function localInputToUtc(value: string) {
	if (!value) return "";
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) return "";
	return parsed.toISOString();
}

function utcToLocalInput(value: string) {
	if (!value) return "";
	const parsed = new Date(value);
	if (Number.isNaN(parsed.getTime())) return "";
	const offset = parsed.getTimezoneOffset() * 60_000;
	return new Date(parsed.getTime() - offset).toISOString().slice(0, 16);
}

type LlmConversationMessage = {
	role: string;
	content: string;
};
type LlmConversationTimelineItem = {
	key: string;
	turn: number;
	source: "input" | "output";
	role: string;
	content: string;
};

function normalizeLlmMessageContent(raw: unknown): string {
	if (typeof raw === "string") {
		return raw;
	}
	if (Array.isArray(raw)) {
		return raw
			.map((item) => {
				if (typeof item === "string") return item;
				if (item && typeof item === "object" && "text" in item) {
					const text = (item as { text?: unknown }).text;
					return typeof text === "string" ? text : "";
				}
				return "";
			})
			.filter(Boolean)
			.join("\n");
	}
	return "";
}

function parseLlmConversationMessages(
	raw: string | null | undefined,
): LlmConversationMessage[] {
	if (!raw) return [];
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (!Array.isArray(parsed)) return [];
		return parsed
			.map((item) => {
				if (!item || typeof item !== "object") return null;
				const roleRaw = (item as { role?: unknown }).role;
				const contentRaw = (item as { content?: unknown }).content;
				const role = typeof roleRaw === "string" ? roleRaw : "unknown";
				const content = normalizeLlmMessageContent(contentRaw);
				if (!content) return null;
				return { role, content };
			})
			.filter((item): item is LlmConversationMessage => item !== null);
	} catch {
		return [];
	}
}

function llmRoleLabel(role: string) {
	switch (role) {
		case "system":
			return "系统";
		case "user":
			return "用户";
		case "assistant":
			return "助手";
		case "tool":
			return "工具";
		case "input":
			return "输入文本";
		default:
			return role;
	}
}

type LlmRoleTone = {
	containerClass: string;
	badgeClass: string;
};

function llmRoleTone(role: string, isAssistantOutput: boolean): LlmRoleTone {
	if (isAssistantOutput) {
		return {
			containerClass:
				"border-primary/35 bg-primary/5 dark:border-primary/40 dark:bg-primary/10",
			badgeClass:
				"border-primary/35 bg-primary/10 text-primary dark:border-primary/40 dark:bg-primary/20 dark:text-primary-foreground",
		};
	}
	switch (role) {
		case "system":
			return {
				containerClass:
					"border-zinc-300/80 bg-zinc-50/80 dark:border-zinc-600/60 dark:bg-zinc-900/40",
				badgeClass:
					"border-zinc-300/90 bg-zinc-100 text-zinc-700 dark:border-zinc-500/70 dark:bg-zinc-800/70 dark:text-zinc-100",
			};
		case "user":
		case "input":
			return {
				containerClass:
					"border-border/80 bg-background/70 dark:border-border/80 dark:bg-background/30",
				badgeClass:
					"border-border bg-muted text-muted-foreground dark:border-border/80 dark:bg-muted/50 dark:text-foreground",
			};
		case "tool":
			return {
				containerClass:
					"border-border/80 bg-muted/50 dark:border-border/80 dark:bg-muted/30",
				badgeClass:
					"border-border bg-muted text-muted-foreground dark:border-border/80 dark:bg-muted/50 dark:text-foreground",
			};
		default:
			return {
				containerClass: "border-border/80 bg-card/80",
				badgeClass: "border-border bg-muted text-foreground",
			};
	}
}

function LlmCallDetailSection(props: {
	detail: AdminLlmCallDetailResponse;
	onOpenParentTask: (taskId: string | null) => void;
}) {
	const { detail, onOpenParentTask } = props;
	const attemptHistory = detail.attempt_history ?? [];
	const llmInputMessages = useMemo(() => {
		const parsed = parseLlmConversationMessages(detail.input_messages_json);
		if (parsed.length > 0) return parsed;
		if (detail.prompt_text.trim()) {
			return [{ role: "input", content: detail.prompt_text }];
		}
		return [];
	}, [detail.input_messages_json, detail.prompt_text]);
	const llmOutputMessages = useMemo(() => {
		const parsed = parseLlmConversationMessages(detail.output_messages_json);
		if (parsed.length > 0) return parsed;
		if (detail.response_text?.trim()) {
			return [{ role: "assistant", content: detail.response_text }];
		}
		return [];
	}, [detail.output_messages_json, detail.response_text]);
	const llmConversationTimeline = useMemo<LlmConversationTimelineItem[]>(() => {
		const timeline: LlmConversationTimelineItem[] = [];
		const turnCount = Math.max(
			llmInputMessages.length,
			llmOutputMessages.length,
		);
		for (let index = 0; index < turnCount; index += 1) {
			const turn = index + 1;
			const inputMessage = llmInputMessages[index];
			if (inputMessage) {
				timeline.push({
					key: `input-${turn}-${inputMessage.role}`,
					turn,
					source: "input",
					role: inputMessage.role,
					content: inputMessage.content,
				});
			}
			const outputMessage = llmOutputMessages[index];
			if (outputMessage) {
				timeline.push({
					key: `output-${turn}-${outputMessage.role}`,
					turn,
					source: "output",
					role: outputMessage.role,
					content: outputMessage.content,
				});
			}
		}
		return timeline;
	}, [llmInputMessages, llmOutputMessages]);
	const llmConversationTurnCount = useMemo(
		() =>
			llmConversationTimeline.reduce(
				(maxTurn, item) => Math.max(maxTurn, item.turn),
				0,
			),
		[llmConversationTimeline],
	);
	const llmAssistantMessageCount = useMemo(
		() =>
			llmConversationTimeline.filter((item) => item.role === "assistant")
				.length,
		[llmConversationTimeline],
	);
	const lastAssistantTimelineIndex = useMemo(() => {
		for (
			let index = llmConversationTimeline.length - 1;
			index >= 0;
			index -= 1
		) {
			if (llmConversationTimeline[index]?.role === "assistant") {
				return index;
			}
		}
		return -1;
	}, [llmConversationTimeline]);

	return (
		<>
			<div className="mt-4 grid gap-2 md:grid-cols-2">
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">状态 / 模型</p>
					<p className="mt-1 font-medium">
						{taskStatusLabel(detail.status)} · {detail.model}
					</p>
				</div>
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">用户 / 父任务</p>
					<p className="mt-1 font-medium">用户 #{detail.requested_by ?? "-"}</p>
					<p className="text-muted-foreground mt-1 text-xs">
						父任务 {detail.parent_task_id ?? "-"}
					</p>
				</div>
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">耗时 / 尝试</p>
					<p className="mt-1 font-medium">
						{formatDurationMs(detail.duration_ms)} /{" "}
						{formatCount(detail.attempt_count)}
					</p>
				</div>
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">
						Token（输入 / 输出 / 缓存）
					</p>
					<p className="mt-1 font-medium">
						{formatCount(detail.input_tokens)} /{" "}
						{formatCount(detail.output_tokens)} /{" "}
						{formatCount(detail.cached_input_tokens)}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						总计 {formatCount(detail.total_tokens)}
					</p>
				</div>
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">创建 / 完成</p>
					<p className="mt-1 font-medium">
						{formatLocalDateTime(detail.created_at)}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						完成 {formatLocalDateTime(detail.finished_at)}
					</p>
				</div>
				<div className="rounded-lg border p-3">
					<p className="text-muted-foreground text-xs">失败与最终路由</p>
					<p className="mt-1 font-medium">
						{llmFailureClassLabel(detail.failure_class)}
						<span className="text-muted-foreground ml-2 text-xs font-normal">
							最终模型 {detail.final_model ?? detail.model}
						</span>
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						回退 {formatCount(detail.fallback_count)} 次 · 恢复{" "}
						{formatCount(detail.recovery_attempt_count)} 次
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						下次恢复 {formatLocalDateTime(detail.retry_scheduled_at)}
					</p>
				</div>
			</div>

			<div className="mt-3 rounded-lg border p-3">
				<div className="flex items-center justify-between gap-2">
					<p className="text-muted-foreground text-xs">尝试历史</p>
					<span className="text-muted-foreground text-[11px]">
						{formatCount(attemptHistory.length)} 条安全审计记录
					</span>
				</div>
				{attemptHistory.length === 0 ? (
					<p className="text-muted-foreground mt-2 text-xs">暂无尝试记录。</p>
				) : (
					<div className="mt-2 space-y-1.5">
						{attemptHistory.map((event, index) => (
							<div
								key={`${event.created_at}-${event.event_type}-${index}`}
								className="bg-muted/30 flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md border px-2 py-1.5 text-[11px]"
							>
								<span className="font-medium">{event.event_type}</span>
								<span className="text-muted-foreground">
									{event.model ?? "-"} · 第 {formatCount(event.attempt)} 次
								</span>
								{event.failure_class ? (
									<span className="text-destructive">
										{llmFailureClassLabel(event.failure_class)}
									</span>
								) : null}
								{event.to_model ? (
									<span className="text-muted-foreground">
										→ {event.to_model}
									</span>
								) : null}
								<span className="text-muted-foreground ml-auto">
									{formatLocalDateTime(event.created_at)}
								</span>
							</div>
						))}
					</div>
				)}
			</div>

			<div className="mt-3 flex flex-wrap gap-2">
				<Button
					variant="outline"
					disabled={!detail.parent_task_id}
					onClick={() => void onOpenParentTask(detail.parent_task_id)}
				>
					查看父任务
				</Button>
			</div>

			<div className="mt-4 space-y-3 border-t pt-4">
				<div>
					<p className="text-muted-foreground text-xs">Conversation Timeline</p>
					{llmConversationTimeline.length === 0 ? (
						<pre className="bg-muted/40 mt-1 max-h-[24vh] overflow-auto rounded-md border p-2 text-[11px] whitespace-pre-wrap break-all">
							-
						</pre>
					) : (
						<div className="bg-muted/20 mt-1 rounded-xl border">
							<div className="border-b px-3 py-2">
								<div className="flex flex-wrap items-center justify-between gap-2">
									<p className="text-muted-foreground text-[11px] font-medium">
										多轮消息
									</p>
									<div className="flex flex-wrap items-center gap-1 text-[10px]">
										<span className="bg-background text-muted-foreground inline-flex items-center rounded-full border px-2 py-0.5">
											消息 {formatCount(llmConversationTimeline.length)}
										</span>
										<span className="bg-background text-muted-foreground inline-flex items-center rounded-full border px-2 py-0.5">
											轮次 {formatCount(llmConversationTurnCount)}
										</span>
										<span className="bg-background text-muted-foreground inline-flex items-center rounded-full border px-2 py-0.5">
											助手 {formatCount(llmAssistantMessageCount)}
										</span>
									</div>
								</div>
							</div>
							<div className="max-h-[31vh] space-y-2.5 overflow-auto px-3 py-3 pr-2">
								{llmConversationTimeline.map((message, index) => {
									const isAssistantOutput =
										message.source === "output" && message.role === "assistant";
									const showAnswerLatency =
										index === lastAssistantTimelineIndex;
									const tone = llmRoleTone(message.role, isAssistantOutput);
									return (
										<div
											key={message.key}
											className={`flex ${
												isAssistantOutput
													? "justify-end pl-5"
													: "justify-start pr-5"
											}`}
										>
											<article
												className={`w-full max-w-[95%] rounded-2xl border px-3.5 py-2.5 shadow-sm ${tone.containerClass}`}
											>
												<div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px]">
													<span
														className={`inline-flex items-center rounded-md border px-1.5 py-0.5 font-semibold ${tone.badgeClass}`}
													>
														{llmRoleLabel(message.role)}
													</span>
													<span className="text-muted-foreground">
														第 {formatCount(message.turn)} 轮
													</span>
													{showAnswerLatency ? (
														<span className="text-muted-foreground ml-auto text-[10px] font-medium">
															等待 {formatDurationMs(detail.scheduler_wait_ms)}{" "}
															· 首字{" "}
															{formatDurationMs(detail.first_token_wait_ms)}
														</span>
													) : null}
												</div>
												<div className="mt-1.5 text-[13px] leading-5 whitespace-pre-wrap break-words">
													{message.content}
												</div>
											</article>
										</div>
									);
								})}
							</div>
						</div>
					)}
				</div>
				{llmConversationTimeline.length === 0 ? (
					<>
						<div>
							<p className="text-muted-foreground text-xs">Input Messages</p>
							<pre className="bg-muted/40 mt-1 max-h-[18vh] overflow-auto rounded-md border p-2 text-[11px] whitespace-pre-wrap break-all">
								{detail.prompt_text || "-"}
							</pre>
						</div>
						<div>
							<p className="text-muted-foreground text-xs">Output Messages</p>
							<pre className="bg-muted/40 mt-1 max-h-[18vh] overflow-auto rounded-md border p-2 text-[11px] whitespace-pre-wrap break-all">
								{detail.response_text ?? "-"}
							</pre>
						</div>
					</>
				) : null}
				<div>
					<p className="text-muted-foreground text-xs">Error</p>
					<pre className="bg-muted/40 mt-1 max-h-[12vh] overflow-auto rounded-md border p-2 text-[11px] whitespace-pre-wrap break-all">
						{detail.error_text ?? "-"}
					</pre>
				</div>
			</div>
		</>
	);
}

function normalizeErrorMessage(err: unknown) {
	if (err instanceof ApiError) {
		switch (err.code) {
			case "forbidden_admin_only":
				return "当前账号没有管理员权限。";
			case "not_found":
				return "目标任务不存在。";
			case "invalid_task_state":
				return "当前任务状态不允许执行该操作。";
			default:
				return err.message;
		}
	}
	return err instanceof Error ? err.message : String(err);
}

function taskStatusLabel(status: string) {
	switch (status) {
		case "queued":
			return "排队中";
		case "running":
			return "运行中";
		case "succeeded":
			return "成功";
		case "failed":
			return "失败";
		case "canceled":
			return "已取消";
		case "cancelled":
			return "已取消";
		case "skipped":
			return "已跳过";
		default:
			return status;
	}
}

function llmFailureClassLabel(failureClass: string | null | undefined) {
	switch (failureClass) {
		case "empty_content":
			return "空内容";
		case "transient":
			return "瞬态故障";
		case "rate_limited":
			return "限流";
		case "configuration":
			return "配置或请求错误";
		default:
			return failureClass ?? "-";
	}
}

type TaskStatusTone = {
	cardAccentClass: string;
	badgeClass: string;
	dotClass: string;
};

function llmCallStatusSortOrder(status: string) {
	switch (status) {
		case "running":
			return 0;
		case "queued":
			return 1;
		default:
			return 2;
	}
}

function llmCallCreatedAtSortKey(createdAt: string) {
	const timestamp = Date.parse(createdAt);
	return Number.isNaN(timestamp) ? Number.MIN_SAFE_INTEGER : timestamp;
}

function sortLlmCallsForDisplay(calls: AdminLlmCallItem[]) {
	return [...calls].sort((left, right) => {
		const statusDiff =
			llmCallStatusSortOrder(left.status) -
			llmCallStatusSortOrder(right.status);
		if (statusDiff !== 0) {
			return statusDiff;
		}

		const createdDiff =
			llmCallCreatedAtSortKey(right.created_at) -
			llmCallCreatedAtSortKey(left.created_at);
		if (createdDiff !== 0) {
			return createdDiff;
		}

		const createdAtDiff = right.created_at.localeCompare(left.created_at);
		if (createdAtDiff !== 0) {
			return createdAtDiff;
		}

		return right.id.localeCompare(left.id);
	});
}

function taskStatusTone(status: string): TaskStatusTone {
	switch (status) {
		case "queued":
			return {
				cardAccentClass: "border-amber-500/45",
				badgeClass:
					"border-amber-300 bg-amber-100/90 text-amber-900 dark:border-amber-500/60 dark:bg-amber-500/20 dark:text-amber-100",
				dotClass: "bg-amber-500",
			};
		case "running":
			return {
				cardAccentClass: "border-sky-500/45",
				badgeClass:
					"border-sky-300 bg-sky-100/90 text-sky-900 dark:border-sky-500/60 dark:bg-sky-500/20 dark:text-sky-100",
				dotClass: "bg-sky-500",
			};
		case "succeeded":
			return {
				cardAccentClass: "border-emerald-500/45",
				badgeClass:
					"border-emerald-300 bg-emerald-100/90 text-emerald-900 dark:border-emerald-500/60 dark:bg-emerald-500/20 dark:text-emerald-100",
				dotClass: "bg-emerald-500",
			};
		case "failed":
			return {
				cardAccentClass: "border-red-500/45",
				badgeClass:
					"border-red-300 bg-red-100/90 text-red-900 dark:border-red-500/60 dark:bg-red-500/20 dark:text-red-100",
				dotClass: "bg-red-500",
			};
		case "canceled":
			return {
				cardAccentClass: "border-slate-500/45",
				badgeClass:
					"border-slate-300 bg-slate-100/90 text-slate-900 dark:border-slate-500/60 dark:bg-slate-500/20 dark:text-slate-100",
				dotClass: "bg-slate-500",
			};
		case "cancelled":
			return {
				cardAccentClass: "border-slate-500/45",
				badgeClass:
					"border-slate-300 bg-slate-100/90 text-slate-900 dark:border-slate-500/60 dark:bg-slate-500/20 dark:text-slate-100",
				dotClass: "bg-slate-500",
			};
		case "skipped":
			return {
				cardAccentClass: "border-zinc-500/45",
				badgeClass:
					"border-zinc-300 bg-zinc-100/90 text-zinc-900 dark:border-zinc-500/60 dark:bg-zinc-500/20 dark:text-zinc-100",
				dotClass: "bg-zinc-500",
			};
		default:
			return {
				cardAccentClass: "border-border",
				badgeClass:
					"border-border bg-muted/60 text-foreground dark:border-border dark:bg-muted/50 dark:text-foreground",
				dotClass: "bg-muted-foreground",
			};
	}
}

function realtimeTaskDisplayStatus(task: AdminRealtimeTaskItem) {
	return (task.task_type === "sync.subscriptions" ||
		task.task_type === "retry.recent_failures") &&
		task.skipped
		? "skipped"
		: task.status;
}

type BadgeTone = Pick<TaskStatusTone, "badgeClass" | "dotClass">;

const REALTIME_STATUS_FILTER_OPTIONS: Array<{
	value: RealtimeStatusFilter;
	label: string;
}> = [
	{ value: "all", label: "状态：全部" },
	{ value: "queued", label: "状态：排队" },
	{ value: "running", label: "状态：运行中" },
	{ value: "failed", label: "状态：失败" },
	{ value: "succeeded", label: "状态：成功" },
	{ value: "canceled", label: "状态：取消" },
];

function streamStatusTone(
	status: "connecting" | "connected" | "reconnecting",
): BadgeTone {
	switch (status) {
		case "connected":
			return {
				badgeClass:
					"border-emerald-300 bg-emerald-100/80 text-emerald-900 dark:border-emerald-500/60 dark:bg-emerald-500/20 dark:text-emerald-100",
				dotClass: "bg-emerald-500",
			};
		case "reconnecting":
			return {
				badgeClass:
					"border-amber-300 bg-amber-100/80 text-amber-900 dark:border-amber-500/60 dark:bg-amber-500/20 dark:text-amber-100",
				dotClass: "bg-amber-500",
			};
		default:
			return {
				badgeClass:
					"border-sky-300 bg-sky-100/80 text-sky-900 dark:border-sky-500/60 dark:bg-sky-500/20 dark:text-sky-100",
				dotClass: "bg-sky-500",
			};
	}
}

function StatusBadge(props: {
	label: string;
	tone: BadgeTone;
	className?: string;
}) {
	const { label, tone, className } = props;
	return (
		<Badge
			variant="outline"
			className={`gap-1.5 border px-2 py-0.5 text-[11px] font-semibold tracking-wide ${tone.badgeClass}${className ? ` ${className}` : ""}`}
		>
			<span className={`size-1.5 rounded-full ${tone.dotClass}`} />
			{label}
		</Badge>
	);
}

function FlagBadge(props: { label: string; className: string }) {
	const { label, className } = props;
	return (
		<Badge
			variant="outline"
			className={`border px-2 py-0.5 text-[11px] font-medium ${className}`}
		>
			{label}
		</Badge>
	);
}

function FilterSelect<T extends string>(props: {
	value: T;
	onValueChange: (value: T) => void;
	options: Array<{ value: T; label: string }>;
	placeholder: string;
	ariaLabel: string;
	className?: string;
}) {
	const { value, onValueChange, options, placeholder, ariaLabel, className } =
		props;
	return (
		<Select
			value={value}
			onValueChange={(nextValue) => onValueChange(nextValue as T)}
		>
			<SelectTrigger className={className ?? "w-full"} aria-label={ariaLabel}>
				<SelectValue placeholder={placeholder} />
			</SelectTrigger>
			<SelectContent>
				{options.map((option) => (
					<SelectItem key={option.value} value={option.value}>
						{option.label}
					</SelectItem>
				))}
			</SelectContent>
		</Select>
	);
}

function LoadingMessage(props: { children: string }) {
	return (
		<p className="text-muted-foreground inline-flex items-center gap-2 text-sm">
			<span className="size-3 animate-spin rounded-full border-2 border-muted-foreground/35 border-t-muted-foreground" />
			{props.children}
		</p>
	);
}

function CardListSkeleton(props: { count?: number; itemClassName?: string }) {
	const { count = 3, itemClassName = "h-28" } = props;
	return (
		<div className="space-y-2">
			{Array.from({ length: count }, (_, index) => (
				<div
					key={`card-list-skeleton-${index + 1}`}
					className={`animate-pulse rounded-lg border bg-muted/40 ${itemClassName}`}
				/>
			))}
		</div>
	);
}

function TranslationTableSkeleton() {
	return (
		<div className="rounded-lg border">
			<div className="grid grid-cols-[18%_16%_10%_17%_13%_13%_11%_88px] gap-0 border-b bg-muted/35 px-3 py-3">
				{Array.from({ length: 8 }, (_, index) => (
					<div
						key={`translation-table-head-skeleton-${index + 1}`}
						className="h-4 animate-pulse rounded-full bg-muted"
					/>
				))}
			</div>
			<div className="space-y-0">
				{Array.from({ length: 4 }, (_, rowIndex) => (
					<div
						key={`translation-table-row-skeleton-${rowIndex + 1}`}
						className="grid grid-cols-[18%_16%_10%_17%_13%_13%_11%_88px] gap-3 border-b px-3 py-4 last:border-b-0"
					>
						{Array.from({ length: 8 }, (_, cellIndex) => (
							<div
								key={`translation-table-cell-skeleton-${rowIndex + 1}-${cellIndex + 1}`}
								className="space-y-2"
							>
								<div className="h-4 animate-pulse rounded-full bg-muted" />
								<div className="h-3 w-4/5 animate-pulse rounded-full bg-muted/80" />
							</div>
						))}
					</div>
				))}
			</div>
		</div>
	);
}

function taskTypeLabel(taskType: string) {
	switch (taskType) {
		case "brief.daily_slot":
			return "定时日报";
		case "sync.subscriptions":
			return "订阅同步";
		case "sync.starred.delta":
			return "星标增量同步";
		case "sync.starred.reconcile":
			return "星标全量对账";
		case "retry.recent_failures":
			return "失败数据重试";
		case "webhook.push.audit":
			return "Webhook 定时巡查";
		case "brief.generate":
			return "日报生成";
		case "brief.refresh_content":
			return "日报内容修复";
		case "sync.all":
			return "全量同步";
		case "sync.access_refresh":
			return "访问增量同步";
		case "sync.starred":
			return "同步 Star";
		case "sync.releases":
			return "同步 Release";
		case "sync.notifications":
			return "同步通知";
		case "translate.release":
			return "翻译 Release";
		case "translation.generate":
			return "翻译生成";
		case "translate.release.batch":
			return "批量翻译 Release";
		case "summarize.release.smart.batch":
			return "批量润色 Release";
		case "translate.release_detail":
			return "翻译 Release 详情";
		case "translate.notification":
			return "翻译通知";
		case "sync.repo_release":
			return "同步仓库 Release";
		case "webhook.push.manage":
			return "Webhook 管理";
		case "webhook.push.reconcile":
			return "Webhook 对账";
		case "release.reading_backfill":
			return "阅读回填";
		case "polish.backfill":
			return "润色受众变体回填";
		default:
			return taskType;
	}
}

type EventLevel = "normal" | "success" | "warning" | "danger";

type EventPresentation = {
	title: string;
	description: string;
	level: EventLevel;
	payload: Record<string, unknown> | null;
};

function asObject(payload: unknown): Record<string, unknown> | null {
	if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
		return null;
	}
	return payload as Record<string, unknown>;
}

function readString(payload: Record<string, unknown> | null, key: string) {
	if (!payload) return null;
	const value = payload[key];
	if (typeof value === "string") return value;
	if (typeof value === "number" || typeof value === "boolean") {
		return String(value);
	}
	return null;
}

function readNumber(payload: Record<string, unknown> | null, key: string) {
	if (!payload) return null;
	const value = payload[key];
	return typeof value === "number" ? value : null;
}

function readBoolean(payload: Record<string, unknown> | null, key: string) {
	if (!payload) return null;
	const value = payload[key];
	if (typeof value === "boolean") return value;
	if (typeof value === "string") {
		if (value === "true" || value === "1") return true;
		if (value === "false" || value === "0") return false;
	}
	if (typeof value === "number") return value !== 0;
	return null;
}

function formatEventPresentation(event: AdminTaskEventItem): EventPresentation {
	let payload: Record<string, unknown> | null = null;
	try {
		payload = asObject(JSON.parse(event.payload_json));
	} catch {
		payload = null;
	}

	if (event.event_type === "task.created") {
		const source = readString(payload, "source");
		return {
			title: "任务已创建",
			description: source ? `触发来源：${source}` : "任务已进入队列等待执行。",
			level: "normal",
			payload,
		};
	}

	if (event.event_type === "task.running") {
		return {
			title: "任务开始执行",
			description: "任务已被执行器领取并开始处理。",
			level: "normal",
			payload,
		};
	}

	if (event.event_type === "task.cancel_requested") {
		return {
			title: "已请求取消",
			description: "任务运行中收到取消请求，将在安全点停止。",
			level: "warning",
			payload,
		};
	}

	if (event.event_type === "task.canceled") {
		return {
			title: "任务已取消",
			description: "任务在排队阶段被取消。",
			level: "warning",
			payload,
		};
	}

	if (event.event_type === "task.progress") {
		const stage = readString(payload, "stage");
		if (stage === "collect") {
			const totalUsers = readNumber(payload, "total_users");
			const totalReleases = readNumber(payload, "total_releases");
			const hourUtc = readNumber(payload, "hour_utc");
			return {
				title: "收集执行对象",
				description:
					totalUsers !== null && hourUtc !== null
						? `UTC ${hourUtc.toString().padStart(2, "0")}:00 收集到 ${totalUsers} 位用户。`
						: totalReleases !== null
							? `收集到 ${totalReleases} 条 Release 待处理。`
							: "任务正在收集本轮执行对象。",
				level: "normal",
				payload,
			};
		}
		if (stage === "star_summary") {
			const totalUsers = readNumber(payload, "total_users");
			const succeededUsers = readNumber(payload, "succeeded_users");
			const failedUsers = readNumber(payload, "failed_users");
			return {
				title: "Star 阶段完成",
				description:
					totalUsers !== null
						? `用户 ${totalUsers} · 成功 ${succeededUsers ?? "-"} · 失败 ${failedUsers ?? "-"}`
						: "Star 阶段已输出汇总。",
				level: failedUsers !== null && failedUsers > 0 ? "warning" : "success",
				payload,
			};
		}
		if (stage === "repo_collect") {
			const totalRepos = readNumber(payload, "total_repos");
			return {
				title: "聚合仓库队列",
				description:
					totalRepos !== null
						? `本轮聚合出 ${totalRepos} 个待抓取 Release 的仓库。`
						: "已完成仓库聚合。",
				level: "normal",
				payload,
			};
		}
		if (stage === "release_summary") {
			const totalRepos = readNumber(payload, "total_repos");
			const succeededRepos = readNumber(payload, "succeeded_repos");
			const failedRepos = readNumber(payload, "failed_repos");
			const fetched = readNumber(payload, "fetched_count");
			const inserted = readNumber(payload, "inserted_count");
			const updated = readNumber(payload, "updated_count");
			const unchanged = readNumber(payload, "unchanged_count");
			return {
				title: "Release 阶段完成",
				description:
					totalRepos !== null
						? `仓库 ${totalRepos} · 成功 ${succeededRepos ?? "-"} · 失败 ${failedRepos ?? "-"} · 扫描 ${fetched ?? "-"} · 新增 ${inserted ?? "-"} · 更新 ${updated ?? "-"} · 未变 ${unchanged ?? "-"}`
						: "Release 阶段已输出汇总。",
				level: failedRepos !== null && failedRepos > 0 ? "warning" : "success",
				payload,
			};
		}
		if (stage === "skipped") {
			const skipReason = readString(payload, "skip_reason");
			return {
				title: "本轮已跳过",
				description: skipReason
					? `计划任务未执行，原因：${skipReason}`
					: "计划任务被跳过。",
				level: "warning",
				payload,
			};
		}
		if (stage === "generate") {
			const index = readNumber(payload, "index");
			const total = readNumber(payload, "total");
			const userId = readString(payload, "user_id");
			return {
				title: "串行执行中",
				description:
					index !== null && total !== null && userId !== null
						? `正在处理第 ${index}/${total} 位用户（#${userId}）。`
						: "正在串行执行当前批次用户。",
				level: "normal",
				payload,
			};
		}
		if (stage === "release") {
			const releaseId = readString(payload, "release_id");
			const itemStatus = readString(payload, "item_status");
			const itemError = readString(payload, "item_error");
			const level =
				itemStatus === "error"
					? "danger"
					: itemStatus === "ready"
						? "success"
						: itemStatus === "missing" || itemStatus === "disabled"
							? "warning"
							: "normal";
			return {
				title: "Release 处理结果",
				description: releaseId
					? `Release #${releaseId} · ${itemStatus ?? "unknown"}${itemError ? ` · ${itemError}` : ""}`
					: "记录了单条 Release 处理结果。",
				level,
				payload,
			};
		}
		if (stage === "user_succeeded") {
			const userId = readString(payload, "user_id");
			const keyDate = readString(payload, "key_date");
			const contentLength = readNumber(payload, "content_length");
			return {
				title: "单用户执行成功",
				description:
					userId !== null
						? `用户 #${userId} 生成成功${keyDate ? ` · key_date=${keyDate}` : ""}${
								contentLength !== null ? ` · ${contentLength} chars` : ""
							}`
						: "有用户日报生成成功。",
				level: "success",
				payload,
			};
		}
		if (stage === "user_failed") {
			const userId = readString(payload, "user_id");
			const error = readString(payload, "error");
			return {
				title: "单用户执行失败",
				description:
					userId !== null
						? `用户 #${userId} 失败${error ? `：${error}` : ""}`
						: "有用户执行失败，任务继续处理后续用户。",
				level: "danger",
				payload,
			};
		}
		if (stage === "summary") {
			const total = readNumber(payload, "total");
			const succeeded = readNumber(payload, "succeeded");
			const failed = readNumber(payload, "failed");
			const canceled = readBoolean(payload, "canceled");
			return {
				title: "任务汇总",
				description:
					total !== null || succeeded !== null || failed !== null
						? `总计 ${total ?? "-"} · 成功 ${succeeded ?? "-"} · 失败 ${failed ?? "-"}${
								canceled === true ? " · 已取消" : ""
							}`
						: "任务输出了汇总统计。",
				level:
					failed !== null && failed > 0
						? "warning"
						: canceled === true
							? "warning"
							: "success",
				payload,
			};
		}
	}

	if (event.event_type === "task.completed") {
		const status = readString(payload, "status") ?? "";
		if (status === "succeeded") {
			return {
				title: "任务执行完成",
				description: "任务已完成并写入结果。",
				level: "success",
				payload,
			};
		}
		if (status === "failed") {
			const error = readString(payload, "error");
			return {
				title: "任务执行失败",
				description: error ? `失败原因：${error}` : "任务执行失败。",
				level: "danger",
				payload,
			};
		}
		if (status === "canceled") {
			return {
				title: "任务已终止",
				description: "任务被取消并结束。",
				level: "warning",
				payload,
			};
		}
	}

	return {
		title: event.event_type,
		description: "记录了一条任务事件。",
		level: "normal",
		payload,
	};
}

function eventLevelClass(level: EventLevel) {
	switch (level) {
		case "success":
			return "border-emerald-500/40 bg-emerald-500/5";
		case "warning":
			return "border-amber-500/40 bg-amber-500/5";
		case "danger":
			return "border-red-500/40 bg-red-500/5";
		default:
			return "border-border bg-card/70";
	}
}

function businessOutcomeBannerClass(code: string) {
	switch (code) {
		case "failed":
			return "border-red-500/40 bg-red-500/5 text-red-900 dark:text-red-100";
		case "partial":
			return "border-amber-500/40 bg-amber-500/5 text-amber-900 dark:text-amber-100";
		case "disabled":
			return "border-slate-500/40 bg-slate-500/5 text-slate-900 dark:text-slate-100";
		default:
			return "border-border bg-muted/30 text-foreground";
	}
}

function sourceLabel(source: string) {
	switch (source) {
		case "scheduler":
			return "定时调度";
		case "retry":
			return "手动重试";
		default:
			return source;
	}
}

type RealtimeStatusFilter =
	| "all"
	| "queued"
	| "running"
	| "failed"
	| "succeeded"
	| "canceled";

const DEFAULT_LLM_CALL_ROUTE_FILTERS = parseLlmCallRouteFilters({});

const TASK_PAGE_SIZE = 20;
const SUBSCRIPTION_RUN_TASK_PREVIEW_LIMIT = 5;
const USER_SYNC_TASK_TYPES: Record<string, true> = {
	"sync.starred": true,
};
const GENERAL_SCHEDULED_TASK_TYPES: Record<string, true> = {
	"brief.daily_slot": true,
	"brief.generate": true,
	"sync.releases": true,
	"sync.notifications": true,
	"webhook.push.manage": true,
	"retry.recent_failures": true,
	"release.reading_backfill": true,
	"polish.backfill": true,
};
const SCHEDULED_TASK_TYPES: Record<string, true> = {
	...GENERAL_SCHEDULED_TASK_TYPES,
	...USER_SYNC_TASK_TYPES,
};
const STREAM_REFRESH_DELAY_MS = 600;
const STREAM_RECONNECT_DELAY_MS = 1500;

type StreamStatus = "connecting" | "connected" | "reconnecting";
type SyncSettingsHelpTooltip = "dialog" | "freshness" | "duration";

const SYNC_SETTINGS_HELP_BUTTON_CLASS =
	"size-8 rounded-full text-muted-foreground";

function normalizePathname(pathname: string) {
	return pathname.replace(/\/+$/, "") || "/";
}

type JobManagementProps = {
	currentUserId: LocalUserId;
	routeState?: AdminJobsRouteState;
	onNavigateRoute?: (
		nextRoute: AdminJobsRouteState,
		options?: {
			replace?: boolean;
			resetScroll?: boolean;
		},
	) => void;
	taskIntervalSettingsDialogDefaultOpen?: boolean;
	subscriptionSyncSettingsDialogDefaultOpen?: boolean;
	starSyncSettingsDialogDefaultOpen?: boolean;
	syncSettingsHelpTooltip?: SyncSettingsHelpTooltip;
};

type LoadOptions = {
	background?: boolean;
};

type ListLoadPhase = "idle" | "initial" | "refreshing";

function resolveListLoadPhase(
	hasLoadedOnce: boolean,
	options?: LoadOptions,
): ListLoadPhase {
	if (!hasLoadedOnce || !options?.background) {
		return "initial";
	}
	return "refreshing";
}

function shouldReuseInitialListRequest(
	hasLoadedOnce: boolean,
	initialRequestInFlight: boolean,
	activeRequestKey: string | null,
	nextRequestKey: string,
): boolean {
	return (
		!hasLoadedOnce &&
		initialRequestInFlight &&
		activeRequestKey === nextRequestKey
	);
}

type TranslationStatusFilter =
	| "all"
	| "queued"
	| "running"
	| "completed"
	| "failed";

type TranslationDrawerState =
	| { kind: "request"; id: string }
	| { kind: "batch"; id: string }
	| { kind: "worker"; id: string }
	| null;

const TRANSLATION_STATUS_FILTER_OPTIONS: Array<{
	value: TranslationStatusFilter;
	label: string;
}> = [
	{ value: "all", label: "状态：全部" },
	{ value: "queued", label: "状态：排队" },
	{ value: "running", label: "状态：运行中" },
	{ value: "completed", label: "状态：已完成" },
	{ value: "failed", label: "状态：失败" },
];

function translationRunStatusLabel(status: string) {
	switch (status) {
		case "completed":
			return "已完成";
		case "queued":
			return "排队中";
		case "running":
			return "运行中";
		case "failed":
			return "失败";
		default:
			return status;
	}
}

function translationItemStatusLabel(status: string) {
	switch (status) {
		case "ready":
			return "就绪";
		case "disabled":
			return "已禁用";
		case "missing":
			return "缺失";
		case "error":
			return "错误";
		case "queued":
			return "排队中";
		case "running":
			return "处理中";
		default:
			return status;
	}
}

function translationRunTone(status: string): TaskStatusTone {
	switch (status) {
		case "completed":
			return taskStatusTone("succeeded");
		case "error":
			return taskStatusTone("failed");
		case "idle":
			return taskStatusTone("canceled");
		default:
			return taskStatusTone(status);
	}
}

function translationBusinessOutcomeTone(code: string): BadgeTone {
	switch (code) {
		case "ok":
			return taskStatusTone("succeeded");
		case "partial":
			return taskStatusTone("canceled");
		case "failed":
			return taskStatusTone("failed");
		case "disabled":
			return {
				badgeClass:
					"border-slate-300 bg-slate-100/90 text-slate-900 dark:border-slate-500/60 dark:bg-slate-500/20 dark:text-slate-100",
				dotClass: "bg-slate-500",
			};
		default:
			return {
				badgeClass:
					"border-border bg-muted/60 text-foreground dark:border-border dark:bg-muted/50 dark:text-foreground",
				dotClass: "bg-muted-foreground",
			};
	}
}

function translationBatchResultSummaryText(
	summary:
		| AdminTranslationBatchListItem["result_summary"]
		| AdminTranslationBatchDetailResponse["batch"]["result_summary"],
) {
	const segments = [
		{ label: "就绪", count: summary.ready },
		{ label: "错误", count: summary.error },
		{ label: "缺失", count: summary.missing },
		{ label: "禁用", count: summary.disabled },
		{ label: "排队", count: summary.queued },
		{ label: "运行中", count: summary.running },
	]
		.filter((item) => item.count > 0)
		.map((item) => `${item.label} ${formatCount(item.count)}`);
	return segments.length > 0 ? segments.join(" · ") : "暂无条目汇总";
}

function translationItemTone(status: string): BadgeTone {
	switch (status) {
		case "ready":
			return taskStatusTone("succeeded");
		case "disabled":
			return taskStatusTone("canceled");
		case "missing":
			return taskStatusTone("queued");
		case "error":
			return taskStatusTone("failed");
		case "queued":
			return taskStatusTone("queued");
		case "running":
			return taskStatusTone("running");
		default:
			return taskStatusTone(status);
	}
}

function translationResultBadge(status: string, runStatus?: string) {
	if (status === "queued" && runStatus === "running") {
		return {
			label: "处理中",
			tone: taskStatusTone("running"),
		};
	}

	return {
		label: translationItemStatusLabel(status),
		tone: translationItemTone(status),
	};
}

function translationRequestOriginLabel(origin: string) {
	switch (origin) {
		case "user":
			return "用户";
		case "system":
			return "系统";
		default:
			return origin || "-";
	}
}

function translationAttemptTriggerLabel(trigger: string) {
	switch (trigger) {
		case "initial":
			return "首次";
		case "manual_retry":
			return "手动重试";
		case "automatic_recovery":
			return "自动重试";
		case "system_requeue":
			return "系统重排";
		default:
			return trigger || "-";
	}
}

function translationAttemptEventLabel(eventType: string) {
	switch (eventType) {
		case "attempt_queued":
			return "已入队";
		case "attempt_started":
			return "已开始";
		case "attempt_completed":
			return "已完成";
		case "retry_scheduled":
			return "已安排重试";
		default:
			return eventType || "-";
	}
}

function translationAttemptEventTone(eventType: string): BadgeTone {
	switch (eventType) {
		case "attempt_queued":
		case "retry_scheduled":
			return taskStatusTone("queued");
		case "attempt_started":
			return taskStatusTone("running");
		default:
			return {
				badgeClass:
					"border-border bg-muted/60 text-foreground dark:border-border dark:bg-muted/50 dark:text-foreground",
				dotClass: "bg-muted-foreground",
			};
	}
}

function translationAttemptResultLabel(event: AdminTranslationAttemptEvent) {
	if (event.result_status) {
		return translationItemStatusLabel(event.result_status);
	}
	return event.retry_eligible ? "可重试" : "-";
}

function translationAttemptResultTone(
	event: AdminTranslationAttemptEvent,
): BadgeTone {
	if (event.result_status) {
		return translationItemTone(event.result_status);
	}
	if (event.retry_eligible) {
		return taskStatusTone("queued");
	}
	return {
		badgeClass:
			"border-border bg-muted/60 text-foreground dark:border-border dark:bg-muted/50 dark:text-foreground",
		dotClass: "bg-muted-foreground",
	};
}

function translationWorkerKindLabel(kind: string) {
	switch (kind) {
		case "general":
			return "通用";
		case "user_dedicated":
			return "用户专用";
		default:
			return kind || "-";
	}
}

function translationWorkerSlotLabel(workerSlot: number | null | undefined) {
	if (typeof workerSlot !== "number") return "-";
	if (workerSlot <= 0) return "历史";
	return `W${workerSlot}`;
}

function translationErrorSummaryText(error: {
	error_summary?: string | null;
	error?: string | null;
	error_text?: string | null;
}) {
	return error.error_summary ?? error.error ?? error.error_text ?? null;
}

function translationErrorDetailText(error: {
	error_detail?: string | null;
	error_text?: string | null;
	error?: string | null;
}) {
	const detail = error.error_detail ?? error.error_text ?? null;
	const summary = translationErrorSummaryText(error);
	if (!detail || detail === summary) return null;
	return detail;
}

function TranslationSchedulerSection(props: {
	viewTab: TranslationViewTab;
	onViewTabChange: (nextValue: TranslationViewTab) => void;
	refreshNonce: number;
	onOpenLlmCallDetail: (callId: string) => void;
}) {
	const { refreshNonce, onOpenLlmCallDetail, onViewTabChange, viewTab } = props;
	const [status, setStatus] = useState<AdminTranslationStatusResponse | null>(
		null,
	);
	const [statusLoading, setStatusLoading] = useState(false);
	const [requestStatusFilter, setRequestStatusFilter] =
		useState<TranslationStatusFilter>("all");
	const [requests, setRequests] = useState<AdminTranslationRequestListItem[]>(
		[],
	);
	const [requestTotal, setRequestTotal] = useState(0);
	const [requestPage, setRequestPage] = useState(1);
	const [requestLoadPhase, setRequestLoadPhase] =
		useState<ListLoadPhase>("idle");
	const [batchStatusFilter, setBatchStatusFilter] =
		useState<TranslationStatusFilter>("all");
	const [batches, setBatches] = useState<AdminTranslationBatchListItem[]>([]);
	const [batchTotal, setBatchTotal] = useState(0);
	const [batchPage, setBatchPage] = useState(1);
	const [batchLoadPhase, setBatchLoadPhase] = useState<ListLoadPhase>("idle");
	const [auditEntityIdInput, setAuditEntityIdInput] = useState("");
	const [auditEntityId, setAuditEntityId] = useState("");
	const [auditEvents, setAuditEvents] = useState<
		AdminTranslationAttemptEvent[]
	>([]);
	const [auditTotal, setAuditTotal] = useState(0);
	const [auditPage, setAuditPage] = useState(1);
	const [auditLoadPhase, setAuditLoadPhase] = useState<ListLoadPhase>("idle");
	const [auditError, setAuditError] = useState<string | null>(null);
	const [drawer, setDrawer] = useState<TranslationDrawerState>(null);
	const [requestDetail, setRequestDetail] =
		useState<AdminTranslationRequestDetailResponse | null>(null);
	const [batchDetail, setBatchDetail] =
		useState<AdminTranslationBatchDetailResponse | null>(null);
	const [drawerLoading, setDrawerLoading] = useState(false);
	const [listError, setListError] = useState<string | null>(null);
	const [detailError, setDetailError] = useState<string | null>(null);
	const [settingsDialogOpen, setSettingsDialogOpen] = useState(false);
	const [generalWorkerInput, setGeneralWorkerInput] = useState("");
	const [dedicatedWorkerInput, setDedicatedWorkerInput] = useState("");
	const [settingsSaveError, setSettingsSaveError] = useState<string | null>(
		null,
	);
	const [settingsSaving, setSettingsSaving] = useState(false);
	const requestLoadedRef = useRef(false);
	const batchLoadedRef = useRef(false);
	const auditRequestIdRef = useRef(0);
	const requestTotalPages = useMemo(
		() => Math.max(1, Math.ceil(requestTotal / TASK_PAGE_SIZE)),
		[requestTotal],
	);
	const batchTotalPages = useMemo(
		() => Math.max(1, Math.ceil(batchTotal / TASK_PAGE_SIZE)),
		[batchTotal],
	);
	const auditTotalPages = useMemo(
		() => Math.max(1, Math.ceil(auditTotal / TASK_PAGE_SIZE)),
		[auditTotal],
	);
	const requestListSurface = useListSurfaceState({
		loading: requestLoadPhase !== "idle",
		hasData: requests.length > 0,
		hasError: listError !== null,
	});
	const batchListSurface = useListSurfaceState({
		loading: batchLoadPhase !== "idle",
		hasData: batches.length > 0,
		hasError: listError !== null,
	});
	const auditListSurface = useListSurfaceState({
		loading: auditLoadPhase !== "idle",
		hasData: auditEvents.length > 0,
		hasError: auditError !== null,
	});
	const selectedWorker = useMemo(() => {
		if (drawer?.kind !== "worker") {
			return null;
		}
		return (
			status?.workers.find((worker) => worker.worker_id === drawer.id) ?? null
		);
	}, [drawer, status]);
	const workerBoardDescription = useMemo(
		() =>
			formatTranslationWorkerBoardDescription(
				status?.target_general_worker_concurrency,
				status?.target_dedicated_worker_concurrency,
			),
		[status],
	);

	useEffect(() => {
		if (drawer?.kind !== "worker") {
			return;
		}
		if (!status || selectedWorker) {
			return;
		}
		setDrawer(null);
	}, [drawer, selectedWorker, status]);

	const loadStatus = useCallback(async () => {
		setStatusLoading(true);
		try {
			setStatus(await apiGetAdminTranslationStatus());
		} finally {
			setStatusLoading(false);
		}
	}, []);

	const loadRequests = useCallback(
		async (background = false) => {
			setRequestLoadPhase(
				resolveListLoadPhase(requestLoadedRef.current, { background }),
			);
			try {
				const params = new URLSearchParams();
				if (requestStatusFilter !== "all") {
					params.set("status", requestStatusFilter);
				}
				params.set("page", String(requestPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminTranslationRequests(params);
				setRequests(res.items);
				setRequestTotal(res.total);
				requestLoadedRef.current = true;
			} finally {
				setRequestLoadPhase("idle");
			}
		},
		[requestPage, requestStatusFilter],
	);

	const loadBatches = useCallback(
		async (background = false) => {
			setBatchLoadPhase(
				resolveListLoadPhase(batchLoadedRef.current, { background }),
			);
			try {
				const params = new URLSearchParams();
				if (batchStatusFilter !== "all") {
					params.set("status", batchStatusFilter);
				}
				params.set("page", String(batchPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminTranslationBatches(params);
				setBatches(res.items);
				setBatchTotal(res.total);
				batchLoadedRef.current = true;
			} finally {
				setBatchLoadPhase("idle");
			}
		},
		[batchPage, batchStatusFilter],
	);

	const loadAuditEvents = useCallback(
		async (entityId: string, page: number) => {
			const requestId = auditRequestIdRef.current + 1;
			auditRequestIdRef.current = requestId;
			setAuditLoadPhase("initial");
			setAuditError(null);
			try {
				const params = new URLSearchParams({
					entity_id: entityId,
					kind: "release_detail",
					variant: "feed_body",
					page: String(page),
					page_size: String(TASK_PAGE_SIZE),
				});
				const res = await apiGetAdminTranslationAttemptEvents(params);
				if (requestId !== auditRequestIdRef.current) return;
				setAuditEvents(res.items);
				setAuditTotal(res.total);
			} catch (err) {
				if (requestId !== auditRequestIdRef.current) return;
				setAuditEvents([]);
				setAuditTotal(0);
				setAuditError(normalizeErrorMessage(err));
			} finally {
				if (requestId === auditRequestIdRef.current) {
					setAuditLoadPhase("idle");
				}
			}
		},
		[],
	);

	const openRequestDetail = useCallback(async (requestId: string) => {
		setDrawer({ kind: "request", id: requestId });
		setDrawerLoading(true);
		setDetailError(null);
		try {
			setBatchDetail(null);
			setRequestDetail(await apiGetAdminTranslationRequestDetail(requestId));
		} catch (err) {
			setDetailError(normalizeErrorMessage(err));
		} finally {
			setDrawerLoading(false);
		}
	}, []);

	const openBatchDetail = useCallback(async (batchId: string) => {
		setDrawer({ kind: "batch", id: batchId });
		setDrawerLoading(true);
		setDetailError(null);
		try {
			setRequestDetail(null);
			setBatchDetail(await apiGetAdminTranslationBatchDetail(batchId));
		} catch (err) {
			setDetailError(normalizeErrorMessage(err));
		} finally {
			setDrawerLoading(false);
		}
	}, []);

	const openWorkerDetail = useCallback((workerId: string) => {
		setDrawer({ kind: "worker", id: workerId });
		setRequestDetail(null);
		setBatchDetail(null);
		setDrawerLoading(false);
		setDetailError(null);
	}, []);

	const openSettingsDialog = useCallback(() => {
		setSettingsSaveError(null);
		setGeneralWorkerInput(
			String(status?.target_general_worker_concurrency ?? ""),
		);
		setDedicatedWorkerInput(
			String(status?.target_dedicated_worker_concurrency ?? ""),
		);
		setSettingsDialogOpen(true);
	}, [status]);

	const saveSettings = useCallback(async () => {
		const generalWorkerConcurrency =
			parsePositiveIntegerInput(generalWorkerInput);
		if (!generalWorkerConcurrency) {
			setSettingsSaveError("通用 worker 数量必须是大于 0 的整数。");
			return;
		}
		const dedicatedWorkerConcurrency =
			parsePositiveIntegerInput(dedicatedWorkerInput);
		if (!dedicatedWorkerConcurrency) {
			setSettingsSaveError("用户专用 worker 数量必须是大于 0 的整数。");
			return;
		}

		setSettingsSaving(true);
		setSettingsSaveError(null);
		try {
			const nextStatus = await apiPatchAdminTranslationRuntimeConfig({
				general_worker_concurrency: generalWorkerConcurrency,
				dedicated_worker_concurrency: dedicatedWorkerConcurrency,
			});
			setStatus(nextStatus);
			setSettingsDialogOpen(false);
		} catch (err) {
			setSettingsSaveError(normalizeErrorMessage(err));
		} finally {
			setSettingsSaving(false);
		}
	}, [dedicatedWorkerInput, generalWorkerInput]);

	const submitAuditSearch = useCallback(
		(event: FormEvent<HTMLFormElement>) => {
			event.preventDefault();
			const nextEntityId = auditEntityIdInput.trim();
			if (!nextEntityId) {
				auditRequestIdRef.current += 1;
				setAuditEntityId("");
				setAuditEvents([]);
				setAuditTotal(0);
				setAuditPage(1);
				setAuditLoadPhase("idle");
				setAuditError(null);
				return;
			}
			if (nextEntityId === auditEntityId && auditPage === 1) {
				void loadAuditEvents(nextEntityId, 1);
			}
			setAuditPage(1);
			setAuditEntityId(nextEntityId);
		},
		[auditEntityId, auditEntityIdInput, auditPage, loadAuditEvents],
	);

	useEffect(
		() => () => {
			auditRequestIdRef.current += 1;
		},
		[],
	);

	useEffect(() => {
		if (refreshNonce < 0) return;
		setListError(null);
		void loadStatus().catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadStatus, refreshNonce]);

	useEffect(() => {
		setListError(null);
		void loadRequests(refreshNonce > 0).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadRequests, refreshNonce]);

	useEffect(() => {
		setListError(null);
		void loadBatches(refreshNonce > 0).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadBatches, refreshNonce]);

	useEffect(() => {
		if (!auditEntityId) return;
		void loadAuditEvents(auditEntityId, auditPage);
	}, [auditEntityId, auditPage, loadAuditEvents, refreshNonce]);

	useEffect(() => {
		if (refreshNonce < 0) return;
		if (!drawer) {
			setRequestDetail(null);
			setBatchDetail(null);
			setDrawerLoading(false);
			return;
		}
		if (drawer.kind === "worker") {
			setRequestDetail(null);
			setBatchDetail(null);
			setDrawerLoading(false);
			return;
		}
		let canceled = false;
		setDrawerLoading(true);
		const load = async () => {
			try {
				if (drawer.kind === "request") {
					const detail = await apiGetAdminTranslationRequestDetail(drawer.id);
					if (!canceled) {
						setRequestDetail(detail);
						setBatchDetail(null);
					}
				} else {
					const detail = await apiGetAdminTranslationBatchDetail(drawer.id);
					if (!canceled) {
						setBatchDetail(detail);
						setRequestDetail(null);
					}
				}
			} catch (err) {
				if (!canceled) {
					setDetailError(normalizeErrorMessage(err));
				}
			} finally {
				if (!canceled) {
					setDrawerLoading(false);
				}
			}
		};
		void load();
		return () => {
			canceled = true;
		};
	}, [drawer, refreshNonce]);

	return (
		<>
			{detailError ? (
				<p className="text-destructive text-sm">{detailError}</p>
			) : null}
			<Card>
				<CardHeader>
					<CardTitle>翻译调度</CardTitle>
				</CardHeader>
				<CardContent className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">
					<div className="bg-card/70 rounded-lg border p-3">
						<p className="text-muted-foreground text-xs">调度器 / LLM</p>
						<p className="mt-1 text-sm font-semibold">
							{status?.scheduler_enabled ? "已启用" : "未启用"} /{" "}
							{status?.llm_enabled ? "可翻译" : "AI未配置"}
						</p>
						<p className="text-muted-foreground mt-1 text-xs">
							扫描 {formatDurationMs(status?.scan_interval_ms ?? null)}
						</p>
					</div>
					<div className="bg-card/70 rounded-lg border p-3">
						<p className="text-muted-foreground text-xs">请求 / 工作项</p>
						<p className="mt-1 text-sm font-semibold">
							{formatCount(status?.queued_requests)} /{" "}
							{formatCount(status?.queued_work_items)}
						</p>
						<p className="text-muted-foreground mt-1 text-xs">
							待处理请求 / 待处理 work item
						</p>
					</div>
					<div className="bg-card/70 rounded-lg border p-3">
						<p className="text-muted-foreground text-xs">运行中批次</p>
						<p className="mt-1 text-sm font-semibold">
							{formatCount(status?.running_batches)}
						</p>
						<p className="text-muted-foreground mt-1 text-xs">
							预算 {formatCount(status?.batch_token_threshold)} tokens ·
							模型输入 {formatCount(status?.effective_model_input_limit)} tokens
						</p>
					</div>
					<div className="bg-card/70 rounded-lg border p-3">
						<p className="text-muted-foreground text-xs">近24h 批次</p>
						<p className="mt-1 text-sm font-semibold">
							{formatCount(status?.clean_completed_batches_24h)} /{" "}
							{formatCount(status?.completed_with_issues_batches_24h)} /{" "}
							{formatCount(status?.failed_batches_24h)}
						</p>
						<p className="text-muted-foreground mt-1 text-xs">
							干净完成 / 带问题完成 / 失败 · error items{" "}
							{formatCount(status?.error_work_items_24h)} · missing items{" "}
							{formatCount(status?.missing_work_items_24h)} · 平均等待{" "}
							{formatDurationMs(status?.avg_wait_ms_24h ?? null)}
						</p>
					</div>
				</CardContent>
			</Card>

			<TranslationWorkerBoard
				workers={status?.workers ?? []}
				loading={statusLoading && !status}
				description={workerBoardDescription}
				headerAction={
					<Button
						type="button"
						variant="outline"
						size="icon"
						aria-label="配置翻译 worker 数量"
						onClick={openSettingsDialog}
						disabled={!status || settingsSaving}
					>
						<Settings2 />
					</Button>
				}
				onWorkerClick={(worker) => openWorkerDetail(worker.worker_id)}
			/>

			<Card>
				<CardHeader>
					<CardTitle>发布记录重试审计</CardTitle>
					<p className="text-muted-foreground text-sm">
						按发布记录 ID 查看首次执行、自动恢复和手动重试的完整事件链。
					</p>
				</CardHeader>
				<CardContent className="space-y-4">
					<form
						onSubmit={submitAuditSearch}
						className="flex flex-col gap-2 sm:flex-row sm:items-end"
					>
						<div className="grid flex-1 gap-2">
							<Label htmlFor="translation-audit-entity-id">发布记录 ID</Label>
							<Input
								id="translation-audit-entity-id"
								value={auditEntityIdInput}
								onChange={(event) => setAuditEntityIdInput(event.target.value)}
								placeholder="例如 377359238"
								autoComplete="off"
							/>
						</div>
						<Button
							type="submit"
							variant="outline"
							size="icon"
							className="max-lg:size-11"
							aria-label="查询发布记录重试审计"
							disabled={auditLoadPhase !== "idle"}
						>
							<Search />
						</Button>
					</form>

					{!auditEntityId ? (
						<p className="text-muted-foreground text-sm">
							输入发布记录 ID 后显示对应翻译工作项的尝试历史。
						</p>
					) : (
						<section
							aria-busy={auditLoadPhase !== "idle"}
							aria-label="发布记录重试审计结果"
							className="space-y-3"
						>
							<p
								aria-atomic="true"
								aria-live="polite"
								className="sr-only"
								role="status"
							>
								{auditLoadPhase !== "idle"
									? `正在加载发布记录 ${auditEntityId} 的重试审计。`
									: auditError
										? ""
										: auditEvents.length === 0
											? `发布记录 ${auditEntityId} 暂无尝试记录。`
											: `已加载发布记录 ${auditEntityId} 的 ${formatCount(auditTotal)} 条重试审计事件。`}
							</p>
							<div className="flex flex-wrap items-center justify-between gap-2">
								<p className="text-sm">
									发布记录{" "}
									<span className="font-mono font-medium">{auditEntityId}</span>
								</p>
								<span className="text-muted-foreground text-xs">
									共 {formatCount(auditTotal)} 条事件
								</span>
							</div>

							<ListSurfaceShell
								state={auditListSurface.state}
								refreshing={auditListSurface.showRefreshing}
								className="space-y-3"
							>
								{auditListSurface.showRefreshing ? (
									<ListRefreshingNotice label="重试审计更新中..." />
								) : null}
								{auditListSurface.state === "blocking-error" ? (
									<ListBlockingErrorState
										title="重试审计加载失败"
										summary={
											auditError ?? "当前无法读取这条发布记录的尝试历史。"
										}
										actionLabel="重试"
										onAction={() =>
											void loadAuditEvents(auditEntityId, auditPage)
										}
									/>
								) : auditListSurface.state === "initial-loading" ? (
									<CardListSkeleton count={3} itemClassName="h-32" />
								) : auditListSurface.state === "empty" ? (
									<ListEmptyState
										title="暂无尝试记录"
										description="这条发布记录尚未进入结构化翻译调度，或记录产生于审计功能启用之前。"
									/>
								) : (
									<>
										<div className="hidden lg:block">
											<Table
												containerClassName="rounded-lg border"
												className="w-full table-fixed text-sm"
											>
												<TableHeader>
													<TableRow>
														<TableHead className="w-[8%]">尝试</TableHead>
														<TableHead className="w-[16%]">事件</TableHead>
														<TableHead className="w-[12%]">结果</TableHead>
														<TableHead className="w-[27%]">
															错误与恢复
														</TableHead>
														<TableHead className="w-[25%]">关联</TableHead>
														<TableHead className="w-[12%]">时间</TableHead>
													</TableRow>
												</TableHeader>
												<TableBody>
													{auditEvents.map((event) => (
														<TableRow key={event.id}>
															<TableCell className="px-3 py-3 font-mono font-semibold">
																#{event.attempt_no}
															</TableCell>
															<TableCell className="px-3 py-3">
																<p>
																	{translationAttemptEventLabel(
																		event.event_type,
																	)}
																</p>
																<p className="text-muted-foreground mt-1 text-xs">
																	{translationAttemptTriggerLabel(
																		event.trigger,
																	)}
																</p>
															</TableCell>
															<TableCell className="px-3 py-3">
																<StatusBadge
																	label={translationAttemptResultLabel(event)}
																	tone={translationAttemptResultTone(event)}
																/>
															</TableCell>
															<TableCell className="px-3 py-3">
																{event.error_summary ? (
																	<p
																		className="line-clamp-2 break-words text-xs leading-5"
																		title={event.error_summary}
																	>
																		{event.error_summary}
																	</p>
																) : (
																	<p className="text-muted-foreground text-xs">
																		-
																	</p>
																)}
																{event.error_code || event.failure_class ? (
																	<p className="text-muted-foreground mt-1 font-mono text-[11px]">
																		{[event.error_code, event.failure_class]
																			.filter(Boolean)
																			.join(" · ")}
																	</p>
																) : null}
																{event.next_retry_at ? (
																	<p className="mt-1 text-xs text-amber-700 dark:text-amber-200">
																		下次重试{" "}
																		{formatLocalDateTime(event.next_retry_at)}
																	</p>
																) : null}
															</TableCell>
															<TableCell className="px-3 py-3">
																<div className="flex flex-wrap gap-1.5">
																	<span
																		className="max-w-full break-all font-mono text-[11px] text-muted-foreground"
																		title={event.work_item_id}
																	>
																		工作项 {event.work_item_id}
																	</span>
																	{event.request_id ? (
																		<Button
																			variant="outline"
																			size="sm"
																			onClick={() =>
																				void openRequestDetail(
																					event.request_id!,
																				)
																			}
																		>
																			请求
																		</Button>
																	) : null}
																	{event.batch_id ? (
																		<Button
																			variant="outline"
																			size="sm"
																			onClick={() =>
																				void openBatchDetail(event.batch_id!)
																			}
																		>
																			批次
																		</Button>
																	) : null}
																	{event.llm_call_ids.map((callId) => (
																		<Button
																			key={callId}
																			variant="outline"
																			size="sm"
																			className="max-w-full font-mono text-[11px]"
																			onClick={() =>
																				onOpenLlmCallDetail(callId)
																			}
																		>
																			{callId}
																		</Button>
																	))}
																	{!event.request_id &&
																	!event.batch_id &&
																	event.llm_call_ids.length === 0 ? (
																		<span className="text-muted-foreground text-xs">
																			-
																		</span>
																	) : null}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3 text-xs">
																{formatLocalDateTime(event.created_at)}
															</TableCell>
														</TableRow>
													))}
												</TableBody>
											</Table>
										</div>
										<div className="space-y-2 lg:hidden">
											{auditEvents.map((event) => (
												<div key={event.id} className="border p-3">
													<div className="flex flex-wrap items-center gap-2">
														<p className="font-mono font-semibold text-sm">
															#{event.attempt_no}
														</p>
														<StatusBadge
															label={translationAttemptEventLabel(
																event.event_type,
															)}
															tone={translationAttemptEventTone(
																event.event_type,
															)}
														/>
														<StatusBadge
															label={translationAttemptResultLabel(event)}
															tone={translationAttemptResultTone(event)}
														/>
													</div>
													<p className="text-muted-foreground mt-1 text-xs">
														{translationAttemptTriggerLabel(event.trigger)} ·{" "}
														{formatLocalDateTime(event.created_at)}
													</p>
													{event.error_summary ? (
														<p className="mt-2 break-words text-sm">
															{event.error_summary}
														</p>
													) : null}
													{event.error_code ||
													event.failure_class ||
													event.next_retry_at ? (
														<p className="text-muted-foreground mt-1 text-xs">
															{[event.error_code, event.failure_class]
																.filter(Boolean)
																.join(" · ") || "-"}
															{event.next_retry_at
																? ` · 下次重试 ${formatLocalDateTime(event.next_retry_at)}`
																: ""}
														</p>
													) : null}
													<div className="mt-3 flex flex-wrap gap-2">
														<span
															className="max-w-full break-all font-mono text-[11px] text-muted-foreground"
															title={event.work_item_id}
														>
															工作项 {event.work_item_id}
														</span>
														{event.request_id ? (
															<Button
																variant="outline"
																size="sm"
																className="min-h-11"
																onClick={() =>
																	void openRequestDetail(event.request_id!)
																}
															>
																请求详情
															</Button>
														) : null}
														{event.batch_id ? (
															<Button
																variant="outline"
																size="sm"
																className="min-h-11"
																onClick={() =>
																	void openBatchDetail(event.batch_id!)
																}
															>
																批次详情
															</Button>
														) : null}
														{event.llm_call_ids.map((callId) => (
															<Button
																key={callId}
																variant="outline"
																size="sm"
																className="min-h-11"
																onClick={() => onOpenLlmCallDetail(callId)}
															>
																LLM 详情
															</Button>
														))}
													</div>
												</div>
											))}
										</div>
									</>
								)}
							</ListSurfaceShell>

							<div className="flex items-center justify-between">
								<p className="text-muted-foreground text-xs">
									第 {auditPage}/{auditTotalPages} 页
								</p>
								<div className="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										className="max-lg:min-h-11"
										disabled={auditPage <= 1 || auditLoadPhase !== "idle"}
										onClick={() =>
											setAuditPage((previous) => Math.max(1, previous - 1))
										}
									>
										上一页
									</Button>
									<Button
										variant="outline"
										size="sm"
										className="max-lg:min-h-11"
										disabled={
											auditPage >= auditTotalPages || auditLoadPhase !== "idle"
										}
										onClick={() =>
											setAuditPage((previous) =>
												Math.min(auditTotalPages, previous + 1),
											)
										}
									>
										下一页
									</Button>
								</div>
							</div>
						</section>
					)}
				</CardContent>
			</Card>

			<Tabs
				value={viewTab}
				onValueChange={(nextValue) =>
					onViewTabChange(nextValue as TranslationViewTab)
				}
				className="space-y-4"
			>
				<TabsList>
					<TabsTrigger value="queue">需求队列</TabsTrigger>
					<TabsTrigger value="history">任务记录</TabsTrigger>
				</TabsList>

				<TabsContent value="queue">
					<Card>
						<CardHeader>
							<CardTitle>需求队列</CardTitle>
						</CardHeader>
						<CardContent className="space-y-4">
							<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
								<FilterSelect
									value={requestStatusFilter}
									onValueChange={(value) => {
										setRequestPage(1);
										setRequestStatusFilter(value);
									}}
									options={TRANSLATION_STATUS_FILTER_OPTIONS}
									placeholder="状态筛选"
									ariaLabel="翻译请求状态筛选"
									className="w-full sm:w-[220px]"
								/>
								<span className="text-muted-foreground text-xs">
									共 {formatCount(requestTotal)} 条
								</span>
							</div>
							<ListSurfaceShell
								state={requestListSurface.state}
								refreshing={requestListSurface.showRefreshing}
								className="space-y-3"
							>
								{requestListSurface.showRefreshing ? (
									<ListRefreshingNotice label="需求队列更新中..." />
								) : null}
								{listError && requests.length > 0 ? (
									<ListInlineError
										title="需求队列刷新失败"
										summary={listError}
										actionLabel="重试"
										onAction={() => void loadRequests(true)}
									/>
								) : null}
								{requestListSurface.state === "blocking-error" ? (
									<ListBlockingErrorState
										title="需求队列加载失败"
										summary={listError ?? "当前无法读取需求队列。"}
										actionLabel="重试"
										onAction={() => void loadRequests()}
									/>
								) : requestListSurface.state === "initial-loading" ? (
									<TranslationTableSkeleton />
								) : requestListSurface.state === "empty" ? (
									<ListEmptyState
										title="暂无需求"
										description="当前筛选条件下没有待展示的翻译请求。"
									/>
								) : (
									<>
										<div className="hidden md:block">
											<Table
												containerClassName="rounded-lg border"
												className="w-full table-fixed text-sm"
											>
												<TableHeader>
													<TableRow>
														<TableHead className="w-[18%]">来源</TableHead>
														<TableHead className="w-[16%]">请求</TableHead>
														<TableHead className="w-[10%]">状态</TableHead>
														<TableHead className="w-[17%]">请求ID</TableHead>
														<TableHead className="w-[13%]">请求人</TableHead>
														<TableHead className="w-[13%]">作用域</TableHead>
														<TableHead className="w-[11%]">更新时间</TableHead>
														<TableHead className="w-[88px] text-right">
															操作
														</TableHead>
													</TableRow>
												</TableHeader>
												<TableBody>
													{requests.map((request) => (
														<TableRow key={request.id}>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap">
																	{request.source}
																</div>
																<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
																	{request.producer_ref}
																</p>
															</TableCell>
															<TableCell className="px-3 py-3">
																<p className="truncate whitespace-nowrap">
																	{request.kind} · {request.variant}
																</p>
																<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
																	entity {request.entity_id} ·{" "}
																	{translationRequestOriginLabel(
																		request.request_origin,
																	)}
																</p>
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap">
																<StatusBadge
																	label={translationRunStatusLabel(
																		request.status,
																	)}
																	tone={translationRunTone(request.status)}
																/>
															</TableCell>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap font-mono text-xs">
																	{request.id}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap font-mono text-xs">
																	{request.requested_by ?? "-"}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap font-mono text-xs">
																	#{request.scope_user_id}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap text-xs">
																{formatLocalDateTime(request.updated_at)}
															</TableCell>
															<TableCell className="px-3 py-3 text-right">
																<Button
																	variant="outline"
																	size="sm"
																	onClick={() =>
																		void openRequestDetail(request.id)
																	}
																>
																	详情
																</Button>
															</TableCell>
														</TableRow>
													))}
												</TableBody>
											</Table>
										</div>
										<div className="space-y-2 md:hidden">
											{requests.map((request) => (
												<div key={request.id} className="rounded-lg border p-3">
													<div className="flex items-center gap-2">
														<p className="truncate whitespace-nowrap font-medium text-sm">
															{request.source}
														</p>
														<StatusBadge
															label={translationRunStatusLabel(request.status)}
															tone={translationRunTone(request.status)}
														/>
													</div>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														{request.kind} · {request.variant} · entity{" "}
														{request.entity_id}
													</p>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														{translationRequestOriginLabel(
															request.request_origin,
														)}{" "}
														· requested_by {request.requested_by ?? "-"}
													</p>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														scope #{request.scope_user_id} · producer_ref{" "}
														{request.producer_ref}
													</p>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														{request.batch_id
															? `batch ${request.batch_id} · `
															: ""}
														更新 {formatLocalDateTime(request.updated_at)}
													</p>
													<div className="mt-2 flex justify-end">
														<Button
															variant="outline"
															size="sm"
															onClick={() => void openRequestDetail(request.id)}
														>
															详情
														</Button>
													</div>
												</div>
											))}
										</div>
									</>
								)}
							</ListSurfaceShell>

							<div className="flex items-center justify-between">
								<p className="text-muted-foreground text-xs">
									第 {requestPage}/{requestTotalPages} 页
								</p>
								<div className="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										disabled={requestPage <= 1 || requestLoadPhase !== "idle"}
										onClick={() =>
											setRequestPage((prev) => Math.max(1, prev - 1))
										}
									>
										上一页
									</Button>
									<Button
										variant="outline"
										size="sm"
										disabled={
											requestPage >= requestTotalPages ||
											requestLoadPhase !== "idle"
										}
										onClick={() =>
											setRequestPage((prev) =>
												Math.min(requestTotalPages, prev + 1),
											)
										}
									>
										下一页
									</Button>
								</div>
							</div>
						</CardContent>
					</Card>
				</TabsContent>

				<TabsContent value="history">
					<Card>
						<CardHeader>
							<CardTitle>任务记录</CardTitle>
						</CardHeader>
						<CardContent className="space-y-4">
							<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
								<FilterSelect
									value={batchStatusFilter}
									onValueChange={(value) => {
										setBatchPage(1);
										setBatchStatusFilter(value);
									}}
									options={TRANSLATION_STATUS_FILTER_OPTIONS}
									placeholder="状态筛选"
									ariaLabel="翻译批次状态筛选"
									className="w-full sm:w-[220px]"
								/>
								<span className="text-muted-foreground text-xs">
									共 {formatCount(batchTotal)} 条
								</span>
							</div>
							<ListSurfaceShell
								state={batchListSurface.state}
								refreshing={batchListSurface.showRefreshing}
								className="space-y-3"
							>
								{batchListSurface.showRefreshing ? (
									<ListRefreshingNotice label="任务记录更新中..." />
								) : null}
								{listError && batches.length > 0 ? (
									<ListInlineError
										title="任务记录刷新失败"
										summary={listError}
										actionLabel="重试"
										onAction={() => void loadBatches(true)}
									/>
								) : null}
								{batchListSurface.state === "blocking-error" ? (
									<ListBlockingErrorState
										title="任务记录加载失败"
										summary={listError ?? "当前无法读取翻译任务记录。"}
										actionLabel="重试"
										onAction={() => void loadBatches()}
									/>
								) : batchListSurface.state === "initial-loading" ? (
									<TranslationTableSkeleton />
								) : batchListSurface.state === "empty" ? (
									<ListEmptyState
										title="暂无任务记录"
										description="当前筛选条件下没有匹配的翻译批次记录。"
									/>
								) : (
									<>
										<div className="hidden md:block">
											<Table
												containerClassName="rounded-lg border"
												className="w-full table-fixed text-sm"
											>
												<TableHeader>
													<TableRow>
														<TableHead className="w-[11%]">触发原因</TableHead>
														<TableHead className="w-[11%]">状态</TableHead>
														<TableHead className="w-[7%]">槽位</TableHead>
														<TableHead className="w-[7%]">请求数</TableHead>
														<TableHead className="w-[7%]">Items</TableHead>
														<TableHead className="w-[9%]">预算</TableHead>
														<TableHead className="w-[20%]">批次ID</TableHead>
														<TableHead className="w-[10%]">更新时间</TableHead>
														<TableHead className="w-[88px] text-right">
															操作
														</TableHead>
													</TableRow>
												</TableHeader>
												<TableBody>
													{batches.map((batch) => (
														<TableRow key={batch.id}>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap">
																	{batch.trigger_reason}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap">
																<div className="flex flex-wrap items-center gap-2">
																	<StatusBadge
																		label={translationRunStatusLabel(
																			batch.status,
																		)}
																		tone={translationRunTone(batch.status)}
																	/>
																	<StatusBadge
																		label={batch.business_outcome.label}
																		tone={translationBusinessOutcomeTone(
																			batch.business_outcome.code,
																		)}
																	/>
																</div>
																<p className="text-muted-foreground mt-1 whitespace-normal text-[11px] leading-5">
																	{translationBatchResultSummaryText(
																		batch.result_summary,
																	)}
																</p>
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap">
																{translationWorkerSlotLabel(batch.worker_slot)}
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap text-sm">
																{formatCount(batch.request_count)}
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap text-sm">
																{formatCount(batch.item_count)}
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap text-sm">
																{formatCount(batch.estimated_input_tokens)}
															</TableCell>
															<TableCell className="px-3 py-3">
																<div className="truncate whitespace-nowrap font-mono text-xs">
																	{batch.id}
																</div>
															</TableCell>
															<TableCell className="px-3 py-3 whitespace-nowrap text-xs">
																{formatLocalDateTime(batch.updated_at)}
															</TableCell>
															<TableCell className="px-3 py-3 text-right">
																<Button
																	variant="outline"
																	size="sm"
																	onClick={() => void openBatchDetail(batch.id)}
																>
																	详情
																</Button>
															</TableCell>
														</TableRow>
													))}
												</TableBody>
											</Table>
										</div>
										<div className="space-y-2 md:hidden">
											{batches.map((batch) => (
												<div key={batch.id} className="rounded-lg border p-3">
													<div className="flex items-center gap-2">
														<p className="truncate whitespace-nowrap font-medium text-sm">
															{batch.trigger_reason}
														</p>
														<StatusBadge
															label={translationRunStatusLabel(batch.status)}
															tone={translationRunTone(batch.status)}
														/>
														<StatusBadge
															label={batch.business_outcome.label}
															tone={translationBusinessOutcomeTone(
																batch.business_outcome.code,
															)}
														/>
													</div>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														{translationWorkerSlotLabel(batch.worker_slot)} ·
														请求 {formatCount(batch.request_count)} · work items{" "}
														{formatCount(batch.item_count)}
													</p>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap text-xs">
														预算 {formatCount(batch.estimated_input_tokens)}{" "}
														tokens · 更新{" "}
														{formatLocalDateTime(batch.updated_at)}
													</p>
													<p className="text-muted-foreground mt-1 text-xs">
														{translationBatchResultSummaryText(
															batch.result_summary,
														)}
													</p>
													<p className="text-muted-foreground mt-1 truncate whitespace-nowrap font-mono text-[11px]">
														{batch.id}
													</p>
													<div className="mt-2 flex justify-end">
														<Button
															variant="outline"
															size="sm"
															onClick={() => void openBatchDetail(batch.id)}
														>
															详情
														</Button>
													</div>
												</div>
											))}
										</div>
									</>
								)}
							</ListSurfaceShell>

							<div className="flex items-center justify-between">
								<p className="text-muted-foreground text-xs">
									第 {batchPage}/{batchTotalPages} 页
								</p>
								<div className="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										disabled={batchPage <= 1 || batchLoadPhase !== "idle"}
										onClick={() =>
											setBatchPage((prev) => Math.max(1, prev - 1))
										}
									>
										上一页
									</Button>
									<Button
										variant="outline"
										size="sm"
										disabled={
											batchPage >= batchTotalPages || batchLoadPhase !== "idle"
										}
										onClick={() =>
											setBatchPage((prev) =>
												Math.min(batchTotalPages, prev + 1),
											)
										}
									>
										下一页
									</Button>
								</div>
							</div>
						</CardContent>
					</Card>
				</TabsContent>
			</Tabs>

			<Sheet
				open={Boolean(drawer)}
				onOpenChange={(open) => {
					if (!open) {
						setDrawer(null);
					}
				}}
			>
				<SheetContent
					side="right"
					showCloseButton={false}
					className="w-full gap-0 overflow-y-auto p-0 sm:max-w-3xl"
				>
					<SheetHeader className="gap-3 border-b px-5 py-4 text-left">
						<div className="flex items-start justify-between gap-3">
							<div className="min-w-0 space-y-2">
								<SheetTitle className="text-lg">
									{drawer?.kind === "batch"
										? "翻译批次详情"
										: drawer?.kind === "worker"
											? "工作者详情"
											: "翻译请求详情"}
								</SheetTitle>
								<SheetDescription>
									{drawer?.kind === "batch"
										? "查看批次 item、工作者槽位、错误原因与关联 LLM 调用。"
										: drawer?.kind === "worker"
											? "查看当前槽位状态、负载与关联批次。"
											: "查看单条请求结果与 fan-out 归属。"}
								</SheetDescription>
							</div>
							<Button variant="outline" onClick={() => setDrawer(null)}>
								关闭
							</Button>
						</div>
					</SheetHeader>
					<div className="space-y-4 px-5 py-4">
						{drawerLoading ? (
							<LoadingMessage>正在加载详情...</LoadingMessage>
						) : drawer?.kind === "request" && requestDetail ? (
							<>
								<div className="grid gap-2 md:grid-cols-2">
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">请求状态</p>
										<p className="mt-1 font-medium">
											{translationRunStatusLabel(requestDetail.request.status)}
										</p>
										<p className="text-muted-foreground mt-1 text-xs">
											来源类型{" "}
											{translationRequestOriginLabel(
												requestDetail.request.request_origin,
											)}
										</p>
									</div>
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">
											来源 / 请求人
										</p>
										<p className="mt-1 font-medium">
											{requestDetail.request.source}
										</p>
										<p className="text-muted-foreground mt-1 text-xs">
											requested_by {requestDetail.request.requested_by ?? "-"} ·
											scope #{requestDetail.request.scope_user_id}
										</p>
									</div>
								</div>
								<div className="rounded-lg border p-3">
									<div className="flex flex-wrap items-center gap-2">
										<p className="font-medium text-sm">
											{requestDetail.result.kind} ·{" "}
											{requestDetail.result.variant}
										</p>
										<StatusBadge
											label={
												translationResultBadge(
													requestDetail.result.status,
													requestDetail.request.status,
												).label
											}
											tone={
												translationResultBadge(
													requestDetail.result.status,
													requestDetail.request.status,
												).tone
											}
										/>
									</div>
									<p className="text-muted-foreground mt-1 text-xs">
										entity {requestDetail.result.entity_id} · producer_ref{" "}
										{requestDetail.result.producer_ref}
									</p>
									{requestDetail.result.title_zh ||
									requestDetail.result.summary_md ||
									requestDetail.result.body_md ? (
										<div className="text-muted-foreground mt-2 space-y-1 text-xs">
											{requestDetail.result.title_zh ? (
												<p>标题：{requestDetail.result.title_zh}</p>
											) : null}
											{requestDetail.result.summary_md ? (
												<p>摘要：{requestDetail.result.summary_md}</p>
											) : null}
											{requestDetail.result.body_md ? (
												<p>正文：{requestDetail.result.body_md}</p>
											) : null}
										</div>
									) : null}
									<div className="mt-2 flex flex-wrap items-center gap-2">
										{requestDetail.result.batch_id ? (
											<Button
												variant="outline"
												size="sm"
												onClick={() =>
													void openBatchDetail(requestDetail.result.batch_id!)
												}
											>
												查看批次
											</Button>
										) : null}
										{translationErrorSummaryText(requestDetail.result) ? (
											<div className="space-y-1 text-xs">
												<span className="text-destructive block">
													{translationErrorSummaryText(requestDetail.result)}
												</span>
												{requestDetail.result.error_code ? (
													<span className="text-muted-foreground font-mono block text-[11px]">
														{requestDetail.result.error_code}
													</span>
												) : null}
												{translationErrorDetailText(requestDetail.result) ? (
													<span className="text-muted-foreground block">
														{translationErrorDetailText(requestDetail.result)}
													</span>
												) : null}
											</div>
										) : null}
									</div>
								</div>
							</>
						) : drawer?.kind === "worker" && selectedWorker ? (
							<>
								<div className="grid gap-2 md:grid-cols-2">
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">工作者</p>
										<p className="mt-1 font-medium">
											{translationWorkerSlotLabel(selectedWorker.worker_slot)} ·{" "}
											{translationWorkerKindLabel(selectedWorker.worker_kind)}
										</p>
										<p className="text-muted-foreground mt-1 font-mono text-[11px]">
											{selectedWorker.worker_id}
										</p>
									</div>
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">当前状态</p>
										<div className="mt-1">
											<StatusBadge
												label={translationRunStatusLabel(selectedWorker.status)}
												tone={translationRunTone(selectedWorker.status)}
											/>
										</div>
										<p className="text-muted-foreground mt-1 text-xs">
											最近更新 {formatLocalDateTime(selectedWorker.updated_at)}
										</p>
									</div>
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">当前负载</p>
										<p className="mt-1 font-medium">
											{formatCount(selectedWorker.request_count)} requests ·{" "}
											{formatCount(selectedWorker.work_item_count)} items
										</p>
										<p className="text-muted-foreground mt-1 text-xs">
											trigger {selectedWorker.trigger_reason ?? "-"}
										</p>
									</div>
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">当前批次</p>
										<p className="mt-1 font-medium">
											{selectedWorker.current_batch_id ?? "-"}
										</p>
										<p className="text-muted-foreground mt-1 text-xs">
											槽位{" "}
											{translationWorkerSlotLabel(selectedWorker.worker_slot)}
										</p>
									</div>
								</div>

								<div className="rounded-lg border p-3">
									<div className="flex flex-wrap items-center justify-between gap-2">
										<div>
											<p className="text-muted-foreground text-xs">
												错误与跳转
											</p>
											<p className="mt-1 text-sm">
												{translationErrorSummaryText(selectedWorker) ??
													"当前没有错误信息。"}
											</p>
											{selectedWorker.error_code ? (
												<p className="text-muted-foreground mt-1 font-mono text-[11px]">
													{selectedWorker.error_code}
												</p>
											) : null}
											{translationErrorDetailText(selectedWorker) ? (
												<p className="text-muted-foreground mt-1 text-xs">
													{translationErrorDetailText(selectedWorker)}
												</p>
											) : null}
										</div>
										{selectedWorker.current_batch_id ? (
											<Button
												variant="outline"
												size="sm"
												onClick={() =>
													void openBatchDetail(selectedWorker.current_batch_id!)
												}
											>
												查看当前批次
											</Button>
										) : null}
									</div>
								</div>
							</>
						) : drawer?.kind === "batch" && batchDetail ? (
							<>
								<div className="grid gap-2 md:grid-cols-2">
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">批次状态</p>
										<div className="mt-1 flex flex-wrap items-center gap-2">
											<StatusBadge
												label={translationRunStatusLabel(
													batchDetail.batch.status,
												)}
												tone={translationRunTone(batchDetail.batch.status)}
											/>
											<StatusBadge
												label={batchDetail.batch.business_outcome.label}
												tone={translationBusinessOutcomeTone(
													batchDetail.batch.business_outcome.code,
												)}
											/>
										</div>
										<p className="text-muted-foreground mt-1 text-xs">
											{batchDetail.batch.trigger_reason}
										</p>
										<p className="text-muted-foreground mt-1 text-xs leading-5">
											{batchDetail.batch.business_outcome.message}
										</p>
									</div>
									<div className="rounded-lg border p-3">
										<p className="text-muted-foreground text-xs">
											槽位 / 请求数
										</p>
										<p className="mt-1 font-medium">
											{translationWorkerSlotLabel(
												batchDetail.batch.worker_slot,
											)}{" "}
											· {formatCount(batchDetail.batch.request_count)} requests
										</p>
										<p className="text-muted-foreground mt-1 text-xs">
											items {formatCount(batchDetail.batch.item_count)} ·{" "}
											{formatCount(batchDetail.batch.estimated_input_tokens)}{" "}
											tokens
										</p>
										<p className="text-muted-foreground mt-1 text-xs leading-5">
											{translationBatchResultSummaryText(
												batchDetail.batch.result_summary,
											)}
										</p>
									</div>
								</div>
								<div className="space-y-2">
									<p className="text-muted-foreground text-xs">批次条目</p>
									{batchDetail.items.map((item) => (
										<div
											key={`${item.work_item_id ?? "batch-item"}:${item.entity_id}:${item.kind}:${item.variant}`}
											className="rounded-lg border p-3"
										>
											<div className="flex flex-wrap items-center gap-2">
												<p className="font-medium text-sm">
													{item.kind} · {item.variant}
												</p>
												<StatusBadge
													label={
														translationResultBadge(
															item.status,
															batchDetail.batch.status,
														).label
													}
													tone={
														translationResultBadge(
															item.status,
															batchDetail.batch.status,
														).tone
													}
												/>
											</div>
											<p className="text-muted-foreground mt-1 text-xs">
												entity {item.entity_id} · fan-out batch{" "}
												{item.batch_id ?? "-"}
											</p>
											{translationErrorSummaryText(item) ? (
												<p className="text-destructive mt-1 text-xs">
													{translationErrorSummaryText(item)}
												</p>
											) : null}
											{item.error_code ? (
												<p className="text-muted-foreground mt-1 font-mono text-[11px]">
													{item.error_code}
												</p>
											) : null}
											{translationErrorDetailText(item) ? (
												<p className="text-muted-foreground mt-1 text-xs">
													{translationErrorDetailText(item)}
												</p>
											) : null}
										</div>
									))}
								</div>
								<div className="space-y-2 border-t pt-4">
									<div className="flex items-center justify-between gap-2">
										<p className="text-muted-foreground text-xs">
											关联 LLM 调用
										</p>
										<span className="text-muted-foreground text-xs">
											{formatCount(batchDetail.llm_calls.length)} 条
										</span>
									</div>
									{batchDetail.llm_calls.length === 0 ? (
										<p className="text-muted-foreground text-sm">
											暂无关联 LLM 调用。
										</p>
									) : (
										batchDetail.llm_calls.map((call) => (
											<div key={call.id} className="rounded-lg border p-3">
												<div className="flex flex-wrap items-center justify-between gap-2">
													<div>
														<p className="font-medium text-sm">{call.source}</p>
														<p className="text-muted-foreground mt-1 font-mono text-[11px]">
															{call.id}
														</p>
														<p className="text-muted-foreground mt-1 text-xs">
															等待 {formatDurationMs(call.scheduler_wait_ms)} ·
															耗时 {formatDurationMs(call.duration_ms)}
														</p>
													</div>
													<Button
														variant="outline"
														size="sm"
														onClick={() => onOpenLlmCallDetail(call.id)}
													>
														打开 LLM 详情
													</Button>
												</div>
											</div>
										))
									)}
								</div>
							</>
						) : (
							<p className="text-muted-foreground text-sm">未找到详情数据。</p>
						)}
					</div>
				</SheetContent>
			</Sheet>

			<Dialog
				open={settingsDialogOpen}
				onOpenChange={(open) => {
					setSettingsDialogOpen(open);
					if (!open) {
						setSettingsSaveError(null);
					}
				}}
			>
				<DialogContent className="max-w-md">
					<DialogHeader>
						<DialogTitle>配置翻译 worker 数量</DialogTitle>
						<DialogDescription>
							保存后立即生效；缩容不会打断当前批次，超出的 worker
							会在当前工作完成后自然退场。
						</DialogDescription>
					</DialogHeader>

					<div className="space-y-4">
						<div className="space-y-2">
							<Label htmlFor="translation-general-worker-concurrency">
								通用 worker 数量
							</Label>
							<Input
								id="translation-general-worker-concurrency"
								type="number"
								min={1}
								step={1}
								inputMode="numeric"
								value={generalWorkerInput}
								onChange={(event) => setGeneralWorkerInput(event.target.value)}
							/>
						</div>
						<div className="space-y-2">
							<Label htmlFor="translation-dedicated-worker-concurrency">
								用户专用 worker 数量
							</Label>
							<Input
								id="translation-dedicated-worker-concurrency"
								type="number"
								min={1}
								step={1}
								inputMode="numeric"
								value={dedicatedWorkerInput}
								onChange={(event) =>
									setDedicatedWorkerInput(event.target.value)
								}
							/>
						</div>
						{settingsSaveError ? (
							<p className="text-destructive text-sm">{settingsSaveError}</p>
						) : (
							<p className="text-muted-foreground text-xs">
								工作者板会按通用 worker 在前、用户专用 worker
								在后的顺序连续编号。
							</p>
						)}
					</div>

					<DialogFooter>
						<Button
							type="button"
							variant="outline"
							onClick={() => setSettingsDialogOpen(false)}
							disabled={settingsSaving}
						>
							取消
						</Button>
						<Button
							type="button"
							onClick={() => void saveSettings()}
							disabled={settingsSaving}
						>
							{settingsSaving ? "保存中…" : "保存设置"}
						</Button>
					</DialogFooter>
				</DialogContent>
			</Dialog>
		</>
	);
}

type SubscriptionWorkflowStage = {
	id: string;
	label: string;
	description: string;
	skipped?: boolean;
	total: number;
	succeeded: number;
	done: number;
	failed: number;
	meta: Array<[string, string]>;
};

const SUBSCRIPTION_PROGRESS_SEGMENT_TONES = {
	succeeded: taskStatusTone("succeeded").dotClass,
	failed: taskStatusTone("failed").dotClass,
	pending: "bg-muted-foreground/35",
} as const;

function subscriptionProgressSegments(stage: SubscriptionWorkflowStage) {
	if (stage.total <= 0) return [];
	const succeeded = Math.max(0, Math.min(stage.succeeded, stage.total));
	const failed = Math.max(0, Math.min(stage.failed, stage.total - succeeded));
	const pending = Math.max(0, stage.total - succeeded - failed);
	return [
		{
			key: "succeeded",
			label: "成功",
			value: succeeded,
			className: SUBSCRIPTION_PROGRESS_SEGMENT_TONES.succeeded,
		},
		{
			key: "failed",
			label: "失败",
			value: failed,
			className: SUBSCRIPTION_PROGRESS_SEGMENT_TONES.failed,
		},
		{
			key: "pending",
			label: "剩余",
			value: pending,
			className: SUBSCRIPTION_PROGRESS_SEGMENT_TONES.pending,
		},
	].filter((segment) => segment.value > 0);
}

function subscriptionProgressSummary(stage: SubscriptionWorkflowStage) {
	if (stage.skipped) return `${stage.label} 阶段已跳过，未产生工作项`;
	const segments = subscriptionProgressSegments(stage);
	if (segments.length === 0) return `${stage.label} 阶段暂无结果数据`;
	return `${stage.label} 阶段结果分布：${segments
		.map((segment) => `${segment.label} ${formatCount(segment.value)}`)
		.join("，")}`;
}

function subscriptionStageTone(
	stage: SubscriptionWorkflowStage,
): TaskStatusTone {
	if (stage.skipped) return taskStatusTone("skipped");
	if (stage.failed > 0) return taskStatusTone("failed");
	if (stage.total > 0 && stage.done >= stage.total) {
		return taskStatusTone("succeeded");
	}
	if (stage.done > 0) return taskStatusTone("running");
	return taskStatusTone("queued");
}

function subscriptionStageStatusLabel(stage: SubscriptionWorkflowStage) {
	if (stage.skipped) return "已跳过";
	if (stage.failed > 0) return "部分失败";
	if (stage.total > 0 && stage.done >= stage.total) return "完成";
	if (stage.done > 0) return "运行中";
	return "等待";
}

function subscriptionStagePending(stage: SubscriptionWorkflowStage) {
	return Math.max(0, stage.total - stage.succeeded - stage.failed);
}

function subscriptionBusinessStatus(
	task: AdminRealtimeTaskItem,
	diagnostics: AdminSyncSubscriptionsDiagnostics | null | undefined,
	businessOutcome: AdminBusinessOutcome | null | undefined,
	stages: SubscriptionWorkflowStage[],
) {
	if (task.status === "queued") return "queued";
	if (task.status === "running") return "running";
	if (diagnostics?.skipped || task.skipped) return "skipped";
	if (task.status === "failed") return "failed";
	if (!diagnostics || !businessOutcome) return "diagnostics_missing";
	if (task.status === "canceled") return "canceled";
	if (businessOutcome.code === "failed") return "failed";
	if (businessOutcome.code === "disabled") return "skipped";
	if (businessOutcome.code === "unknown") return "running";

	const hasFailed = stages.some((stage) => stage.failed > 0);
	const hasPending = stages.some(
		(stage) => !stage.skipped && subscriptionStagePending(stage) > 0,
	);
	if (
		hasFailed ||
		hasPending ||
		diagnostics.critical_events > 0 ||
		businessOutcome.code === "partial"
	) {
		return "partial";
	}

	return "succeeded";
}

function subscriptionBusinessStatusLabel(status: string) {
	switch (status) {
		case "queued":
			return "排队中";
		case "running":
			return "运行中";
		case "partial":
			return "部分完成";
		case "failed":
			return "失败";
		case "canceled":
			return "已取消";
		case "skipped":
			return "已跳过";
		case "succeeded":
			return "成功";
		case "diagnostics_missing":
			return "诊断未加载";
		default:
			return status;
	}
}

function subscriptionBusinessStatusTone(status: string): TaskStatusTone {
	if (status === "partial" || status === "diagnostics_missing") {
		return taskStatusTone("queued");
	}
	return taskStatusTone(status);
}

function subscriptionRunTaskSummary(
	task: AdminSubscriptionRunItem["tasks"][number],
): string | null {
	if (
		task.task_type === "sync.releases" ||
		task.task_type === "sync.subscriptions"
	) {
		if (task.repositories == null && task.releases == null) return null;
		return `仓库 ${formatCount(task.repositories)} · Release ${formatCount(task.releases)}`;
	}
	if (task.notifications == null) return null;
	return `通知 ${formatCount(task.notifications)}`;
}

function buildSubscriptionWorkflowStages(
	diagnostics: AdminSyncSubscriptionsDiagnostics | null | undefined,
): SubscriptionWorkflowStage[] {
	if (!diagnostics) return [];

	const skipReason =
		diagnostics.skip_reason === "previous_run_active"
			? "上一轮仍在执行"
			: (diagnostics.skip_reason ?? "本轮未执行");
	if (diagnostics.skipped) {
		const skippedStage = (
			id: string,
			label: string,
			description: string,
			meta: Array<[string, string]> = [],
		): SubscriptionWorkflowStage => ({
			id,
			label,
			description,
			skipped: true,
			total: 0,
			succeeded: 0,
			done: 0,
			failed: 0,
			meta: [["跳过原因", skipReason], ...meta],
		});
		return [
			skippedStage("repo", "Repo Collect", "本轮未聚合可见仓库。"),
			skippedStage("release", "Release Queue", "本轮未派发 release workers。"),
			skippedStage("social", "Social", "本轮未同步社交事件。"),
			skippedStage(
				"notifications",
				"Notifications",
				"本轮未同步 GitHub Inbox。",
			),
		];
	}

	const releaseDone =
		diagnostics.release.succeeded_repos + diagnostics.release.failed_repos;
	const socialDone =
		diagnostics.social.succeeded_users + diagnostics.social.failed_users;
	const notificationsDone =
		diagnostics.notifications.succeeded_users +
		diagnostics.notifications.failed_users;

	return [
		{
			id: "repo",
			label: "Repo Collect",
			description: "从任务开始时已物化的可见仓库聚合共享 Release 抓取队列。",
			total: diagnostics.release.total_repos,
			succeeded: diagnostics.release.total_repos,
			done: diagnostics.release.total_repos,
			failed: 0,
			meta: [["待抓取仓库", formatCount(diagnostics.release.total_repos)]],
		},
		{
			id: "release",
			label: "Release Queue",
			description: "由 release workers 抓取仓库 releases，304 可快速完成。",
			total: diagnostics.release.total_repos,
			succeeded: diagnostics.release.succeeded_repos,
			done: releaseDone,
			failed: diagnostics.release.failed_repos,
			meta: [
				["成功仓库", formatCount(diagnostics.release.succeeded_repos)],
				["失败仓库", formatCount(diagnostics.release.failed_repos)],
				["候选异常", formatCount(diagnostics.release.candidate_failures)],
				["扫描 Releases", formatCount(diagnostics.release.fetched_count)],
				[
					"新增 / 更新",
					`${formatCount(diagnostics.release.inserted_count)} / ${formatCount(diagnostics.release.updated_count)}`,
				],
				["未变", formatCount(diagnostics.release.unchanged_count)],
			],
		},
		{
			id: "social",
			label: "Social",
			description:
				"同步社交事件，ReleaseEvent 会优先触发对应仓库的 Release 抓取。",
			total: diagnostics.social.total_users,
			succeeded: diagnostics.social.succeeded_users,
			done: socialDone,
			failed: diagnostics.social.failed_users,
			meta: [
				["Repo stars", formatCount(diagnostics.social.repo_stars)],
				["Followers", formatCount(diagnostics.social.followers)],
				["Events", formatCount(diagnostics.social.events)],
			],
		},
		{
			id: "notifications",
			label: "Notifications",
			description: "同步 GitHub Inbox 通知线程并修复目标 URL。",
			total: diagnostics.notifications.total_users,
			succeeded: diagnostics.notifications.succeeded_users,
			done: notificationsDone,
			failed: diagnostics.notifications.failed_users,
			meta: [
				["成功用户", formatCount(diagnostics.notifications.succeeded_users)],
				["失败用户", formatCount(diagnostics.notifications.failed_users)],
				["通知", formatCount(diagnostics.notifications.notifications)],
			],
		},
	];
}

function SubscriptionWorkflowDetailPage(props: {
	detail: AdminRealtimeTaskDetailResponse | null;
	loading: boolean;
	taskEvents: Array<{
		event: AdminTaskEventItem;
		presentation: EventPresentation;
	}>;
	runtimeConfig: AdminSyncRuntimeConfigResponse | null;
	relatedLlmCalls: AdminLlmCallItem[];
	relatedLlmCallsLoading: boolean;
	onBack: () => void;
	onOpenSettings: () => void;
	onOpenLlmCallDetail: (callId: string) => void;
}) {
	const {
		detail,
		loading,
		onBack,
		onOpenLlmCallDetail,
		onOpenSettings,
		relatedLlmCalls,
		relatedLlmCallsLoading,
		runtimeConfig,
		taskEvents,
	} = props;
	const diagnostics = detail?.diagnostics?.sync_subscriptions ?? null;
	const businessOutcome = detail?.diagnostics?.business_outcome ?? null;
	const stages = buildSubscriptionWorkflowStages(diagnostics);
	const displayStatus = detail
		? subscriptionBusinessStatus(
				detail.task,
				diagnostics,
				businessOutcome,
				stages,
			)
		: "";
	const tone = subscriptionBusinessStatusTone(displayStatus);
	const recentFailures = diagnostics?.recent_events.filter(
		(event) => event.severity === "error" || event.severity === "warning",
	);
	const failedStages = stages.filter((stage) => stage.failed > 0);

	if (loading && !detail) {
		return <LoadingMessage>正在加载订阅同步详情...</LoadingMessage>;
	}

	if (!detail) {
		return (
			<Card>
				<CardContent className="space-y-3 py-6">
					<p className="text-muted-foreground text-sm">未找到订阅同步任务。</p>
					<Button variant="outline" onClick={onBack}>
						<ArrowLeft className="size-4" />
						返回列表
					</Button>
				</CardContent>
			</Card>
		);
	}

	return (
		<div className="space-y-4">
			<div className="flex flex-col gap-3 lg:flex-row lg:items-start lg:justify-between">
				<div className="min-w-0 space-y-2">
					<Button variant="ghost" className="-ml-2 gap-2" onClick={onBack}>
						<ArrowLeft className="size-4" />
						返回订阅同步列表
					</Button>
					<div className="space-y-1">
						<div className="flex flex-wrap items-center gap-2">
							<h2 className="font-semibold text-xl">订阅同步工作流详情</h2>
							<StatusBadge
								label={subscriptionBusinessStatusLabel(displayStatus)}
								tone={tone}
							/>
							<Badge variant="outline">sync.subscriptions</Badge>
						</div>
						<p className="text-muted-foreground truncate font-mono text-xs">
							{detail.task.id}
						</p>
					</div>
				</div>
				<Button
					type="button"
					variant="outline"
					size="icon"
					aria-label="配置订阅同步设置"
					onClick={onOpenSettings}
					disabled={!runtimeConfig}
				>
					<Settings2 />
				</Button>
			</div>

			<div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
				<div className="rounded-lg border bg-card/70 p-3">
					<p className="text-muted-foreground text-xs">业务结果</p>
					<p className="mt-1 text-sm font-semibold">
						{businessOutcome?.label ?? "-"}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						{businessOutcome?.message ?? "暂无业务结果"}
					</p>
				</div>
				<div className="rounded-lg border bg-card/70 p-3">
					<p className="text-muted-foreground text-xs">Release workers</p>
					<p className="mt-1 text-sm font-semibold">
						{formatCount(runtimeConfig?.repo_release_worker_concurrency)}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						运行时配置，保存后热生效
					</p>
				</div>
				<div className="rounded-lg border bg-card/70 p-3">
					<p className="text-muted-foreground text-xs">关键失败</p>
					<p className="mt-1 text-sm font-semibold">
						{formatCount(diagnostics?.critical_events)}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						失败/告警事件 {formatCount(recentFailures?.length)}
					</p>
				</div>
				<div className="rounded-lg border bg-card/70 p-3">
					<p className="text-muted-foreground text-xs">创建 / 完成</p>
					<p className="mt-1 text-sm font-semibold">
						{formatLocalHm(detail.task.created_at)} /{" "}
						{formatLocalHm(detail.task.finished_at)}
					</p>
					<p className="text-muted-foreground mt-1 text-xs">
						来源 {sourceLabel(detail.task.source)}
					</p>
				</div>
			</div>

			{failedStages.length > 0 ? (
				<div className="rounded-lg border bg-card/70 px-3 py-2">
					<div className="flex flex-col gap-2 lg:flex-row lg:items-center lg:justify-between">
						<div className="min-w-0">
							<p className="font-medium text-sm">失败焦点</p>
							<p className="text-muted-foreground text-xs">
								优先检查这些阶段的失败项与关键事件。
							</p>
						</div>
						<div className="flex flex-wrap gap-2">
							{failedStages.map((stage) => (
								<a
									key={stage.id}
									href={`#subscription-stage-${stage.id}`}
									className="inline-flex items-center gap-1.5 rounded-md border bg-background px-2.5 py-1 text-xs transition-colors hover:bg-muted"
								>
									<span>{stage.label}</span>
									<span className="font-mono font-semibold">
										{formatCount(stage.failed)}
									</span>
								</a>
							))}
						</div>
					</div>
				</div>
			) : null}

			<Card>
				<CardHeader>
					<div className="flex flex-wrap items-center justify-between gap-2">
						<CardTitle>阶段总览</CardTitle>
						{diagnostics ? (
							<span
								className="text-muted-foreground text-xs"
								data-testid="subscription-detail-user-scope"
							>
								适用用户 {formatCount(diagnostics.collect.total_users)}
							</span>
						) : null}
					</div>
				</CardHeader>
				<CardContent className="space-y-3">
					{stages.map((stage, index) => {
						const stageTone = subscriptionStageTone(stage);
						const segments = subscriptionProgressSegments(stage);
						const progressSummary = subscriptionProgressSummary(stage);
						const stageMetrics = [
							...stage.meta,
							[
								"工作项",
								`${formatCount(stage.done)} / ${formatCount(stage.total)}`,
							],
							["失败", formatCount(stage.failed)],
						] satisfies Array<[string, string]>;
						return (
							<div
								id={`subscription-stage-${stage.id}`}
								key={stage.id}
								className="scroll-mt-4 rounded-lg border bg-card/70 p-4"
							>
								<div className="grid gap-4 xl:grid-cols-[minmax(180px,220px)_minmax(0,1fr)]">
									<div className="min-w-0 space-y-2">
										<div className="flex flex-wrap items-center gap-2">
											<span className="rounded-md border bg-background px-2 py-0.5 font-mono text-[11px]">
												{String(index + 1).padStart(2, "0")}
											</span>
											<StatusBadge
												label={subscriptionStageStatusLabel(stage)}
												tone={stageTone}
											/>
										</div>
										<div className="space-y-1">
											<p className="font-medium text-sm">{stage.label}</p>
											<p className="text-muted-foreground text-xs leading-relaxed">
												{stage.description}
											</p>
										</div>
									</div>
									<div className="min-w-0 space-y-3">
										<div
											className="flex h-2 overflow-hidden rounded-full bg-muted"
											role="img"
											aria-label={progressSummary}
										>
											{segments.length > 0 ? (
												segments.map((segment) => (
													<div
														key={segment.key}
														className={`h-full ${segment.className}`}
														style={{
															flexBasis: `${(segment.value / stage.total) * 100}%`,
														}}
														title={`${segment.label}: ${formatCount(segment.value)}`}
													/>
												))
											) : (
												<div className="h-full w-full bg-muted-foreground/20" />
											)}
										</div>
										<div className="grid gap-2 [grid-template-columns:repeat(auto-fit,minmax(132px,1fr))]">
											{stageMetrics.map(([label, value]) => (
												<div
													key={label}
													className="grid min-h-12 content-between rounded-md bg-background/55 px-3 py-2"
												>
													<p className="text-muted-foreground text-[11px]">
														{label}
													</p>
													<p className="truncate font-mono text-xs font-semibold">
														{value}
													</p>
												</div>
											))}
										</div>
									</div>
								</div>
							</div>
						);
					})}
				</CardContent>
			</Card>

			<div className="grid gap-4 xl:grid-cols-[minmax(0,1fr)_360px]">
				<Card>
					<CardHeader>
						<CardTitle>最近关键事件</CardTitle>
					</CardHeader>
					<CardContent className="space-y-2">
						{diagnostics?.recent_events.length ? (
							diagnostics.recent_events.map((event) => (
								<div
									key={event.id}
									className="rounded-lg border bg-card/70 p-3"
								>
									<div className="flex flex-wrap items-center gap-2">
										<Badge variant="outline">{event.stage}</Badge>
										<span className="font-mono text-xs">
											{event.event_type}
										</span>
										<span className="text-muted-foreground text-xs">
											{formatLocalDateTime(event.created_at)}
										</span>
									</div>
									<p className="mt-1 text-sm">{event.message ?? "-"}</p>
									<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
										{event.repo_full_name ?? event.user_id ?? "-"} · attempt{" "}
										{event.attempt} ·{" "}
										{event.recoverable ? "recoverable" : "terminal"}
									</p>
								</div>
							))
						) : (
							<p className="text-muted-foreground text-sm">暂无关键事件。</p>
						)}
					</CardContent>
				</Card>

				<Card>
					<CardHeader>
						<CardTitle>子任务 / Worker 关联</CardTitle>
					</CardHeader>
					<CardContent className="space-y-2">
						{relatedLlmCallsLoading ? (
							<LoadingMessage>正在加载关联调用...</LoadingMessage>
						) : relatedLlmCalls.length === 0 ? (
							<p className="text-muted-foreground text-sm">
								暂无关联 LLM 调用。
							</p>
						) : (
							relatedLlmCalls.map((call) => (
								<div key={call.id} className="rounded-lg border p-3">
									<div className="flex flex-wrap items-center justify-between gap-2">
										<div className="min-w-0">
											<p className="truncate font-medium text-sm">
												{call.source}
											</p>
											<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
												{call.id}
											</p>
											<p className="text-muted-foreground mt-1 text-xs">
												等待 {formatDurationMs(call.scheduler_wait_ms)} · 耗时{" "}
												{formatDurationMs(call.duration_ms)}
											</p>
										</div>
										<Button
											variant="outline"
											size="sm"
											onClick={() => onOpenLlmCallDetail(call.id)}
										>
											详情
										</Button>
									</div>
								</div>
							))
						)}
					</CardContent>
				</Card>
			</div>

			<Card>
				<CardHeader>
					<CardTitle>执行时间线</CardTitle>
				</CardHeader>
				<CardContent className="space-y-2">
					{taskEvents.length === 0 ? (
						<p className="text-muted-foreground text-sm">暂无事件日志。</p>
					) : (
						taskEvents
							.slice()
							.reverse()
							.map(({ event, presentation }) => (
								<div
									key={event.id}
									className={`rounded-lg border p-3 ${eventLevelClass(presentation.level)}`}
								>
									<p className="font-medium text-sm">{presentation.title}</p>
									<p className="text-muted-foreground mt-1 text-xs">
										{presentation.description}
									</p>
									<p className="text-muted-foreground mt-1 font-mono text-[11px]">
										{event.event_type} · {formatLocalDateTime(event.created_at)}
									</p>
								</div>
							))
					)}
				</CardContent>
			</Card>
		</div>
	);
}

export function JobManagement({
	currentUserId,
	routeState: controlledRouteState,
	onNavigateRoute,
	taskIntervalSettingsDialogDefaultOpen = false,
	subscriptionSyncSettingsDialogDefaultOpen = false,
	starSyncSettingsDialogDefaultOpen = false,
	syncSettingsHelpTooltip,
}: JobManagementProps) {
	const isRouteControlled = controlledRouteState !== undefined;
	const [uncontrolledRouteState, setUncontrolledRouteState] =
		useState<AdminJobsRouteState>(() =>
			parseAdminJobsRoute(window.location.pathname, window.location.search),
		);
	const routeState = controlledRouteState ?? uncontrolledRouteState;
	const demoSnapshot = useDemoSnapshot();
	const llmDemoIdentity =
		demoSnapshot.active &&
		demoSnapshot.shareState.sceneId === "admin-jobs-running"
			? `llm:${demoSnapshot.shareState.llmDataCase}:${demoSnapshot.shareState.llmNetworkProfile}`
			: "live:llm";
	const routeLlmCallFilters =
		routeState.llmCallFilters ?? DEFAULT_LLM_CALL_ROUTE_FILTERS;
	const latestLlmCallRouteFiltersRef = useRef(routeLlmCallFilters);
	const hasLlmCallFilters =
		routeLlmCallFilters.status !== "all" ||
		routeLlmCallFilters.model !== "" ||
		routeLlmCallFilters.source !== "" ||
		routeLlmCallFilters.requestedBy !== "" ||
		routeLlmCallFilters.startedFrom !== "" ||
		routeLlmCallFilters.startedTo !== "" ||
		routeLlmCallFilters.finishedFrom !== "" ||
		routeLlmCallFilters.finishedBefore !== "";
	const [overview, setOverview] = useState<AdminJobsOverviewResponse | null>(
		null,
	);
	const [overviewLoading, setOverviewLoading] = useState(false);

	const [statusFilter, setStatusFilter] = useState<RealtimeStatusFilter>("all");
	const [tasks, setTasks] = useState<AdminRealtimeTaskItem[]>([]);
	const [taskTotal, setTaskTotal] = useState(0);
	const [taskPage, setTaskPage] = useState(1);
	const [tasksLoadPhase, setTasksLoadPhase] = useState<ListLoadPhase>("idle");
	const [taskActionBusyId, setTaskActionBusyId] = useState<string | null>(null);

	const [scheduledRunStatusFilter, setScheduledRunStatusFilter] =
		useState<RealtimeStatusFilter>("all");
	const [scheduledRuns, setScheduledRuns] = useState<AdminRealtimeTaskItem[]>(
		[],
	);
	const [scheduledRunTotal, setScheduledRunTotal] = useState(0);
	const [scheduledRunPage, setScheduledRunPage] = useState(1);
	const [planTasks, setPlanTasks] = useState<AdminPlanTaskType[]>([]);
	const [selectedPlanTaskType, setSelectedPlanTaskType] = useState<
		string | null
	>(null);
	const [planTaskTriggerBusy, setPlanTaskTriggerBusy] = useState<string | null>(
		null,
	);
	const [scheduledRunsLoadPhase, setScheduledRunsLoadPhase] =
		useState<ListLoadPhase>("idle");
	const [userSyncRunStatusFilter, setUserSyncRunStatusFilter] =
		useState<RealtimeStatusFilter>("all");
	const [userSyncRuns, setUserSyncRuns] = useState<AdminRealtimeTaskItem[]>([]);
	const [userSyncRunTotal, setUserSyncRunTotal] = useState(0);
	const [userSyncRunPage, setUserSyncRunPage] = useState(1);
	const [userSyncRunsLoadPhase, setUserSyncRunsLoadPhase] =
		useState<ListLoadPhase>("idle");
	const [subscriptionRuns, setSubscriptionRuns] = useState<
		AdminSubscriptionRunItem[]
	>([]);
	const [subscriptionRunTotal, setSubscriptionRunTotal] = useState(0);
	const [subscriptionRunPage, setSubscriptionRunPage] = useState(1);
	const [subscriptionRunsLoadPhase, setSubscriptionRunsLoadPhase] =
		useState<ListLoadPhase>("idle");
	const [syncRuntimeConfig, setSyncRuntimeConfig] =
		useState<AdminSyncRuntimeConfigResponse | null>(null);
	const [syncRuntimeConfigLoading, setSyncRuntimeConfigLoading] =
		useState(false);
	const [syncRuntimeConfigSaving, setSyncRuntimeConfigSaving] = useState(false);
	const [syncRuntimeConfigError, setSyncRuntimeConfigError] = useState<
		string | null
	>(null);
	const [webhookPushRuntimeConfig, setWebhookPushRuntimeConfig] =
		useState<AdminWebhookPushRuntimeConfigResponse | null>(null);
	const [webhookPushAuditIntervalInput, setWebhookPushAuditIntervalInput] =
		useState("7");
	const [webhookPushAuditIntervalError, setWebhookPushAuditIntervalError] =
		useState<string | null>(null);
	const [taskIntervalSettingsDialogOpen, setTaskIntervalSettingsDialogOpen] =
		useState(taskIntervalSettingsDialogDefaultOpen);
	const [
		subscriptionSyncSettingsDialogOpen,
		setSubscriptionSyncSettingsDialogOpen,
	] = useState(subscriptionSyncSettingsDialogDefaultOpen);
	const [starSyncSettingsDialogOpen, setStarSyncSettingsDialogOpen] = useState(
		starSyncSettingsDialogDefaultOpen,
	);
	const [syncAutoFetchIntervalInput, setSyncAutoFetchIntervalInput] =
		useState(60);
	const [starSyncDeltaIntervalInput, setStarSyncDeltaIntervalInput] =
		useState("30");
	const [starSyncFullSweepIntervalInput, setStarSyncFullSweepIntervalInput] =
		useState("1440");
	const [starSyncDeltaIntervalError, setStarSyncDeltaIntervalError] = useState<
		string | null
	>(null);
	const [starSyncFullSweepIntervalError, setStarSyncFullSweepIntervalError] =
		useState<string | null>(null);
	const [
		retryRecentFailuresIntervalInput,
		setRetryRecentFailuresIntervalInput,
	] = useState(RETRY_RECENT_FAILURES_INTERVAL_DEFAULT);
	const [
		repoReleaseWorkerConcurrencyInput,
		setRepoReleaseWorkerConcurrencyInput,
	] = useState("5");
	const [
		repoReleaseWorkerConcurrencyError,
		setRepoReleaseWorkerConcurrencyError,
	] = useState<string | null>(null);
	const [repoRefreshSystemBudgetInput, setRepoRefreshSystemBudgetInput] =
		useState("1000");
	const [repoRefreshSystemBudgetError, setRepoRefreshSystemBudgetError] =
		useState<string | null>(null);
	const [
		dashboardReleaseFreshnessProfileInput,
		setDashboardReleaseFreshnessProfileInput,
	] =
		useState<
			NonNullable<
				AdminSyncRuntimeConfigResponse["dashboard_release_freshness_profile"]
			>
		>("balanced");
	const [
		dailyBriefScheduleLocalTimeInput,
		setDailyBriefScheduleLocalTimeInput,
	] = useState("06:00");
	const parsedRepoReleaseWorkerConcurrency = parseBoundedIntegerInput(
		repoReleaseWorkerConcurrencyInput,
		REPO_RELEASE_WORKER_MIN,
		REPO_RELEASE_WORKER_MAX,
	);
	const repoReleaseWorkerConcurrencySliderValue =
		parsedRepoReleaseWorkerConcurrency ??
		syncRuntimeConfig?.repo_release_worker_concurrency ??
		REPO_RELEASE_WORKER_MIN;
	const starSyncDeltaIntervalSliderValue = clampSyncAutoFetchInterval(
		parseBoundedIntegerInput(
			starSyncDeltaIntervalInput,
			SYNC_AUTO_FETCH_INTERVAL_MIN,
			SYNC_AUTO_FETCH_INTERVAL_MAX,
		) ??
			syncRuntimeConfig?.star_sync_delta_interval_minutes ??
			30,
	);
	const starSyncFullSweepIntervalSliderValue =
		parseBoundedIntegerInput(
			starSyncFullSweepIntervalInput,
			STAR_SYNC_FULL_SWEEP_INTERVAL_MIN,
			STAR_SYNC_FULL_SWEEP_INTERVAL_MAX,
		) ??
		syncRuntimeConfig?.star_sync_full_sweep_interval_minutes ??
		1_440;
	const parsedRepoRefreshSystemBudget = parseBoundedIntegerInput(
		repoRefreshSystemBudgetInput,
		REPO_REFRESH_SYSTEM_BUDGET_MIN,
		REPO_REFRESH_SYSTEM_BUDGET_MAX,
	);
	const repoRefreshSystemBudgetDisplayValue =
		parsedRepoRefreshSystemBudget === null
			? "—"
			: String(parsedRepoRefreshSystemBudget);
	const parsedWebhookPushAuditInterval = parseBoundedIntegerInput(
		webhookPushAuditIntervalInput,
		1,
		30,
	);
	const webhookPushAuditIntervalDisplayValue =
		parsedWebhookPushAuditInterval === null
			? "—"
			: String(parsedWebhookPushAuditInterval);

	const [llmStatus, setLlmStatus] =
		useState<AdminLlmSchedulerStatusResponse | null>(null);
	const [llmActivity, setLlmActivity] =
		useState<AdminLlmActivityResponse | null>(null);
	const [llmActivityLoading, setLlmActivityLoading] = useState(false);
	const [llmActivityError, setLlmActivityError] = useState<string | null>(null);
	const [llmOverviewView, setLlmOverviewView] = useState<"activity" | "cards">(
		"activity",
	);
	const [llmStatusLoading, setLlmStatusLoading] = useState(false);
	const [llmSettingsDialogOpen, setLlmSettingsDialogOpen] = useState(false);
	const [llmMaxConcurrencyInput, setLlmMaxConcurrencyInput] = useState("");
	const [llmModelContextLimitInput, setLlmModelContextLimitInput] =
		useState("");
	const [llmRecoveryEnabledInput, setLlmRecoveryEnabledInput] = useState(false);
	const [llmRecoveryRolloutInput, setLlmRecoveryRolloutInput] = useState("0");
	const [llmModelsInput, setLlmModelsInput] = useState<LlmModelInputRow[]>([
		createLlmModelInputRow(""),
	]);
	const [llmSettingsSaveError, setLlmSettingsSaveError] = useState<
		string | null
	>(null);
	const [llmSettingsSaving, setLlmSettingsSaving] = useState(false);
	const [llmStatusFilter, setLlmStatusFilter] =
		useState<LlmStatusFilter>("all");
	const [llmModelFilter, setLlmModelFilter] = useState("");
	const [llmSourceFilter, setLlmSourceFilter] = useState("");
	const [llmRequestedByFilter, setLlmRequestedByFilter] = useState("");
	const [llmStartedFromFilter, setLlmStartedFromFilter] = useState("");
	const [llmStartedToFilter, setLlmStartedToFilter] = useState("");
	const [llmFinishedFromFilter, setLlmFinishedFromFilter] = useState("");
	const [llmFinishedBeforeFilter, setLlmFinishedBeforeFilter] = useState("");
	const [llmCalls, setLlmCalls] = useState<AdminLlmCallItem[]>([]);
	const [llmCallTotal, setLlmCallTotal] = useState(0);
	const [llmCallPage, setLlmCallPage] = useState(1);
	const [llmCallsLoadPhase, setLlmCallsLoadPhase] =
		useState<ListLoadPhase>("idle");
	const [llmDetail, setLlmDetail] = useState<AdminLlmCallDetailResponse | null>(
		null,
	);
	const [llmDetailLoading, setLlmDetailLoading] = useState(false);
	const [taskDrawerLlmDetail, setTaskDrawerLlmDetail] =
		useState<AdminLlmCallDetailResponse | null>(null);
	const [taskDrawerLlmLoading, setTaskDrawerLlmLoading] = useState(false);
	const [taskRelatedLlmCalls, setTaskRelatedLlmCalls] = useState<
		AdminLlmCallItem[]
	>([]);
	const [taskRelatedLlmLoading, setTaskRelatedLlmLoading] = useState(false);

	const [detailTask, setDetailTask] =
		useState<AdminRealtimeTaskDetailResponse | null>(null);
	const [detailLoading, setDetailLoading] = useState(false);
	const [listError, setListError] = useState<string | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [streamStatus, setStreamStatus] = useState<StreamStatus>("connecting");
	const [refreshNonce, setRefreshNonce] = useState(0);

	const overviewLoadedOnceRef = useRef(false);
	const overviewInitialRequestInFlightRef = useRef(false);
	const overviewRequestIdRef = useRef(0);
	const tasksLoadedOnceRef = useRef(false);
	const tasksInitialRequestInFlightRef = useRef(false);
	const tasksRequestIdRef = useRef(0);
	const tasksRequestKeyRef = useRef<string | null>(null);
	const scheduledRunsLoadedOnceRef = useRef(false);
	const scheduledRunsInitialRequestInFlightRef = useRef(false);
	const scheduledRunsRequestIdRef = useRef(0);
	const userSyncRunsLoadedOnceRef = useRef(false);
	const userSyncRunsInitialRequestInFlightRef = useRef(false);
	const userSyncRunsRequestIdRef = useRef(0);
	const subscriptionRunsLoadedOnceRef = useRef(false);
	const subscriptionRunsInitialRequestInFlightRef = useRef(false);
	const subscriptionRunsRequestIdRef = useRef(0);
	const syncRuntimeConfigLoadedOnceRef = useRef(false);
	const syncRuntimeConfigInitialRequestInFlightRef = useRef(false);
	const syncRuntimeConfigRequestIdRef = useRef(0);
	const llmStatusLoadedOnceRef = useRef(false);
	const llmStatusInitialRequestInFlightRef = useRef(false);
	const llmStatusRequestIdRef = useRef(0);
	const llmActivityLoadedOnceRef = useRef(false);
	const llmActivityInitialRequestInFlightRef = useRef(false);
	const llmActivityRequestIdRef = useRef(0);
	const llmCallsLoadedOnceRef = useRef(false);
	const llmCallsInitialRequestInFlightRef = useRef(false);
	const llmCallsRequestIdRef = useRef(0);
	const llmStatusControllerRef = useRef<AbortController | null>(null);
	const llmActivityControllerRef = useRef<AbortController | null>(null);
	const llmCallsControllerRef = useRef<AbortController | null>(null);
	const llmDetailControllerRef = useRef<AbortController | null>(null);
	const taskRelatedLlmControllerRef = useRef<AbortController | null>(null);
	const taskDrawerLlmControllerRef = useRef<AbortController | null>(null);
	const llmDetailRequestIdRef = useRef(0);
	const taskRelatedLlmRequestIdRef = useRef(0);
	const taskDrawerLlmRequestIdRef = useRef(0);
	const llmCallResultsRef = useRef<HTMLElement>(null);
	const focusLlmCallResults = useCallback(() => {
		window.setTimeout(() => {
			window.requestAnimationFrame(() => {
				llmCallResultsRef.current?.scrollIntoView({
					behavior: "smooth",
					block: "start",
				});
				llmCallResultsRef.current?.focus({ preventScroll: true });
			});
		}, 0);
	}, []);
	const detailTaskIdRef = useRef<string | null>(null);
	const llmDetailIdRef = useRef<string | null>(null);
	const activeTaskDrawerLlmCallIdRef = useRef<string | null>(null);
	const streamRefreshTimerRef = useRef<number | null>(null);
	const streamRefreshInFlightRef = useRef(false);
	const streamPendingFullRefreshRef = useRef(false);
	const streamPendingDetailTaskIdRef = useRef<string | null>(null);
	const streamPendingLlmRefreshRef = useRef(false);
	const streamPendingLlmDetailCallIdRef = useRef<string | null>(null);
	const streamPendingTranslationRefreshRef = useRef(false);

	useEffect(() => {
		llmStatusControllerRef.current?.abort();
		llmActivityControllerRef.current?.abort();
		llmCallsControllerRef.current?.abort();
		llmDetailControllerRef.current?.abort();
		taskRelatedLlmControllerRef.current?.abort();
		taskDrawerLlmControllerRef.current?.abort();
		llmStatusRequestIdRef.current += 1;
		llmActivityRequestIdRef.current += 1;
		llmCallsRequestIdRef.current += 1;
		llmDetailRequestIdRef.current += 1;
		taskRelatedLlmRequestIdRef.current += 1;
		taskDrawerLlmRequestIdRef.current += 1;
		llmStatusLoadedOnceRef.current = false;
		llmActivityLoadedOnceRef.current = false;
		llmCallsLoadedOnceRef.current = false;
		llmStatusInitialRequestInFlightRef.current = false;
		llmActivityInitialRequestInFlightRef.current = false;
		llmCallsInitialRequestInFlightRef.current = false;
		setLlmStatus(null);
		setLlmActivity(null);
		setLlmCalls([]);
		setLlmCallTotal(0);
		setLlmDetail(null);
		setLlmDetailLoading(false);
		setTaskDrawerLlmDetail(null);
		setTaskDrawerLlmLoading(false);
		setTaskRelatedLlmCalls([]);
		setTaskRelatedLlmLoading(false);
		setLlmActivityError(null);
		setLlmStatusLoading(true);
		setLlmCallsLoadPhase("initial");
	}, [llmDemoIdentity]);

	const taskTotalPages = useMemo(
		() => Math.max(1, Math.ceil(taskTotal / TASK_PAGE_SIZE)),
		[taskTotal],
	);
	const scheduledRunTotalPages = useMemo(
		() => Math.max(1, Math.ceil(scheduledRunTotal / TASK_PAGE_SIZE)),
		[scheduledRunTotal],
	);
	const userSyncRunTotalPages = useMemo(
		() => Math.max(1, Math.ceil(userSyncRunTotal / TASK_PAGE_SIZE)),
		[userSyncRunTotal],
	);
	const subscriptionRunTotalPages = useMemo(
		() => Math.max(1, Math.ceil(subscriptionRunTotal / TASK_PAGE_SIZE)),
		[subscriptionRunTotal],
	);
	const llmCallTotalPages = useMemo(
		() => Math.max(1, Math.ceil(llmCallTotal / TASK_PAGE_SIZE)),
		[llmCallTotal],
	);
	const taskEvents = useMemo(() => {
		if (!detailTask) return [];
		return [...detailTask.events]
			.sort(
				(a, b) =>
					a.created_at.localeCompare(b.created_at) || a.id.localeCompare(b.id),
			)
			.map((event) => ({
				event,
				presentation: formatEventPresentation(event),
			}));
	}, [detailTask]);
	const detailTaskTone = useMemo(
		() => (detailTask ? taskStatusTone(detailTask.task.status) : null),
		[detailTask],
	);
	const tab = routeState.primaryTab;
	const translationView = routeState.translationView;
	const aiRecordDetailRoute = routeState.aiRecordDetailRoute ?? null;
	const aiRecordFilters =
		routeState.aiRecordFilters ?? DEFAULT_AI_RECORD_ROUTE_FILTERS;
	const taskDrawerRoute = routeState.taskDrawerRoute;
	const taskDrawerFromTab = routeState.drawerFromTab;
	const activeSubscriptionDetailTaskId =
		routeState.subscriptionDetailTaskId ?? null;
	const activeTaskDrawerTaskId = taskDrawerRoute?.taskId ?? null;
	const activeRouteTaskId =
		activeTaskDrawerTaskId ?? activeSubscriptionDetailTaskId;
	const activeTaskDrawerLlmCallId = taskDrawerRoute?.llmCallId ?? null;
	const isTaskDrawerOpen = activeTaskDrawerTaskId !== null;
	const isTaskDrawerLlmRoute = activeTaskDrawerLlmCallId !== null;
	const activeTaskDetail =
		detailTask && detailTask.task.id === activeTaskDrawerTaskId
			? detailTask
			: null;
	const activeSubscriptionDetail =
		detailTask && detailTask.task.id === activeSubscriptionDetailTaskId
			? detailTask
			: null;
	const detailBusinessOutcome =
		activeTaskDetail?.diagnostics?.business_outcome ?? null;
	const detailEventMeta = activeTaskDetail?.event_meta ?? null;
	const tasksActionsDisabled = detailLoading || tasksLoadPhase !== "idle";
	const scheduledRunActionsDisabled =
		detailLoading || scheduledRunsLoadPhase !== "idle";
	const userSyncRunActionsDisabled =
		detailLoading || userSyncRunsLoadPhase !== "idle";
	const llmCallsRefreshing = llmCallsLoadPhase === "refreshing";
	const llmStatusRefreshing = llmStatusLoading && llmStatus !== null;
	const llmActivityRefreshing = llmActivityLoading && llmActivity !== null;
	const llmRefreshing =
		llmStatusRefreshing || llmActivityRefreshing || llmCallsRefreshing;
	const llmCallActionsDisabled = llmDetailLoading || llmRefreshing;
	const realtimeListSurface = useListSurfaceState({
		loading: tasksLoadPhase !== "idle",
		hasData: tasks.length > 0,
		hasError: listError !== null,
	});
	const scheduledListSurface = useListSurfaceState({
		loading: scheduledRunsLoadPhase !== "idle",
		hasData: scheduledRuns.length > 0,
		hasError: listError !== null,
	});
	const userSyncListSurface = useListSurfaceState({
		loading: userSyncRunsLoadPhase !== "idle" || syncRuntimeConfigLoading,
		hasData: userSyncRuns.length > 0,
		hasError: listError !== null,
	});
	const subscriptionListSurface = useListSurfaceState({
		loading: subscriptionRunsLoadPhase !== "idle" || syncRuntimeConfigLoading,
		hasData: subscriptionRuns.length > 0,
		hasError: listError !== null,
	});
	const llmListSurface = useListSurfaceState({
		loading: llmCallsLoadPhase !== "idle" || llmStatusLoading,
		hasData: llmCalls.length > 0,
		hasError: listError !== null,
	});
	const isRefreshingData =
		overviewLoading ||
		tasksLoadPhase !== "idle" ||
		scheduledRunsLoadPhase !== "idle" ||
		userSyncRunsLoadPhase !== "idle" ||
		subscriptionRunsLoadPhase !== "idle" ||
		syncRuntimeConfigLoading ||
		llmStatusLoading ||
		llmActivityLoading ||
		llmCallsLoadPhase !== "idle";

	useEffect(() => {
		detailTaskIdRef.current = activeRouteTaskId;
	}, [activeRouteTaskId]);

	useEffect(() => {
		activeTaskDrawerLlmCallIdRef.current = activeTaskDrawerLlmCallId;
		llmDetailIdRef.current = activeTaskDrawerLlmCallId ?? llmDetail?.id ?? null;
	}, [activeTaskDrawerLlmCallId, llmDetail]);

	useEffect(() => {
		activeTaskDrawerLlmCallIdRef.current = activeTaskDrawerLlmCallId;
	}, [activeTaskDrawerLlmCallId]);

	const navigateAdminJobsRoute = useCallback(
		(
			nextRoute: AdminJobsRouteState,
			options?: {
				replace?: boolean;
				resetScroll?: boolean;
			},
		) => {
			if (onNavigateRoute) {
				onNavigateRoute(nextRoute, options);
				return;
			}
			const currentSearch = window.location.search;
			const nextUrl = buildAdminJobsRouteUrl(nextRoute, currentSearch);
			const currentUrl = `${normalizePathname(window.location.pathname)}${currentSearch}`;
			const allowPathSync =
				normalizePathname(window.location.pathname) === ADMIN_JOBS_BASE_PATH ||
				normalizePathname(window.location.pathname).startsWith(
					`${ADMIN_JOBS_BASE_PATH}/`,
				);
			if (allowPathSync && nextUrl !== currentUrl) {
				if (options?.replace) {
					window.history.replaceState({}, "", nextUrl);
				} else {
					window.history.pushState({}, "", nextUrl);
				}
			}
			setUncontrolledRouteState(nextRoute);
		},
		[onNavigateRoute],
	);

	useEffect(() => {
		latestLlmCallRouteFiltersRef.current = routeLlmCallFilters;
		setLlmStatusFilter(routeLlmCallFilters.status);
		setLlmModelFilter(routeLlmCallFilters.model);
		setLlmSourceFilter(routeLlmCallFilters.source);
		setLlmRequestedByFilter(routeLlmCallFilters.requestedBy);
		setLlmStartedFromFilter(utcToLocalInput(routeLlmCallFilters.startedFrom));
		setLlmStartedToFilter(utcToLocalInput(routeLlmCallFilters.startedTo));
		setLlmFinishedFromFilter(utcToLocalInput(routeLlmCallFilters.finishedFrom));
		setLlmFinishedBeforeFilter(
			utcToLocalInput(routeLlmCallFilters.finishedBefore),
		);
		setLlmCallPage(1);
	}, [
		routeLlmCallFilters.model,
		routeLlmCallFilters.requestedBy,
		routeLlmCallFilters.source,
		routeLlmCallFilters.status,
		routeLlmCallFilters.startedFrom,
		routeLlmCallFilters.startedTo,
		routeLlmCallFilters.finishedBefore,
		routeLlmCallFilters.finishedFrom,
	]);

	const updateLlmCallRouteFilters = useCallback(
		(
			nextFilters: Partial<LlmCallRouteFilters>,
			options?: { replace?: boolean },
		) => {
			setLlmCallPage(1);
			const mergedFilters = {
				...latestLlmCallRouteFiltersRef.current,
				...nextFilters,
			};
			latestLlmCallRouteFiltersRef.current = mergedFilters;
			navigateAdminJobsRoute(
				{
					primaryTab: "llm",
					translationView,
					taskDrawerRoute: null,
					drawerFromTab: null,
					subscriptionDetailTaskId: null,
					llmCallFilters: mergedFilters,
				},
				options,
			);
		},
		[navigateAdminJobsRoute, translationView],
	);

	const openLlmCallInvestigation = useCallback(
		(target: LlmCallDrilldown & { status: "all" | "failed" }) => {
			updateLlmCallRouteFilters(
				{
					status: target.status,
					model: target.model,
					source: "",
					requestedBy: "",
					startedFrom: "",
					startedTo: "",
					finishedFrom: target.finishedFrom ?? "",
					finishedBefore: target.finishedBefore ?? "",
				},
				{ replace: false },
			);
			focusLlmCallResults();
		},
		[focusLlmCallResults, updateLlmCallRouteFilters],
	);

	useEffect(() => {
		if (isRouteControlled) return;
		const syncRouteFromWindow = (replace = false) => {
			const nextRoute = parseAdminJobsRoute(
				window.location.pathname,
				window.location.search,
			);
			const currentSearch = window.location.search;
			const canonicalUrl = buildAdminJobsRouteUrl(nextRoute, currentSearch);
			const currentUrl = `${normalizePathname(window.location.pathname)}${currentSearch}`;
			if (replace && canonicalUrl !== currentUrl) {
				window.history.replaceState({}, "", canonicalUrl);
			}
			setUncontrolledRouteState(nextRoute);
		};

		syncRouteFromWindow(true);

		const onPopState = () => {
			syncRouteFromWindow(true);
		};
		window.addEventListener("popstate", onPopState);
		return () => {
			window.removeEventListener("popstate", onPopState);
		};
	}, [isRouteControlled]);

	const loadOverview = useCallback(async (options?: LoadOptions) => {
		if (
			options?.background &&
			!overviewLoadedOnceRef.current &&
			overviewInitialRequestInFlightRef.current
		) {
			return;
		}
		const requestId = overviewRequestIdRef.current + 1;
		overviewRequestIdRef.current = requestId;
		overviewInitialRequestInFlightRef.current = !overviewLoadedOnceRef.current;
		setOverviewLoading(true);
		try {
			const res = await apiGetAdminJobsOverview();
			if (requestId !== overviewRequestIdRef.current) {
				return;
			}
			setOverview(res);
			overviewLoadedOnceRef.current = true;
		} catch (err) {
			if (requestId !== overviewRequestIdRef.current) {
				return;
			}
			throw err;
		} finally {
			if (requestId === overviewRequestIdRef.current) {
				setOverviewLoading(false);
				overviewInitialRequestInFlightRef.current = false;
			}
		}
	}, []);

	const loadRealtimeTasks = useCallback(
		async (options?: LoadOptions) => {
			const requestKey = `${statusFilter}:${taskPage}`;
			if (
				shouldReuseInitialListRequest(
					tasksLoadedOnceRef.current,
					tasksInitialRequestInFlightRef.current,
					tasksRequestKeyRef.current,
					requestKey,
				)
			) {
				return;
			}
			const requestId = tasksRequestIdRef.current + 1;
			tasksRequestIdRef.current = requestId;
			tasksRequestKeyRef.current = requestKey;
			tasksInitialRequestInFlightRef.current = !tasksLoadedOnceRef.current;
			setTasksLoadPhase(
				resolveListLoadPhase(tasksLoadedOnceRef.current, options),
			);
			try {
				const params = new URLSearchParams();
				params.set("status", statusFilter);
				params.set("task_group", "realtime");
				params.set("page", String(taskPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminRealtimeTasks(params);
				if (requestId !== tasksRequestIdRef.current) {
					return;
				}
				const realtimeOnlyItems = res.items.filter(
					(task) => !SCHEDULED_TASK_TYPES[task.task_type],
				);
				// Fallback for older backend versions that ignore task_group.
				const realtimeTotal =
					realtimeOnlyItems.length === res.items.length
						? res.total
						: realtimeOnlyItems.length;
				setTasks(realtimeOnlyItems);
				setTaskTotal(realtimeTotal);
				tasksLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== tasksRequestIdRef.current) {
					return;
				}
				throw err;
			} finally {
				if (requestId === tasksRequestIdRef.current) {
					setTasksLoadPhase("idle");
					tasksInitialRequestInFlightRef.current = false;
				}
			}
		},
		[statusFilter, taskPage],
	);

	const loadPlanTasks = useCallback(async () => {
		try {
			const res = await apiGetAdminPlanTasks();
			setPlanTasks(res.items);
			setSelectedPlanTaskType(
				(current) => current ?? res.items[0]?.task_type ?? null,
			);
		} catch {
			// The column degrades to empty rather than blocking the records list;
			// the records themselves come from a different endpoint.
		}
	}, []);

	useEffect(() => {
		void loadPlanTasks();
	}, [loadPlanTasks]);

	const selectPlanTaskType = useCallback((taskType: string) => {
		setSelectedPlanTaskType(taskType);
		setScheduledRunPage(1);
	}, []);

	const planTaskInflight = useMemo(() => {
		const inflight: Record<string, string> = {};
		for (const task of scheduledRuns) {
			if (task.status === "running" || task.status === "queued") {
				inflight[task.task_type] = task.status;
			}
		}
		return inflight;
	}, [scheduledRuns]);

	const loadScheduledRuns = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!scheduledRunsLoadedOnceRef.current &&
				scheduledRunsInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = scheduledRunsRequestIdRef.current + 1;
			scheduledRunsRequestIdRef.current = requestId;
			scheduledRunsInitialRequestInFlightRef.current =
				!scheduledRunsLoadedOnceRef.current;
			setScheduledRunsLoadPhase(
				resolveListLoadPhase(scheduledRunsLoadedOnceRef.current, options),
			);
			try {
				const params = new URLSearchParams();
				params.set("status", scheduledRunStatusFilter);
				params.set("task_group", "scheduled");
				// Filter on the server: the records list is paginated, so filtering
				// one page in the browser shows an empty column whenever the
				// selected type is not on that page.
				if (selectedPlanTaskType) {
					params.set("task_type", selectedPlanTaskType);
				}
				params.set("page", String(scheduledRunPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminRealtimeTasks(params);
				if (requestId !== scheduledRunsRequestIdRef.current) {
					return;
				}
				setScheduledRuns(res.items);
				setScheduledRunTotal(res.total);
				scheduledRunsLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== scheduledRunsRequestIdRef.current) {
					return;
				}
				throw err;
			} finally {
				if (requestId === scheduledRunsRequestIdRef.current) {
					setScheduledRunsLoadPhase("idle");
					scheduledRunsInitialRequestInFlightRef.current = false;
				}
			}
		},
		[scheduledRunPage, scheduledRunStatusFilter, selectedPlanTaskType],
	);

	// The first type is selected once the catalogue arrives; load its records
	// then, otherwise the column stays on the default page of every type.
	useEffect(() => {
		if (selectedPlanTaskType) void loadScheduledRuns();
	}, [selectedPlanTaskType, loadScheduledRuns]);
	const triggerPlanTask = useCallback(
		async (taskType: string, params: Record<string, number>) => {
			setPlanTaskTriggerBusy(taskType);
			try {
				await apiTriggerAdminPlanTask(taskType, params);
				await loadScheduledRuns({ background: true });
			} finally {
				setPlanTaskTriggerBusy(null);
			}
		},
		[loadScheduledRuns],
	);

	const loadUserSyncRuns = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!userSyncRunsLoadedOnceRef.current &&
				userSyncRunsInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = userSyncRunsRequestIdRef.current + 1;
			userSyncRunsRequestIdRef.current = requestId;
			userSyncRunsInitialRequestInFlightRef.current =
				!userSyncRunsLoadedOnceRef.current;
			setUserSyncRunsLoadPhase(
				resolveListLoadPhase(userSyncRunsLoadedOnceRef.current, options),
			);
			try {
				const params = new URLSearchParams();
				params.set("status", userSyncRunStatusFilter);
				params.set("task_group", "user_sync");
				params.set("page", String(userSyncRunPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminRealtimeTasks(params);
				if (requestId !== userSyncRunsRequestIdRef.current) {
					return;
				}
				const userSyncItems = res.items.filter(
					(task) => USER_SYNC_TASK_TYPES[task.task_type],
				);
				const userSyncTotal =
					userSyncItems.length === res.items.length
						? res.total
						: userSyncItems.length;
				setUserSyncRuns(userSyncItems);
				setUserSyncRunTotal(userSyncTotal);
				userSyncRunsLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== userSyncRunsRequestIdRef.current) {
					return;
				}
				throw err;
			} finally {
				if (requestId === userSyncRunsRequestIdRef.current) {
					setUserSyncRunsLoadPhase("idle");
					userSyncRunsInitialRequestInFlightRef.current = false;
				}
			}
		},
		[userSyncRunPage, userSyncRunStatusFilter],
	);

	const loadSubscriptionRuns = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!subscriptionRunsLoadedOnceRef.current &&
				subscriptionRunsInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = subscriptionRunsRequestIdRef.current + 1;
			subscriptionRunsRequestIdRef.current = requestId;
			subscriptionRunsInitialRequestInFlightRef.current =
				!subscriptionRunsLoadedOnceRef.current;
			setSubscriptionRunsLoadPhase(
				resolveListLoadPhase(subscriptionRunsLoadedOnceRef.current, options),
			);
			try {
				const params = new URLSearchParams();
				params.set("page", String(subscriptionRunPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				const res = await apiGetAdminSubscriptionRuns(params);
				if (requestId !== subscriptionRunsRequestIdRef.current) {
					return;
				}
				setSubscriptionRuns(res.items);
				setSubscriptionRunTotal(res.total);
				subscriptionRunsLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== subscriptionRunsRequestIdRef.current) {
					return;
				}
				throw err;
			} finally {
				if (requestId === subscriptionRunsRequestIdRef.current) {
					setSubscriptionRunsLoadPhase("idle");
					subscriptionRunsInitialRequestInFlightRef.current = false;
				}
			}
		},
		[subscriptionRunPage],
	);

	const loadSyncRuntimeConfig = useCallback(async (options?: LoadOptions) => {
		if (
			options?.background &&
			!syncRuntimeConfigLoadedOnceRef.current &&
			syncRuntimeConfigInitialRequestInFlightRef.current
		) {
			return;
		}
		const requestId = syncRuntimeConfigRequestIdRef.current + 1;
		syncRuntimeConfigRequestIdRef.current = requestId;
		syncRuntimeConfigInitialRequestInFlightRef.current =
			!syncRuntimeConfigLoadedOnceRef.current;
		setSyncRuntimeConfigLoading(true);
		setSyncRuntimeConfigError(null);
		try {
			const [res, webhookResult] = await Promise.all([
				apiGetAdminSyncRuntimeConfig(),
				apiGetAdminWebhookPushRuntimeConfig().then(
					(config) => ({ ok: true as const, config }),
					() => ({ ok: false as const }),
				),
			]);
			if (requestId !== syncRuntimeConfigRequestIdRef.current) {
				return;
			}
			setSyncRuntimeConfig(res);
			setWebhookPushRuntimeConfig(
				webhookResult.ok ? webhookResult.config : null,
			);
			if (webhookResult.ok) {
				setWebhookPushAuditIntervalInput(
					String(webhookResult.config.audit_interval_days),
				);
			}
			setSyncAutoFetchIntervalInput(res.sync_auto_fetch_interval_minutes);
			setStarSyncDeltaIntervalInput(
				String(res.star_sync_delta_interval_minutes ?? 30),
			);
			setStarSyncFullSweepIntervalInput(
				String(res.star_sync_full_sweep_interval_minutes ?? 1440),
			);
			setRetryRecentFailuresIntervalInput(
				res.retry_recent_failures_interval_minutes ??
					RETRY_RECENT_FAILURES_INTERVAL_DEFAULT,
			);
			setRepoReleaseWorkerConcurrencyInput(
				String(res.repo_release_worker_concurrency),
			);
			setRepoRefreshSystemBudgetInput(
				String(res.repo_refresh_system_budget_per_window),
			);
			setDashboardReleaseFreshnessProfileInput(
				res.dashboard_release_freshness_profile ?? "balanced",
			);
			setDailyBriefScheduleLocalTimeInput(res.daily_brief_schedule_local_time);
			syncRuntimeConfigLoadedOnceRef.current = true;
		} catch (err) {
			if (requestId !== syncRuntimeConfigRequestIdRef.current) {
				return;
			}
			setSyncRuntimeConfigError(normalizeErrorMessage(err));
			throw err;
		} finally {
			if (requestId === syncRuntimeConfigRequestIdRef.current) {
				setSyncRuntimeConfigLoading(false);
				syncRuntimeConfigInitialRequestInFlightRef.current = false;
			}
		}
	}, []);

	const saveTaskIntervalSettings = useCallback(async () => {
		const nextRetryInterval = clampSyncAutoFetchInterval(
			retryRecentFailuresIntervalInput,
		);
		const nextWebhookAuditInterval = parseBoundedIntegerInput(
			webhookPushAuditIntervalInput,
			1,
			30,
		);
		if (nextWebhookAuditInterval === null) {
			setWebhookPushAuditIntervalError("请输入 1 到 30 之间的整数。");
			return;
		}
		setSyncRuntimeConfigSaving(true);
		setSyncRuntimeConfigError(null);
		setWebhookPushAuditIntervalError(null);
		try {
			const res = await apiPatchAdminSyncRuntimeConfig({
				retry_recent_failures_interval_minutes: nextRetryInterval,
				daily_brief_schedule_local_time: dailyBriefScheduleLocalTimeInput,
			});
			const webhookConfig = await apiPatchAdminWebhookPushRuntimeConfig(
				nextWebhookAuditInterval,
			);
			setSyncRuntimeConfig(res);
			setWebhookPushRuntimeConfig(webhookConfig);
			setWebhookPushAuditIntervalInput(
				String(webhookConfig.audit_interval_days),
			);
			setSyncAutoFetchIntervalInput(res.sync_auto_fetch_interval_minutes);
			setRetryRecentFailuresIntervalInput(
				res.retry_recent_failures_interval_minutes ??
					RETRY_RECENT_FAILURES_INTERVAL_DEFAULT,
			);
			setRepoReleaseWorkerConcurrencyInput(
				String(res.repo_release_worker_concurrency),
			);
			setRepoRefreshSystemBudgetInput(
				String(res.repo_refresh_system_budget_per_window),
			);
			setDailyBriefScheduleLocalTimeInput(res.daily_brief_schedule_local_time);
			setTaskIntervalSettingsDialogOpen(false);
			await Promise.all([
				loadScheduledRuns({ background: true }),
				loadSubscriptionRuns({ background: true }),
				loadOverview({ background: true }),
			]);
		} catch (err) {
			setSyncRuntimeConfigError(normalizeErrorMessage(err));
		} finally {
			setSyncRuntimeConfigSaving(false);
		}
	}, [
		loadOverview,
		loadScheduledRuns,
		loadSubscriptionRuns,
		dailyBriefScheduleLocalTimeInput,
		retryRecentFailuresIntervalInput,
		webhookPushAuditIntervalInput,
	]);

	const saveSubscriptionSyncSettings = useCallback(async () => {
		const nextInterval = clampSyncAutoFetchInterval(syncAutoFetchIntervalInput);
		const nextWorkerConcurrency = parseBoundedIntegerInput(
			repoReleaseWorkerConcurrencyInput,
			REPO_RELEASE_WORKER_MIN,
			REPO_RELEASE_WORKER_MAX,
		);
		const nextSystemBudget = parseBoundedIntegerInput(
			repoRefreshSystemBudgetInput,
			REPO_REFRESH_SYSTEM_BUDGET_MIN,
			REPO_REFRESH_SYSTEM_BUDGET_MAX,
		);
		setRepoReleaseWorkerConcurrencyError(
			nextWorkerConcurrency === null ? "请输入 1 到 32 之间的整数。" : null,
		);
		setRepoRefreshSystemBudgetError(
			nextSystemBudget === null ? "请输入 1 到 20,000 之间的整数。" : null,
		);
		if (nextWorkerConcurrency === null || nextSystemBudget === null) {
			return;
		}
		setSyncRuntimeConfigSaving(true);
		setSyncRuntimeConfigError(null);
		try {
			const res = await apiPatchAdminSyncRuntimeConfig({
				sync_auto_fetch_interval_minutes: nextInterval,
				repo_release_worker_concurrency: nextWorkerConcurrency,
				repo_refresh_system_budget_per_window: nextSystemBudget,
				dashboard_release_freshness_profile:
					dashboardReleaseFreshnessProfileInput,
			});
			setSyncRuntimeConfig(res);
			setSyncAutoFetchIntervalInput(res.sync_auto_fetch_interval_minutes);
			setRetryRecentFailuresIntervalInput(
				res.retry_recent_failures_interval_minutes ??
					RETRY_RECENT_FAILURES_INTERVAL_DEFAULT,
			);
			setRepoReleaseWorkerConcurrencyInput(
				String(res.repo_release_worker_concurrency),
			);
			setRepoRefreshSystemBudgetInput(
				String(res.repo_refresh_system_budget_per_window),
			);
			setDashboardReleaseFreshnessProfileInput(
				res.dashboard_release_freshness_profile ?? "balanced",
			);
			setDailyBriefScheduleLocalTimeInput(res.daily_brief_schedule_local_time);
			setSubscriptionSyncSettingsDialogOpen(false);
			await Promise.all([
				loadSubscriptionRuns({ background: true }),
				loadOverview({ background: true }),
			]);
		} catch (err) {
			setSyncRuntimeConfigError(normalizeErrorMessage(err));
		} finally {
			setSyncRuntimeConfigSaving(false);
		}
	}, [
		loadOverview,
		loadSubscriptionRuns,
		repoReleaseWorkerConcurrencyInput,
		repoRefreshSystemBudgetInput,
		dashboardReleaseFreshnessProfileInput,
		syncAutoFetchIntervalInput,
	]);

	const saveStarSyncSettings = useCallback(async () => {
		const nextDeltaInterval = parseBoundedIntegerInput(
			starSyncDeltaIntervalInput,
			SYNC_AUTO_FETCH_INTERVAL_MIN,
			SYNC_AUTO_FETCH_INTERVAL_MAX,
		);
		const nextFullSweepInterval = parseBoundedIntegerInput(
			starSyncFullSweepIntervalInput,
			STAR_SYNC_FULL_SWEEP_INTERVAL_MIN,
			STAR_SYNC_FULL_SWEEP_INTERVAL_MAX,
		);
		setStarSyncDeltaIntervalError(
			nextDeltaInterval === null ? "请选择 1 到 120 分钟之间的间隔。" : null,
		);
		setStarSyncFullSweepIntervalError(
			nextFullSweepInterval === null
				? "请选择 60 分钟到 7 天之间的扫描目标。"
				: null,
		);
		if (nextDeltaInterval === null || nextFullSweepInterval === null) {
			return;
		}

		setSyncRuntimeConfigSaving(true);
		setSyncRuntimeConfigError(null);
		try {
			const res = await apiPatchAdminSyncRuntimeConfig({
				star_sync_delta_interval_minutes: nextDeltaInterval,
				star_sync_full_sweep_interval_minutes: nextFullSweepInterval,
			});
			setSyncRuntimeConfig(res);
			setStarSyncDeltaIntervalInput(
				String(res.star_sync_delta_interval_minutes ?? nextDeltaInterval),
			);
			setStarSyncFullSweepIntervalInput(
				String(
					res.star_sync_full_sweep_interval_minutes ?? nextFullSweepInterval,
				),
			);
			setStarSyncSettingsDialogOpen(false);
			await Promise.all([
				loadUserSyncRuns({ background: true }),
				loadOverview({ background: true }),
			]);
		} catch (err) {
			setSyncRuntimeConfigError(normalizeErrorMessage(err));
		} finally {
			setSyncRuntimeConfigSaving(false);
		}
	}, [
		loadOverview,
		loadUserSyncRuns,
		starSyncDeltaIntervalInput,
		starSyncFullSweepIntervalInput,
	]);

	const openTaskIntervalSettingsDialog = useCallback(() => {
		setSyncRuntimeConfigError(null);
		setWebhookPushAuditIntervalError(null);
		setSyncAutoFetchIntervalInput(
			syncRuntimeConfig?.sync_auto_fetch_interval_minutes ?? 60,
		);
		setRetryRecentFailuresIntervalInput(
			syncRuntimeConfig?.retry_recent_failures_interval_minutes ??
				RETRY_RECENT_FAILURES_INTERVAL_DEFAULT,
		);
		setDailyBriefScheduleLocalTimeInput(
			syncRuntimeConfig?.daily_brief_schedule_local_time ?? "06:00",
		);
		setWebhookPushAuditIntervalInput(
			String(webhookPushRuntimeConfig?.audit_interval_days ?? 7),
		);
		setTaskIntervalSettingsDialogOpen(true);
	}, [syncRuntimeConfig, webhookPushRuntimeConfig]);

	const openSubscriptionSyncSettingsDialog = useCallback(() => {
		setSyncRuntimeConfigError(null);
		setRepoReleaseWorkerConcurrencyError(null);
		setRepoRefreshSystemBudgetError(null);
		setSyncAutoFetchIntervalInput(
			syncRuntimeConfig?.sync_auto_fetch_interval_minutes ?? 60,
		);
		setRepoReleaseWorkerConcurrencyInput(
			String(syncRuntimeConfig?.repo_release_worker_concurrency ?? 5),
		);
		setRepoRefreshSystemBudgetInput(
			String(syncRuntimeConfig?.repo_refresh_system_budget_per_window ?? 1000),
		);
		setDashboardReleaseFreshnessProfileInput(
			syncRuntimeConfig?.dashboard_release_freshness_profile ?? "balanced",
		);
		setSubscriptionSyncSettingsDialogOpen(true);
	}, [syncRuntimeConfig]);

	const openStarSyncSettingsDialog = useCallback(() => {
		setSyncRuntimeConfigError(null);
		setStarSyncDeltaIntervalError(null);
		setStarSyncFullSweepIntervalError(null);
		setStarSyncDeltaIntervalInput(
			String(syncRuntimeConfig?.star_sync_delta_interval_minutes ?? 30),
		);
		setStarSyncFullSweepIntervalInput(
			String(syncRuntimeConfig?.star_sync_full_sweep_interval_minutes ?? 1_440),
		);
		setStarSyncSettingsDialogOpen(true);
	}, [syncRuntimeConfig]);

	useEffect(() => {
		if (subscriptionSyncSettingsDialogDefaultOpen) return;
		if (routeState.primaryTab !== "subscriptions") return;
		try {
			if (
				window.sessionStorage.getItem(
					ADMIN_SUBSCRIPTION_SETTINGS_AUTO_OPEN_SESSION_KEY,
				) !== "1"
			) {
				return;
			}
			window.sessionStorage.removeItem(
				ADMIN_SUBSCRIPTION_SETTINGS_AUTO_OPEN_SESSION_KEY,
			);
			openSubscriptionSyncSettingsDialog();
		} catch {
			// ignore storage failures
		}
	}, [
		openSubscriptionSyncSettingsDialog,
		routeState.primaryTab,
		subscriptionSyncSettingsDialogDefaultOpen,
	]);

	const loadLlmSchedulerStatus = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!llmStatusLoadedOnceRef.current &&
				llmStatusInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = llmStatusRequestIdRef.current + 1;
			llmStatusRequestIdRef.current = requestId;
			llmStatusInitialRequestInFlightRef.current =
				!llmStatusLoadedOnceRef.current;
			setLlmStatusLoading(true);
			llmStatusControllerRef.current?.abort();
			const abortController = new AbortController();
			llmStatusControllerRef.current = abortController;
			try {
				const res = await apiGetAdminLlmSchedulerStatus(abortController.signal);
				if (requestId !== llmStatusRequestIdRef.current) {
					return;
				}
				setLlmStatus(res);
				llmStatusLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== llmStatusRequestIdRef.current) {
					return;
				}
				if (err instanceof DOMException && err.name === "AbortError") return;
				throw err;
			} finally {
				if (requestId === llmStatusRequestIdRef.current) {
					setLlmStatusLoading(false);
					llmStatusInitialRequestInFlightRef.current = false;
					if (llmStatusControllerRef.current === abortController) {
						llmStatusControllerRef.current = null;
					}
				}
			}
		},
		[llmDemoIdentity],
	);

	const loadLlmActivity = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!llmActivityLoadedOnceRef.current &&
				llmActivityInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = llmActivityRequestIdRef.current + 1;
			llmActivityRequestIdRef.current = requestId;
			llmActivityInitialRequestInFlightRef.current =
				!llmActivityLoadedOnceRef.current;
			setLlmActivityLoading(true);
			setLlmActivityError(null);
			llmActivityControllerRef.current?.abort();
			const abortController = new AbortController();
			llmActivityControllerRef.current = abortController;
			try {
				const response = await apiGetAdminLlmActivity(abortController.signal);
				if (requestId !== llmActivityRequestIdRef.current) return;
				setLlmActivity(response);
				llmActivityLoadedOnceRef.current = true;
			} catch (err) {
				if (err instanceof DOMException && err.name === "AbortError") return;
				if (requestId === llmActivityRequestIdRef.current) {
					setLlmActivityError(normalizeErrorMessage(err));
				}
			} finally {
				if (requestId === llmActivityRequestIdRef.current) {
					setLlmActivityLoading(false);
					llmActivityInitialRequestInFlightRef.current = false;
					if (llmActivityControllerRef.current === abortController) {
						llmActivityControllerRef.current = null;
					}
				}
			}
		},
		[llmDemoIdentity],
	);

	const openLlmSettingsDialog = useCallback(() => {
		setLlmSettingsSaveError(null);
		setLlmMaxConcurrencyInput(String(llmStatus?.max_concurrency ?? ""));
		setLlmModelContextLimitInput(
			typeof llmStatus?.ai_model_context_limit === "number"
				? String(llmStatus.ai_model_context_limit)
				: "",
		);
		setLlmRecoveryEnabledInput(llmStatus?.llm_recovery_enabled ?? false);
		setLlmRecoveryRolloutInput(
			String(llmStatus?.llm_recovery_rollout_percent ?? 0),
		);
		setLlmModelsInput(
			llmStatus?.llm_models?.length
				? llmStatus.llm_models.map((model) => createLlmModelInputRow(model))
				: [createLlmModelInputRow("")],
		);
		setLlmSettingsDialogOpen(true);
	}, [llmStatus]);

	const saveLlmSettings = useCallback(async () => {
		const maxConcurrency = parsePositiveIntegerInput(llmMaxConcurrencyInput);
		if (!maxConcurrency) {
			setLlmSettingsSaveError("并发上限必须是大于 0 的整数。");
			return;
		}
		const normalizedModelContextLimit = llmModelContextLimitInput.trim();
		const aiModelContextLimit =
			normalizedModelContextLimit.length === 0
				? null
				: parsePositiveIntegerInput(normalizedModelContextLimit);
		if (normalizedModelContextLimit.length > 0 && !aiModelContextLimit) {
			setLlmSettingsSaveError(
				"LLM 输入长度上限必须留空，或填写大于 0 的整数。",
			);
			return;
		}
		const modelValues = llmModelsInput.map((row) => row.value);
		const modelError = llmModelsValidationError(modelValues);
		if (modelError) {
			setLlmSettingsSaveError(modelError);
			return;
		}
		const llmModels = normalizeLlmModelsForInput(modelValues);
		const rolloutPercent = Number.parseInt(llmRecoveryRolloutInput.trim(), 10);
		if (
			!Number.isInteger(rolloutPercent) ||
			rolloutPercent < 0 ||
			rolloutPercent > 100
		) {
			setLlmSettingsSaveError("自动恢复灰度必须是 0 到 100 的整数。");
			return;
		}

		setLlmSettingsSaving(true);
		setLlmSettingsSaveError(null);
		try {
			const nextStatus = await apiPatchAdminLlmRuntimeConfig({
				max_concurrency: maxConcurrency,
				ai_model_context_limit: aiModelContextLimit,
				llm_models: llmModels,
				llm_recovery_enabled: llmRecoveryEnabledInput,
				llm_recovery_rollout_percent: rolloutPercent,
			});
			setLlmStatus(nextStatus);
			void loadLlmActivity();
			setLlmSettingsDialogOpen(false);
		} catch (err) {
			setLlmSettingsSaveError(normalizeErrorMessage(err));
		} finally {
			setLlmSettingsSaving(false);
		}
	}, [
		llmMaxConcurrencyInput,
		llmModelContextLimitInput,
		llmModelsInput,
		llmRecoveryEnabledInput,
		llmRecoveryRolloutInput,
		loadLlmActivity,
	]);

	const loadLlmCalls = useCallback(
		async (options?: LoadOptions) => {
			if (
				options?.background &&
				!llmCallsLoadedOnceRef.current &&
				llmCallsInitialRequestInFlightRef.current
			) {
				return;
			}
			const requestId = llmCallsRequestIdRef.current + 1;
			llmCallsRequestIdRef.current = requestId;
			llmCallsInitialRequestInFlightRef.current =
				!llmCallsLoadedOnceRef.current;
			setLlmCallsLoadPhase(
				resolveListLoadPhase(llmCallsLoadedOnceRef.current, options),
			);
			llmCallsControllerRef.current?.abort();
			const abortController = new AbortController();
			llmCallsControllerRef.current = abortController;
			try {
				const params = new URLSearchParams();
				params.set("status", llmStatusFilter);
				params.set("sort", "status_grouped");
				params.set("page", String(llmCallPage));
				params.set("page_size", String(TASK_PAGE_SIZE));
				if (llmModelFilter.trim()) {
					params.set("model", llmModelFilter.trim());
				}
				if (llmSourceFilter.trim()) {
					params.set("source", llmSourceFilter.trim());
				}
				const requestedBy = llmRequestedByFilter.trim();
				if (requestedBy) {
					params.set("requested_by", requestedBy);
				}
				const startedFromUtc = localInputToUtc(llmStartedFromFilter);
				if (startedFromUtc) params.set("started_from", startedFromUtc);
				const startedToUtc = localInputToUtc(llmStartedToFilter);
				if (startedToUtc) params.set("started_to", startedToUtc);
				const finishedFromUtc = localInputToUtc(llmFinishedFromFilter);
				if (finishedFromUtc) params.set("finished_from", finishedFromUtc);
				const finishedBeforeUtc = localInputToUtc(llmFinishedBeforeFilter);
				if (finishedBeforeUtc) {
					params.set("finished_before", finishedBeforeUtc);
				}
				const res = await apiGetAdminLlmCalls(params, abortController.signal);
				if (requestId !== llmCallsRequestIdRef.current) {
					return;
				}
				setLlmCalls(sortLlmCallsForDisplay(res.items));
				setLlmCallTotal(res.total);
				llmCallsLoadedOnceRef.current = true;
			} catch (err) {
				if (requestId !== llmCallsRequestIdRef.current) {
					return;
				}
				if (err instanceof DOMException && err.name === "AbortError") return;
				throw err;
			} finally {
				if (requestId === llmCallsRequestIdRef.current) {
					setLlmCallsLoadPhase("idle");
					llmCallsInitialRequestInFlightRef.current = false;
					if (llmCallsControllerRef.current === abortController) {
						llmCallsControllerRef.current = null;
					}
				}
			}
		},
		[
			llmStatusFilter,
			llmCallPage,
			llmModelFilter,
			llmSourceFilter,
			llmRequestedByFilter,
			llmStartedFromFilter,
			llmStartedToFilter,
			llmFinishedFromFilter,
			llmFinishedBeforeFilter,
			llmDemoIdentity,
		],
	);

	const loadAll = useCallback(
		async (options?: LoadOptions) => {
			setListError(null);
			try {
				await Promise.all([
					loadOverview({ background: true }),
					loadRealtimeTasks(options),
					loadScheduledRuns(options),
					loadUserSyncRuns(options),
					loadSubscriptionRuns(options),
					loadSyncRuntimeConfig(options),
					loadLlmSchedulerStatus(options),
					loadLlmActivity(options),
					loadLlmCalls(options),
				]);
			} catch (err) {
				setListError(normalizeErrorMessage(err));
			}
		},
		[
			loadOverview,
			loadRealtimeTasks,
			loadScheduledRuns,
			loadUserSyncRuns,
			loadSubscriptionRuns,
			loadSyncRuntimeConfig,
			loadLlmSchedulerStatus,
			loadLlmActivity,
			loadLlmCalls,
		],
	);

	const refreshTaskDetail = useCallback(async (taskId: string) => {
		const detail = await apiGetAdminRealtimeTaskDetail(taskId);
		setDetailTask(detail);
	}, []);

	const refreshLlmDetail = useCallback(
		async (callId: string) => {
			llmDetailControllerRef.current?.abort();
			const abortController = new AbortController();
			llmDetailControllerRef.current = abortController;
			const requestId = llmDetailRequestIdRef.current + 1;
			llmDetailRequestIdRef.current = requestId;
			const detail = await apiGetAdminLlmCallDetail(
				callId,
				abortController.signal,
			);
			if (requestId !== llmDetailRequestIdRef.current) return;
			if (activeTaskDrawerLlmCallIdRef.current === callId) {
				setTaskDrawerLlmDetail(detail);
				return;
			}
			setLlmDetail(detail);
		},
		[llmDemoIdentity],
	);

	const loadTaskRelatedLlmCalls = useCallback(
		async (taskId: string) => {
			taskRelatedLlmControllerRef.current?.abort();
			const abortController = new AbortController();
			taskRelatedLlmControllerRef.current = abortController;
			const requestId = taskRelatedLlmRequestIdRef.current + 1;
			taskRelatedLlmRequestIdRef.current = requestId;
			const params = new URLSearchParams();
			params.set("status", "all");
			params.set("sort", "created_desc");
			params.set("page", "1");
			params.set("page_size", "50");
			params.set("parent_task_id", taskId);
			try {
				const res = await apiGetAdminLlmCalls(params, abortController.signal);
				if (requestId !== taskRelatedLlmRequestIdRef.current) return;
				setTaskRelatedLlmCalls(res.items);
			} finally {
				if (taskRelatedLlmControllerRef.current === abortController) {
					taskRelatedLlmControllerRef.current = null;
				}
			}
		},
		[llmDemoIdentity],
	);

	const loadTaskDrawerLlmDetail = useCallback(
		async (callId: string) => {
			taskDrawerLlmControllerRef.current?.abort();
			const abortController = new AbortController();
			taskDrawerLlmControllerRef.current = abortController;
			const requestId = taskDrawerLlmRequestIdRef.current + 1;
			taskDrawerLlmRequestIdRef.current = requestId;
			try {
				const detail = await apiGetAdminLlmCallDetail(
					callId,
					abortController.signal,
				);
				if (
					requestId !== taskDrawerLlmRequestIdRef.current ||
					activeTaskDrawerLlmCallIdRef.current !== callId
				)
					return;
				setTaskDrawerLlmDetail(detail);
			} finally {
				if (taskDrawerLlmControllerRef.current === abortController) {
					taskDrawerLlmControllerRef.current = null;
				}
			}
		},
		[llmDemoIdentity],
	);

	const drainStreamRefreshQueue = useCallback(async () => {
		if (streamRefreshInFlightRef.current) {
			return;
		}
		streamRefreshInFlightRef.current = true;
		try {
			const needFullRefresh = streamPendingFullRefreshRef.current;
			const needLlmRefresh = streamPendingLlmRefreshRef.current;
			const needTranslationRefresh = streamPendingTranslationRefreshRef.current;
			const pendingDetailTaskId = streamPendingDetailTaskIdRef.current;
			const pendingLlmDetailCallId = streamPendingLlmDetailCallIdRef.current;
			streamPendingFullRefreshRef.current = false;
			streamPendingLlmRefreshRef.current = false;
			streamPendingTranslationRefreshRef.current = false;
			streamPendingDetailTaskIdRef.current = null;
			streamPendingLlmDetailCallIdRef.current = null;

			if (needFullRefresh) {
				await Promise.all([
					loadOverview({ background: true }),
					loadRealtimeTasks({ background: true }),
					loadScheduledRuns({ background: true }),
					loadUserSyncRuns({ background: true }),
					loadSubscriptionRuns({ background: true }),
					loadSyncRuntimeConfig({ background: true }),
					loadLlmSchedulerStatus({ background: true }),
					loadLlmActivity({ background: true }),
					loadLlmCalls({ background: true }),
				]);
				const activeDetailTaskId = detailTaskIdRef.current;
				if (activeDetailTaskId) {
					await refreshTaskDetail(activeDetailTaskId);
				}
				const activeLlmDetailId = llmDetailIdRef.current;
				if (activeLlmDetailId) {
					await refreshLlmDetail(activeLlmDetailId);
				}
				if (needTranslationRefresh) {
					setRefreshNonce((prev) => prev + 1);
				}
				return;
			}

			if (needLlmRefresh) {
				await Promise.all([
					loadLlmSchedulerStatus({ background: true }),
					loadLlmActivity({ background: true }),
					loadLlmCalls({ background: true }),
				]);
			}

			if (needTranslationRefresh) {
				setRefreshNonce((prev) => prev + 1);
			}

			if (pendingDetailTaskId) {
				await refreshTaskDetail(pendingDetailTaskId);
			}

			if (pendingLlmDetailCallId) {
				await refreshLlmDetail(pendingLlmDetailCallId);
			}
		} catch (err) {
			setError(normalizeErrorMessage(err));
		} finally {
			streamRefreshInFlightRef.current = false;
			if (
				streamPendingFullRefreshRef.current ||
				streamPendingLlmRefreshRef.current ||
				streamPendingTranslationRefreshRef.current ||
				streamPendingDetailTaskIdRef.current ||
				streamPendingLlmDetailCallIdRef.current
			) {
				void drainStreamRefreshQueue();
			}
		}
	}, [
		loadOverview,
		loadRealtimeTasks,
		loadScheduledRuns,
		loadUserSyncRuns,
		loadSubscriptionRuns,
		loadSyncRuntimeConfig,
		loadLlmSchedulerStatus,
		loadLlmActivity,
		loadLlmCalls,
		refreshTaskDetail,
		refreshLlmDetail,
	]);

	const scheduleStreamRefresh = useCallback(
		(
			mode: "all" | "detail" | "llm" | "llm_detail" | "translation",
			id?: string,
		) => {
			if (mode === "all") {
				streamPendingFullRefreshRef.current = true;
				streamPendingDetailTaskIdRef.current = null;
				streamPendingLlmRefreshRef.current = false;
				streamPendingLlmDetailCallIdRef.current = null;
			} else if (mode === "detail" && id) {
				streamPendingDetailTaskIdRef.current = id;
			} else if (mode === "llm") {
				streamPendingLlmRefreshRef.current = true;
			} else if (mode === "llm_detail" && id) {
				streamPendingLlmRefreshRef.current = true;
				streamPendingLlmDetailCallIdRef.current = id;
			} else if (mode === "translation") {
				streamPendingTranslationRefreshRef.current = true;
			}

			if (streamRefreshTimerRef.current !== null) {
				return;
			}
			streamRefreshTimerRef.current = window.setTimeout(() => {
				streamRefreshTimerRef.current = null;
				void drainStreamRefreshQueue();
			}, STREAM_REFRESH_DELAY_MS);
		},
		[drainStreamRefreshQueue],
	);

	useEffect(() => {
		setListError(null);
		void loadOverview().catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadOverview]);

	useEffect(() => {
		setListError(null);
		const options = tasksLoadedOnceRef.current
			? { background: true }
			: undefined;
		void loadRealtimeTasks(options).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadRealtimeTasks]);

	useEffect(() => {
		setListError(null);
		const options = scheduledRunsLoadedOnceRef.current
			? { background: true }
			: undefined;
		void loadScheduledRuns(options).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadScheduledRuns]);

	useEffect(() => {
		setListError(null);
		const options = userSyncRunsLoadedOnceRef.current
			? { background: true }
			: undefined;
		void loadUserSyncRuns(options).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadUserSyncRuns]);

	useEffect(() => {
		setListError(null);
		const options = subscriptionRunsLoadedOnceRef.current
			? { background: true }
			: undefined;
		void loadSubscriptionRuns(options).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadSubscriptionRuns]);

	useEffect(() => {
		setListError(null);
		const options = syncRuntimeConfigLoadedOnceRef.current
			? { background: true }
			: undefined;
		void loadSyncRuntimeConfig(options).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadSyncRuntimeConfig]);

	useEffect(() => {
		setListError(null);
		const llmStatusOptions = llmStatusLoadedOnceRef.current
			? { background: true }
			: undefined;
		const llmCallOptions = llmCallsLoadedOnceRef.current
			? { background: true }
			: undefined;
		const llmActivityOptions = llmActivityLoadedOnceRef.current
			? { background: true }
			: undefined;
		void Promise.all([
			loadLlmSchedulerStatus(llmStatusOptions),
			loadLlmActivity(llmActivityOptions),
			loadLlmCalls(llmCallOptions),
		]).catch((err) => {
			setListError(normalizeErrorMessage(err));
		});
	}, [loadLlmSchedulerStatus, loadLlmActivity, loadLlmCalls]);

	useEffect(() => {
		if (!activeRouteTaskId) {
			setDetailTask(null);
			setDetailLoading(false);
			return;
		}
		if (detailTask?.task.id === activeRouteTaskId) {
			return;
		}
		let canceled = false;
		setDetailLoading(true);
		setError(null);
		void refreshTaskDetail(activeRouteTaskId)
			.catch((err) => {
				if (!canceled) {
					setError(normalizeErrorMessage(err));
				}
			})
			.finally(() => {
				if (!canceled) {
					setDetailLoading(false);
				}
			});
		return () => {
			canceled = true;
		};
	}, [activeRouteTaskId, detailTask?.task.id, refreshTaskDetail]);

	useEffect(() => {
		if (!activeRouteTaskId) {
			taskRelatedLlmControllerRef.current?.abort();
			taskRelatedLlmRequestIdRef.current += 1;
			setTaskRelatedLlmCalls([]);
			setTaskRelatedLlmLoading(false);
			return;
		}
		let canceled = false;
		setTaskRelatedLlmLoading(true);
		void loadTaskRelatedLlmCalls(activeRouteTaskId)
			.catch((err) => {
				if (
					!canceled &&
					!(err instanceof DOMException && err.name === "AbortError")
				) {
					setError(normalizeErrorMessage(err));
				}
			})
			.finally(() => {
				if (!canceled) {
					setTaskRelatedLlmLoading(false);
				}
			});
		return () => {
			canceled = true;
			taskRelatedLlmControllerRef.current?.abort();
			taskRelatedLlmRequestIdRef.current += 1;
		};
	}, [activeRouteTaskId, loadTaskRelatedLlmCalls]);

	useEffect(() => {
		if (!activeTaskDrawerLlmCallId) {
			taskDrawerLlmControllerRef.current?.abort();
			taskDrawerLlmRequestIdRef.current += 1;
			setTaskDrawerLlmDetail(null);
			setTaskDrawerLlmLoading(false);
			return;
		}
		if (taskDrawerLlmDetail?.id === activeTaskDrawerLlmCallId) {
			return;
		}
		let canceled = false;
		setTaskDrawerLlmLoading(true);
		setError(null);
		void loadTaskDrawerLlmDetail(activeTaskDrawerLlmCallId)
			.catch((err) => {
				if (
					!canceled &&
					!(err instanceof DOMException && err.name === "AbortError")
				) {
					setError(normalizeErrorMessage(err));
				}
			})
			.finally(() => {
				if (!canceled) {
					setTaskDrawerLlmLoading(false);
				}
			});
		return () => {
			canceled = true;
		};
	}, [
		activeTaskDrawerLlmCallId,
		loadTaskDrawerLlmDetail,
		taskDrawerLlmDetail?.id,
	]);

	useEffect(() => {
		return () => {
			if (streamRefreshTimerRef.current !== null) {
				window.clearTimeout(streamRefreshTimerRef.current);
				streamRefreshTimerRef.current = null;
			}
		};
	}, []);

	useEffect(() => {
		if (
			typeof window === "undefined" ||
			typeof window.EventSource === "undefined"
		) {
			setStreamStatus("reconnecting");
			return;
		}

		let disposed = false;
		let reconnectTimer: number | null = null;
		let source: EventSource | null = null;

		const closeSource = () => {
			if (source) {
				source.close();
				source = null;
			}
		};

		const connect = () => {
			if (disposed) return;
			setStreamStatus((prev) =>
				prev === "connected" || prev === "reconnecting"
					? "reconnecting"
					: "connecting",
			);
			const nextSource = apiOpenAdminJobsEventsStream();
			source = nextSource;

			const onJobEvent = (evt: Event) => {
				const message = evt as MessageEvent<string>;
				let parsed: AdminJobsStreamEvent | null = null;
				try {
					parsed = JSON.parse(message.data) as AdminJobsStreamEvent;
				} catch {
					parsed = null;
				}
				if (!parsed) {
					scheduleStreamRefresh("all");
					return;
				}

				if (parsed.event_type === "task.progress") {
					const activeDetailTaskId = detailTaskIdRef.current;
					if (activeDetailTaskId && activeDetailTaskId === parsed.task_id) {
						scheduleStreamRefresh("detail", activeDetailTaskId);
					}
					return;
				}

				scheduleStreamRefresh("all");
			};
			const onLlmCallEvent = (evt: Event) => {
				const message = evt as MessageEvent<string>;
				let parsed: AdminLlmCallStreamEvent | null = null;
				try {
					parsed = JSON.parse(message.data) as AdminLlmCallStreamEvent;
				} catch {
					parsed = null;
				}
				if (!parsed) {
					scheduleStreamRefresh("llm");
					return;
				}

				const activeLlmDetailId = llmDetailIdRef.current;
				if (activeLlmDetailId && activeLlmDetailId === parsed.call_id) {
					scheduleStreamRefresh("llm_detail", activeLlmDetailId);
					return;
				}

				scheduleStreamRefresh("llm");
			};
			const onLlmSchedulerEvent = () => {
				scheduleStreamRefresh("llm");
			};
			const onTranslationEvent = (evt: Event) => {
				const message = evt as MessageEvent<string>;
				let parsed: AdminTranslationStreamEvent | null = null;
				try {
					parsed = JSON.parse(message.data) as AdminTranslationStreamEvent;
				} catch {
					parsed = null;
				}
				if (!parsed) {
					scheduleStreamRefresh("translation");
					return;
				}

				scheduleStreamRefresh("translation");
			};

			nextSource.addEventListener("job.event", onJobEvent as EventListener);
			nextSource.addEventListener("llm.call", onLlmCallEvent as EventListener);
			nextSource.addEventListener(
				"llm.scheduler",
				onLlmSchedulerEvent as EventListener,
			);
			nextSource.addEventListener(
				"translation.event",
				onTranslationEvent as EventListener,
			);
			nextSource.onopen = () => {
				if (disposed) return;
				setStreamStatus("connected");
			};
			nextSource.onerror = () => {
				nextSource.removeEventListener(
					"job.event",
					onJobEvent as EventListener,
				);
				nextSource.removeEventListener(
					"llm.call",
					onLlmCallEvent as EventListener,
				);
				nextSource.removeEventListener(
					"llm.scheduler",
					onLlmSchedulerEvent as EventListener,
				);
				nextSource.removeEventListener(
					"translation.event",
					onTranslationEvent as EventListener,
				);
				closeSource();
				if (disposed) return;
				setStreamStatus("reconnecting");
				if (reconnectTimer !== null) {
					window.clearTimeout(reconnectTimer);
				}
				reconnectTimer = window.setTimeout(() => {
					reconnectTimer = null;
					connect();
				}, STREAM_RECONNECT_DELAY_MS);
			};
		};

		connect();

		return () => {
			disposed = true;
			if (reconnectTimer !== null) {
				window.clearTimeout(reconnectTimer);
				reconnectTimer = null;
			}
			closeSource();
		};
	}, [scheduleStreamRefresh]);

	const onOpenTaskDetail = useCallback(
		(taskId: string) => {
			setError(null);
			setLlmDetail(null);
			if (tab === "subscriptions") {
				navigateAdminJobsRoute({
					primaryTab: "subscriptions",
					translationView,
					taskDrawerRoute: null,
					drawerFromTab: null,
					subscriptionDetailTaskId: taskId,
				});
				return;
			}
			navigateAdminJobsRoute({
				primaryTab: tab,
				translationView,
				taskDrawerRoute: { taskId, llmCallId: null },
				drawerFromTab: tab,
				subscriptionDetailTaskId: null,
			});
		},
		[navigateAdminJobsRoute, tab, translationView],
	);

	const onOpenSubscriptionRunTask = useCallback(
		(taskId: string) => {
			setError(null);
			setLlmDetail(null);
			navigateAdminJobsRoute({
				primaryTab: "subscriptions",
				translationView,
				taskDrawerRoute: { taskId, llmCallId: null },
				drawerFromTab: "subscriptions",
				subscriptionDetailTaskId: null,
			});
		},
		[navigateAdminJobsRoute, translationView],
	);

	const onOpenSyncTaskDetailFromSettings = useCallback(
		(taskId: string) => {
			setSubscriptionSyncSettingsDialogOpen(false);
			window.setTimeout(() => {
				if (tab === "subscriptions") {
					onOpenSubscriptionRunTask(taskId);
					return;
				}
				onOpenTaskDetail(taskId);
			}, 150);
		},
		[onOpenSubscriptionRunTask, onOpenTaskDetail, tab],
	);

	const onBackToSubscriptionRuns = useCallback(() => {
		navigateAdminJobsRoute({
			primaryTab: "subscriptions",
			translationView,
			taskDrawerRoute: null,
			drawerFromTab: null,
			subscriptionDetailTaskId: null,
		});
	}, [navigateAdminJobsRoute, translationView]);

	const onOpenLlmCallDetail = useCallback(
		async (callId: string) => {
			setLlmDetailLoading(true);
			setError(null);
			try {
				await refreshLlmDetail(callId);
			} catch (err) {
				if (!(err instanceof DOMException && err.name === "AbortError")) {
					setError(normalizeErrorMessage(err));
				}
			} finally {
				setLlmDetailLoading(false);
			}
		},
		[refreshLlmDetail],
	);

	const onOpenTaskLlmDetail = useCallback(
		(callId: string) => {
			if (!activeTaskDrawerTaskId) return;
			setError(null);
			navigateAdminJobsRoute({
				primaryTab: tab,
				translationView,
				taskDrawerRoute: {
					taskId: activeTaskDrawerTaskId,
					llmCallId: callId,
				},
				drawerFromTab: taskDrawerFromTab,
			});
		},
		[
			activeTaskDrawerTaskId,
			navigateAdminJobsRoute,
			tab,
			taskDrawerFromTab,
			translationView,
		],
	);

	const onCloseTaskDrawer = useCallback(() => {
		navigateAdminJobsRoute({
			primaryTab: taskDrawerFromTab ?? "realtime",
			translationView,
			taskDrawerRoute: null,
			drawerFromTab: null,
		});
	}, [navigateAdminJobsRoute, taskDrawerFromTab, translationView]);

	const onBackToTaskDetail = useCallback(() => {
		if (!activeTaskDrawerTaskId) return;
		navigateAdminJobsRoute({
			primaryTab: tab,
			translationView,
			taskDrawerRoute: {
				taskId: activeTaskDrawerTaskId,
				llmCallId: null,
			},
			drawerFromTab: taskDrawerFromTab,
		});
	}, [
		activeTaskDrawerTaskId,
		navigateAdminJobsRoute,
		tab,
		taskDrawerFromTab,
		translationView,
	]);

	const onOpenParentTaskFromLlm = useCallback(
		(taskId: string | null) => {
			if (!taskId) return;
			setLlmDetail(null);
			onOpenTaskDetail(taskId);
		},
		[onOpenTaskDetail],
	);

	const onRetryTask = useCallback(
		async (taskId: string) => {
			setTaskActionBusyId(taskId);
			setError(null);
			setListError(null);
			try {
				await apiRetryAdminRealtimeTask(taskId);
				await loadAll({ background: true });
			} catch (err) {
				setError(normalizeErrorMessage(err));
			} finally {
				setTaskActionBusyId(null);
			}
		},
		[loadAll],
	);

	const onCancelTask = useCallback(
		async (taskId: string) => {
			setTaskActionBusyId(taskId);
			setError(null);
			setListError(null);
			try {
				await apiCancelAdminRealtimeTask(taskId);
				await loadAll({ background: true });
			} catch (err) {
				setError(normalizeErrorMessage(err));
			} finally {
				setTaskActionBusyId(null);
			}
		},
		[loadAll],
	);

	const streamLabel =
		streamStatus === "connected"
			? "SSE 已连接"
			: streamStatus === "reconnecting"
				? "SSE 重连中..."
				: "SSE 连接中...";
	const streamTone = streamStatusTone(streamStatus);
	const activeDetailTone = detailTaskTone ?? taskStatusTone("");
	const activeTaskDrawerLlmTone = taskDrawerLlmDetail
		? taskStatusTone(taskDrawerLlmDetail.status)
		: null;
	const openLlmDetailTone = llmDetail ? taskStatusTone(llmDetail.status) : null;
	const cancelRequestedBadgeClass =
		"border-amber-300 bg-amber-100 text-amber-900 dark:border-amber-500/60 dark:bg-amber-500/20 dark:text-amber-100";

	return (
		<div className="space-y-4">
			<Card className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm">
				<CardHeader className="px-0 pb-3 sm:px-6 sm:pb-6">
					<CardTitle>任务总览</CardTitle>
				</CardHeader>
				<CardContent
					className="grid grid-cols-3 gap-2 px-4 pb-4 pt-0 sm:grid-cols-2 sm:gap-3 sm:px-6 sm:pb-6 lg:grid-cols-3"
					data-testid="job-overview-metrics"
				>
					<div className="min-w-0 px-1 py-1 sm:rounded-lg sm:border sm:bg-card/70 sm:p-3">
						<p className="truncate text-[10px] text-muted-foreground leading-tight sm:text-xs">
							队列中
						</p>
						<p className="mt-0.5 truncate text-base font-semibold sm:mt-1 sm:text-xl">
							{formatCount(overview?.queued)}
						</p>
					</div>
					<div className="min-w-0 px-1 py-1 sm:rounded-lg sm:border sm:bg-card/70 sm:p-3">
						<p className="truncate text-[10px] text-muted-foreground leading-tight sm:text-xs">
							运行中
						</p>
						<p className="mt-0.5 truncate text-base font-semibold sm:mt-1 sm:text-xl">
							{formatCount(overview?.running)}
						</p>
					</div>
					<div className="min-w-0 px-1 py-1 sm:rounded-lg sm:border sm:bg-card/70 sm:p-3">
						<p className="truncate text-[10px] text-muted-foreground leading-tight sm:text-xs">
							<span className="sm:hidden">近24h成/败</span>
							<span className="hidden sm:inline">近24h 成功 / 失败</span>
						</p>
						<p className="mt-0.5 truncate text-base font-semibold sm:mt-1 sm:text-xl">
							{formatCount(overview?.succeeded_24h)} /{" "}
							{formatCount(overview?.failed_24h)}
						</p>
					</div>
				</CardContent>
			</Card>

			<Tabs
				value={tab}
				onValueChange={(nextValue) =>
					navigateAdminJobsRoute({
						primaryTab: nextValue as AdminJobsPrimaryTab,
						translationView,
						taskDrawerRoute: null,
						drawerFromTab: null,
					})
				}
				className="space-y-4"
			>
				<div className="flex flex-col gap-3 lg:flex-row lg:items-center lg:justify-between">
					<TabsList className="grid !h-[72px] w-full grid-cols-3 auto-rows-[32px] sm:grid-cols-4 lg:!h-auto lg:grid-cols-7 xl:inline-flex xl:w-auto">
						<TabsTrigger
							value="realtime"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							实时异步任务
						</TabsTrigger>
						<TabsTrigger
							value="scheduled"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							计划任务
						</TabsTrigger>
						<TabsTrigger
							value="user_sync"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							用户同步
						</TabsTrigger>
						<TabsTrigger
							value="subscriptions"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							订阅同步
						</TabsTrigger>
						<TabsTrigger
							value="llm"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							LLM调度
						</TabsTrigger>
						<TabsTrigger
							value="translations"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							翻译调度
						</TabsTrigger>
						<TabsTrigger
							value="ai_records"
							className="!h-8 font-mono text-[11px] sm:text-xs"
						>
							内容处理
						</TabsTrigger>
					</TabsList>
					<div className="flex flex-wrap items-center gap-2">
						<Button
							variant="secondary"
							size="sm"
							disabled={isRefreshingData}
							onClick={() => {
								setRefreshNonce((prev) => prev + 1);
								void loadAll({ background: true });
							}}
						>
							刷新
						</Button>
						<StatusBadge label={streamLabel} tone={streamTone} />
					</div>
				</div>

				{error ? <p className="text-destructive text-sm">{error}</p> : null}

				<TabsContent value="realtime">
					<Card>
						<CardHeader>
							<div className="flex items-center gap-2">
								<CardTitle>实时异步任务</CardTitle>
								<Tooltip>
									<TooltipTrigger asChild>
										<Button
											type="button"
											variant="ghost"
											size="icon"
											className="text-muted-foreground size-7 rounded-full"
										>
											<CircleHelp className="size-4" />
											<span className="sr-only">实时异步任务说明</span>
										</Button>
									</TooltipTrigger>
									<TooltipContent side="right" sideOffset={6}>
										监控系统内部任务，并支持重试与取消。
									</TooltipContent>
								</Tooltip>
							</div>
						</CardHeader>
						<CardContent className="space-y-4">
							<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
								<FilterSelect
									value={statusFilter}
									onValueChange={(nextValue) => {
										setTaskPage(1);
										setStatusFilter(nextValue);
									}}
									options={REALTIME_STATUS_FILTER_OPTIONS}
									placeholder="状态筛选"
									ariaLabel="实时异步任务状态筛选"
									className="w-full sm:w-[220px]"
								/>
								<span className="text-muted-foreground text-xs">
									共 {formatCount(taskTotal)} 个任务 · 当前用户 #{currentUserId}
								</span>
							</div>

							<ListSurfaceShell
								state={realtimeListSurface.state}
								refreshing={realtimeListSurface.showRefreshing}
								className="space-y-3"
							>
								{realtimeListSurface.showRefreshing ? (
									<ListRefreshingNotice label="任务列表更新中..." />
								) : null}
								{listError && tasks.length > 0 ? (
									<ListInlineError
										title="实时任务刷新失败"
										summary={listError}
										actionLabel="重试"
										onAction={() =>
											void loadRealtimeTasks({ background: true })
										}
									/>
								) : null}
								{realtimeListSurface.state === "blocking-error" ? (
									<ListBlockingErrorState
										title="实时任务加载失败"
										summary={listError ?? "当前无法读取实时任务列表。"}
										actionLabel="重试"
										onAction={() => void loadRealtimeTasks()}
									/>
								) : realtimeListSurface.state === "initial-loading" ? (
									<CardListSkeleton count={4} />
								) : realtimeListSurface.state === "empty" ? (
									<ListEmptyState
										title="暂无任务"
										description="当前筛选条件下没有匹配的实时异步任务。"
									/>
								) : (
									<div className="space-y-2">
										{tasks.map((task) => {
											const busy = taskActionBusyId === task.id;
											const displayStatus = realtimeTaskDisplayStatus(task);
											const tone = taskStatusTone(displayStatus);
											return (
												<div
													key={task.id}
													className="bg-card/70 flex flex-col gap-3 rounded-lg border p-3 transition-colors duration-200 hover:bg-card/90 lg:flex-row lg:items-center lg:justify-between"
												>
													<div className="min-w-0">
														<div className="flex flex-wrap items-center gap-2">
															<p className="font-medium text-sm">
																{taskTypeLabel(task.task_type)}
															</p>
															<StatusBadge
																label={taskStatusLabel(displayStatus)}
																tone={tone}
															/>
															{task.cancel_requested ? (
																<FlagBadge
																	label="已请求取消"
																	className={cancelRequestedBadgeClass}
																/>
															) : null}
														</div>
														<p className="text-muted-foreground mt-1 text-xs">
															类型：
															<span className="font-mono">
																{task.task_type}
															</span>
														</p>
														<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
															ID: {task.id}
														</p>
														<div className="mt-1 flex flex-wrap gap-1.5 text-xs">
															<span className="bg-muted/60 rounded px-2 py-0.5">
																创建 {formatLocalHm(task.created_at)}
															</span>
															<span className="bg-muted/60 rounded px-2 py-0.5">
																开始 {formatLocalHm(task.started_at)}
															</span>
															<span className="bg-muted/60 rounded px-2 py-0.5">
																完成 {formatLocalHm(task.finished_at)}
															</span>
														</div>
														{task.error_message ? (
															<p className="text-destructive mt-1 text-xs font-medium">
																失败原因：{task.error_message}
															</p>
														) : null}
														{(() => {
															const renderer =
																PLAN_TASK_RUN_RENDERERS[task.task_type];
															if (!renderer) return null;
															const summary = parsePlanTaskResult(
																(task as { result_json?: string | null })
																	.result_json,
															);
															return summary ? renderer(summary) : null;
														})()}
													</div>
													<div className="flex flex-wrap gap-2">
														<Button
															variant="outline"
															disabled={tasksActionsDisabled}
															onClick={() => void onOpenTaskDetail(task.id)}
														>
															详情
														</Button>
														<Button
															variant="outline"
															disabled={
																tasksActionsDisabled ||
																busy ||
																task.status === "queued" ||
																task.status === "running"
															}
															onClick={() => void onRetryTask(task.id)}
														>
															重试
														</Button>
														<Button
															variant="destructive"
															disabled={
																tasksActionsDisabled ||
																busy ||
																task.status === "succeeded" ||
																task.status === "failed" ||
																task.status === "canceled"
															}
															onClick={() => void onCancelTask(task.id)}
														>
															取消
														</Button>
													</div>
												</div>
											);
										})}
									</div>
								)}
							</ListSurfaceShell>

							<div className="flex items-center justify-between">
								<p className="text-muted-foreground text-xs">
									第 {taskPage}/{taskTotalPages} 页
								</p>
								<div className="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										disabled={taskPage <= 1 || tasksLoadPhase !== "idle"}
										onClick={() => setTaskPage((prev) => Math.max(1, prev - 1))}
									>
										上一页
									</Button>
									<Button
										variant="outline"
										size="sm"
										disabled={
											taskPage >= taskTotalPages || tasksLoadPhase !== "idle"
										}
										onClick={() =>
											setTaskPage((prev) => Math.min(taskTotalPages, prev + 1))
										}
									>
										下一页
									</Button>
								</div>
							</div>
						</CardContent>
					</Card>
				</TabsContent>

				<TabsContent value="scheduled">
					<div className="grid gap-4 lg:grid-cols-[280px_minmax(0,1fr)]">
						<Card className="hidden lg:block">
							<CardHeader className="pb-3">
								{/* Not "计划任务": the records card owns that heading and a
								    second one makes every heading query ambiguous. */}
								<CardTitle className="text-sm">任务类型</CardTitle>
							</CardHeader>
							<CardContent className="pt-0">
								<PlanTaskColumn
									tasks={planTasks}
									selectedTaskType={selectedPlanTaskType}
									onSelect={selectPlanTaskType}
									inflightTaskTypes={planTaskInflight}
									onTrigger={triggerPlanTask}
									triggerBusyTaskType={planTaskTriggerBusy}
								/>
							</CardContent>
						</Card>
						<Card>
							<CardHeader className="flex flex-row items-start justify-between gap-4">
								<div className="space-y-1.5">
									<CardTitle>计划任务</CardTitle>
									<Sheet>
										<SheetTrigger asChild>
											<Button
												type="button"
												variant="outline"
												size="sm"
												className="lg:hidden"
											>
												选择任务类型
											</Button>
										</SheetTrigger>
										<SheetContent side="left" className="w-80 overflow-y-auto">
											<SheetHeader>
												<SheetTitle>任务类型</SheetTitle>
											</SheetHeader>
											<div className="px-4 pb-6">
												<PlanTaskColumn
													tasks={planTasks}
													selectedTaskType={selectedPlanTaskType}
													onSelect={selectPlanTaskType}
													inflightTaskTypes={planTaskInflight}
													onTrigger={triggerPlanTask}
													triggerBusyTaskType={planTaskTriggerBusy}
												/>
											</div>
										</SheetContent>
									</Sheet>
								</div>
								<Button
									type="button"
									variant="outline"
									size="icon"
									aria-label="配置计划任务间隔"
									onClick={openTaskIntervalSettingsDialog}
									disabled={
										!syncRuntimeConfig ||
										!webhookPushRuntimeConfig ||
										syncRuntimeConfigSaving
									}
								>
									<Settings2 />
								</Button>
							</CardHeader>
							<CardContent className="space-y-4">
								<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
									<FilterSelect
										value={scheduledRunStatusFilter}
										onValueChange={(nextValue) => {
											setScheduledRunPage(1);
											setScheduledRunStatusFilter(nextValue);
										}}
										options={REALTIME_STATUS_FILTER_OPTIONS}
										placeholder="状态筛选"
										ariaLabel="计划任务状态筛选"
										className="w-full sm:w-[220px]"
									/>
									<p className="text-muted-foreground text-xs">
										共 {formatCount(scheduledRunTotal)} 条
									</p>
								</div>

								<ListSurfaceShell
									state={scheduledListSurface.state}
									refreshing={scheduledListSurface.showRefreshing}
									className="space-y-3"
								>
									{scheduledListSurface.showRefreshing ? (
										<ListRefreshingNotice label="运行记录更新中..." />
									) : null}
									{listError && scheduledRuns.length > 0 ? (
										<ListInlineError
											title="计划任务刷新失败"
											summary={listError}
											actionLabel="重试"
											onAction={() =>
												void loadScheduledRuns({ background: true })
											}
										/>
									) : null}
									{scheduledListSurface.state === "blocking-error" ? (
										<ListBlockingErrorState
											title="计划任务加载失败"
											summary={listError ?? "当前无法读取计划任务记录。"}
											actionLabel="重试"
											onAction={() => void loadScheduledRuns()}
										/>
									) : scheduledListSurface.state === "initial-loading" ? (
										<CardListSkeleton count={4} />
									) : scheduledListSurface.state === "empty" ? (
										<ListEmptyState
											title="暂无运行记录"
											description="当前筛选条件下没有匹配的计划任务记录。"
										/>
									) : (
										<div className="space-y-2">
											{scheduledRuns.map((task) => {
												const busy = taskActionBusyId === task.id;
												const displayStatus = realtimeTaskDisplayStatus(task);
												const tone = taskStatusTone(displayStatus);
												return (
													<div
														key={task.id}
														className="bg-card/70 flex flex-col gap-3 rounded-lg border p-3 transition-colors duration-200 hover:bg-card/90 lg:flex-row lg:items-center lg:justify-between"
													>
														<div className="min-w-0">
															<div className="flex flex-wrap items-center gap-2">
																<p className="font-medium text-sm">
																	{taskTypeLabel(task.task_type)}
																</p>
																<StatusBadge
																	label={taskStatusLabel(displayStatus)}
																	tone={tone}
																/>
																{task.cancel_requested ? (
																	<FlagBadge
																		label="已请求取消"
																		className={cancelRequestedBadgeClass}
																	/>
																) : null}
															</div>
															<p className="text-muted-foreground mt-1 text-xs">
																类型：
																<span className="font-mono">
																	{task.task_type}
																</span>
															</p>
															<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
																ID: {task.id}
															</p>
															<div className="mt-1 flex flex-wrap gap-1.5 text-xs">
																<span className="bg-muted/60 rounded px-2 py-0.5">
																	创建 {formatLocalHm(task.created_at)}
																</span>
																<span className="bg-muted/60 rounded px-2 py-0.5">
																	完成 {formatLocalHm(task.finished_at)}
																</span>
															</div>
															{task.error_message ? (
																<p className="text-destructive mt-1 text-xs font-medium">
																	失败原因：{task.error_message}
																</p>
															) : null}
														</div>
														<div className="flex flex-wrap gap-2">
															<Button
																variant="outline"
																disabled={scheduledRunActionsDisabled}
																onClick={() => void onOpenTaskDetail(task.id)}
															>
																详情
															</Button>
															{task.task_type !== "webhook.push.audit" ? (
																<Button
																	variant="outline"
																	disabled={
																		scheduledRunActionsDisabled ||
																		busy ||
																		task.status === "queued" ||
																		task.status === "running"
																	}
																	onClick={() => void onRetryTask(task.id)}
																>
																	重试
																</Button>
															) : null}
															<Button
																variant="destructive"
																disabled={
																	scheduledRunActionsDisabled ||
																	busy ||
																	task.status === "succeeded" ||
																	task.status === "failed" ||
																	task.status === "canceled"
																}
																onClick={() => void onCancelTask(task.id)}
															>
																取消
															</Button>
														</div>
													</div>
												);
											})}
										</div>
									)}
								</ListSurfaceShell>

								<div className="flex items-center justify-between">
									<p className="text-muted-foreground text-xs">
										第 {scheduledRunPage}/{scheduledRunTotalPages} 页
									</p>
									<div className="flex gap-2">
										<Button
											variant="outline"
											size="sm"
											disabled={
												scheduledRunPage <= 1 ||
												scheduledRunsLoadPhase !== "idle"
											}
											onClick={() =>
												setScheduledRunPage((prev) => Math.max(1, prev - 1))
											}
										>
											上一页
										</Button>
										<Button
											variant="outline"
											size="sm"
											disabled={
												scheduledRunPage >= scheduledRunTotalPages ||
												scheduledRunsLoadPhase !== "idle"
											}
											onClick={() =>
												setScheduledRunPage((prev) =>
													Math.min(scheduledRunTotalPages, prev + 1),
												)
											}
										>
											下一页
										</Button>
									</div>
								</div>
							</CardContent>
						</Card>
					</div>
				</TabsContent>

				<TabsContent value="user_sync">
					<Card className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm">
						<CardHeader className="flex flex-row items-start justify-between gap-4 px-0 pb-3 sm:px-6 sm:pb-6">
							<div className="space-y-1.5">
								<CardTitle>用户同步</CardTitle>
								<p className="text-muted-foreground text-sm">
									星标增量与全量对账的独立计划任务。
								</p>
							</div>
							<Button
								type="button"
								variant="outline"
								size="icon"
								aria-label="打开用户同步设置"
								onClick={openStarSyncSettingsDialog}
								disabled={!syncRuntimeConfig || syncRuntimeConfigSaving}
							>
								<Settings2 />
							</Button>
						</CardHeader>
						<CardContent className="space-y-4 px-0 pb-0 pt-0 sm:px-6 sm:pb-6">
							<div
								className="grid grid-cols-2 gap-2 md:grid-cols-4 md:gap-3"
								data-testid="user-sync-metrics"
							>
								<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
									<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
										星标增量
									</p>
									<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
										{formatCount(
											syncRuntimeConfig?.star_sync_delta_interval_minutes ?? 30,
										)}{" "}
										分钟
									</p>
									<p className="mt-1 hidden text-muted-foreground text-xs md:block">
										下次仅读取最新窗口
									</p>
								</div>
								<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
									<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
										全量扫描目标
									</p>
									<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
										{formatStarSyncFullSweepInterval(
											syncRuntimeConfig?.star_sync_full_sweep_interval_minutes ??
												1_440,
										)}
									</p>
									<p className="mt-1 hidden text-muted-foreground text-xs md:block">
										每轮拆成等价分片
									</p>
								</div>
								<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
									<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
										全量进度
									</p>
									<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
										{syncRuntimeConfig?.star_sync?.active_epochs[0]
											? `${formatCount(syncRuntimeConfig.star_sync.active_epochs[0].processed_items)} / ${formatCount(syncRuntimeConfig.star_sync.active_epochs[0].total_count_at_start)}`
											: "空闲"}
									</p>
									<p className="mt-1 hidden text-muted-foreground text-xs md:block">
										当前全量扫描 Epoch
									</p>
								</div>
								<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
									<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
										上次全量完成
									</p>
									<p className="mt-0.5 truncate font-mono text-sm font-semibold md:mt-1 md:text-base">
										{formatLocalDateTime(
											syncRuntimeConfig?.star_sync
												?.last_full_sweep_completed_at ?? null,
										)}
									</p>
									<p className="mt-1 hidden text-muted-foreground text-xs md:block">
										最后一轮完整扫描
									</p>
								</div>
							</div>

							<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
								<FilterSelect
									value={userSyncRunStatusFilter}
									onValueChange={(nextValue) => {
										setUserSyncRunPage(1);
										setUserSyncRunStatusFilter(nextValue);
									}}
									options={REALTIME_STATUS_FILTER_OPTIONS}
									placeholder="状态筛选"
									ariaLabel="用户同步任务状态筛选"
									className="w-full sm:w-[220px]"
								/>
								<p className="text-muted-foreground text-xs">
									共 {formatCount(userSyncRunTotal)} 条
								</p>
							</div>

							<ListSurfaceShell
								state={userSyncListSurface.state}
								refreshing={userSyncListSurface.showRefreshing}
								className="space-y-3"
							>
								{userSyncListSurface.showRefreshing ? (
									<ListRefreshingNotice label="用户同步记录更新中..." />
								) : null}
								{listError && userSyncRuns.length > 0 ? (
									<ListInlineError
										title="用户同步刷新失败"
										summary={listError}
										actionLabel="重试"
										onAction={() =>
											void Promise.all([
												loadUserSyncRuns({ background: true }),
												loadSyncRuntimeConfig({ background: true }),
											])
										}
									/>
								) : null}
								{userSyncListSurface.state === "blocking-error" ? (
									<ListBlockingErrorState
										title="用户同步加载失败"
										summary={listError ?? "当前无法读取用户同步记录。"}
										actionLabel="重试"
										onAction={() =>
											void Promise.all([
												loadUserSyncRuns(),
												loadSyncRuntimeConfig(),
											])
										}
									/>
								) : userSyncListSurface.state === "initial-loading" ? (
									<CardListSkeleton count={3} />
								) : userSyncListSurface.state === "empty" ? (
									<ListEmptyState
										title="暂无用户同步记录"
										description="当前筛选条件下没有星标增量或全量对账任务。"
									/>
								) : (
									<div className="space-y-2">
										{userSyncRuns.map((task) => {
											const busy = taskActionBusyId === task.id;
											const displayStatus = realtimeTaskDisplayStatus(task);
											const tone = taskStatusTone(displayStatus);
											return (
												<div
													key={task.id}
													className="bg-card/70 flex flex-col gap-3 rounded-lg border p-3 transition-colors duration-200 hover:bg-card/90 lg:flex-row lg:items-center lg:justify-between"
												>
													<div className="min-w-0">
														<div className="flex flex-wrap items-center gap-2">
															<p className="font-medium text-sm">
																{taskTypeLabel(task.task_type)}
															</p>
															<StatusBadge
																label={taskStatusLabel(displayStatus)}
																tone={tone}
															/>
															{task.cancel_requested ? (
																<FlagBadge
																	label="已请求取消"
																	className={cancelRequestedBadgeClass}
																/>
															) : null}
														</div>
														<p className="text-muted-foreground mt-1 text-xs">
															类型：
															<span className="font-mono">
																{task.task_type}
															</span>
														</p>
														<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
															ID: {task.id}
														</p>
														<div className="mt-1 flex flex-wrap gap-1.5 text-xs">
															<span className="bg-muted/60 rounded px-2 py-0.5">
																创建 {formatLocalHm(task.created_at)}
															</span>
															<span className="bg-muted/60 rounded px-2 py-0.5">
																开始 {formatLocalHm(task.started_at)}
															</span>
															<span className="bg-muted/60 rounded px-2 py-0.5">
																完成 {formatLocalHm(task.finished_at)}
															</span>
														</div>
														{task.error_message ? (
															<p className="text-destructive mt-1 text-xs font-medium">
																失败原因：{task.error_message}
															</p>
														) : null}
													</div>
													<div className="flex flex-wrap gap-2">
														<Button
															variant="outline"
															disabled={userSyncRunActionsDisabled}
															onClick={() => void onOpenTaskDetail(task.id)}
														>
															详情
														</Button>
														<Button
															variant="outline"
															disabled={
																userSyncRunActionsDisabled ||
																busy ||
																task.status === "queued" ||
																task.status === "running"
															}
															onClick={() => void onRetryTask(task.id)}
														>
															重试
														</Button>
														<Button
															variant="destructive"
															disabled={
																userSyncRunActionsDisabled ||
																busy ||
																task.status === "succeeded" ||
																task.status === "failed" ||
																task.status === "canceled"
															}
															onClick={() => void onCancelTask(task.id)}
														>
															取消
														</Button>
													</div>
												</div>
											);
										})}
									</div>
								)}
							</ListSurfaceShell>

							<div className="flex items-center justify-between">
								<p className="text-muted-foreground text-xs">
									第 {userSyncRunPage}/{userSyncRunTotalPages} 页
								</p>
								<div className="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										disabled={
											userSyncRunPage <= 1 || userSyncRunsLoadPhase !== "idle"
										}
										onClick={() =>
											setUserSyncRunPage((prev) => Math.max(1, prev - 1))
										}
									>
										上一页
									</Button>
									<Button
										variant="outline"
										size="sm"
										disabled={
											userSyncRunPage >= userSyncRunTotalPages ||
											userSyncRunsLoadPhase !== "idle"
										}
										onClick={() =>
											setUserSyncRunPage((prev) =>
												Math.min(userSyncRunTotalPages, prev + 1),
											)
										}
									>
										下一页
									</Button>
								</div>
							</div>
						</CardContent>
					</Card>
				</TabsContent>

				<TabsContent value="subscriptions">
					{activeSubscriptionDetailTaskId ? (
						<SubscriptionWorkflowDetailPage
							detail={activeSubscriptionDetail}
							loading={detailLoading}
							taskEvents={taskEvents}
							runtimeConfig={syncRuntimeConfig}
							relatedLlmCalls={taskRelatedLlmCalls}
							relatedLlmCallsLoading={taskRelatedLlmLoading}
							onBack={onBackToSubscriptionRuns}
							onOpenSettings={openSubscriptionSyncSettingsDialog}
							onOpenLlmCallDetail={onOpenLlmCallDetail}
						/>
					) : (
						<Card className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm">
							<CardHeader className="flex flex-row items-start justify-between gap-4 px-0 pb-3 sm:px-6 sm:pb-6">
								<div className="space-y-1.5">
									<CardTitle>订阅同步</CardTitle>
								</div>
								<div className="flex items-center gap-2">
									<Button
										type="button"
										variant="outline"
										size="icon"
										aria-label="打开订阅同步设置"
										onClick={openSubscriptionSyncSettingsDialog}
										disabled={!syncRuntimeConfig || syncRuntimeConfigSaving}
									>
										<Settings2 />
									</Button>
								</div>
							</CardHeader>
							<CardContent className="space-y-4 px-0 pb-0 pt-0 sm:px-6 sm:pb-6">
								<div
									className="grid grid-cols-3 gap-2 md:grid-cols-4 md:gap-3"
									data-testid="subscription-sync-metrics"
								>
									<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
										<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
											<span className="md:hidden">Release 并发</span>
											<span className="hidden md:inline">Release 抓取并发</span>
										</p>
										<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
											{formatCount(
												syncRuntimeConfig?.repo_release_worker_concurrency,
											)}
										</p>
										<p className="mt-1 hidden text-muted-foreground text-xs md:block">
											目标并发，保存后热生效
										</p>
									</div>
									<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
										<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
											<span className="md:hidden">获取间隔</span>
											<span className="hidden md:inline">自动获取间隔</span>
										</p>
										<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
											{formatCount(
												syncRuntimeConfig?.sync_auto_fetch_interval_minutes,
											)}{" "}
											分钟
										</p>
										<p className="mt-1 hidden text-muted-foreground text-xs md:block">
											预算窗口与同步频率统一
										</p>
									</div>
									<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
										<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
											<span className="md:hidden">系统预算</span>
											<span className="hidden md:inline">
												每{" "}
												{formatCount(
													syncRuntimeConfig?.sync_auto_fetch_interval_minutes,
												)}{" "}
												分钟系统预算
											</span>
										</p>
										<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
											{formatCount(
												syncRuntimeConfig?.repo_refresh_system_budget_per_window,
											)}
										</p>
										<p className="mt-1 hidden text-muted-foreground text-xs md:block">
											系统选仓窗口上限
										</p>
									</div>
									<div className="min-w-0 px-1 py-1 md:rounded-lg md:border md:bg-card/70 md:p-3">
										<p className="truncate text-[10px] text-muted-foreground leading-tight md:text-xs">
											最近任务
										</p>
										<p className="mt-0.5 truncate text-base font-semibold md:mt-1 md:text-xl">
											{formatCount(syncRuntimeConfig?.recent_sync_tasks.length)}
										</p>
										<p className="mt-1 hidden text-muted-foreground text-xs md:block">
											最近订阅同步记录
										</p>
									</div>
								</div>

								<ListSurfaceShell
									state={subscriptionListSurface.state}
									refreshing={subscriptionListSurface.showRefreshing}
									className="space-y-3"
								>
									{subscriptionListSurface.showRefreshing ? (
										<ListRefreshingNotice label="订阅同步列表更新中..." />
									) : null}
									{listError && subscriptionRuns.length > 0 ? (
										<ListInlineError
											title="订阅同步刷新失败"
											summary={listError}
											actionLabel="重试"
											onAction={() =>
												void Promise.all([
													loadSubscriptionRuns({ background: true }),
													loadSyncRuntimeConfig({ background: true }),
												])
											}
										/>
									) : null}
									{subscriptionListSurface.state === "blocking-error" ? (
										<ListBlockingErrorState
											title="订阅同步加载失败"
											summary={listError ?? "当前无法读取订阅同步列表。"}
											actionLabel="重试"
											onAction={() =>
												void Promise.all([
													loadSubscriptionRuns(),
													loadSyncRuntimeConfig(),
												])
											}
										/>
									) : subscriptionListSurface.state === "initial-loading" ? (
										<CardListSkeleton count={3} itemClassName="h-48" />
									) : subscriptionListSurface.state === "empty" ? (
										<ListEmptyState
											title="暂无订阅同步运行记录"
											description="调度器还没有产生订阅同步运行。"
										/>
									) : (
										<div
											className="space-y-2"
											data-testid="subscription-run-list"
										>
											{subscriptionRuns.map((run) => {
												const failedTasks = run.tasks.filter(
													(task) =>
														task.status === "failed" ||
														task.status === "canceled" ||
														task.status === "cancelled",
												).length;
												const failureSummary = [
													run.releases.failed_repositories > 0
														? `Release 仓库失败 ${formatCount(run.releases.failed_repositories)}`
														: null,
													run.releases.degraded_tasks > 0
														? `降级任务 ${formatCount(run.releases.degraded_tasks)}`
														: null,
													run.notifications.failed > 0
														? `通知任务失败 ${formatCount(run.notifications.failed)}`
														: null,
												]
													.filter((part): part is string => Boolean(part))
													.join(" · ");
												return (
													<div
														key={run.tasks[0]?.id ?? run.schedule_key}
														className="overflow-hidden rounded-lg border bg-card/70"
														data-testid="subscription-run-card"
														data-schedule-key={run.schedule_key}
													>
														<div className="flex flex-wrap items-start justify-between gap-2 border-b px-3 py-2.5">
															<div className="flex min-w-0 flex-wrap items-center gap-2">
																<p className="font-medium text-sm">订阅同步</p>
																<StatusBadge
																	label={subscriptionBusinessStatusLabel(
																		run.status,
																	)}
																	tone={subscriptionBusinessStatusTone(
																		run.status,
																	)}
																/>
																<span className="rounded bg-muted/50 px-1.5 py-0.5 font-mono text-[11px]">
																	创建 {formatLocalHm(run.created_at)}
																</span>
																<span className="rounded bg-muted/50 px-1.5 py-0.5 font-mono text-[11px]">
																	完成 {formatLocalHm(run.finished_at)}
																</span>
															</div>
															<div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
																<span>用户 {formatCount(run.users)}</span>
																<span>
																	任务 {formatCount(run.tasks.length)}
																</span>
															</div>
														</div>
														<div className="grid grid-cols-2 gap-px bg-border/70 sm:grid-cols-4">
															<div className="bg-background/70 px-2 py-1.5">
																<p className="text-[10px] text-muted-foreground">
																	Release 仓库
																</p>
																<p className="font-mono text-sm font-semibold">
																	{formatCount(run.releases.repositories)}
																</p>
															</div>
															<div className="bg-background/70 px-2 py-1.5">
																<p className="text-[10px] text-muted-foreground">
																	Release 拉取
																</p>
																<p className="font-mono text-sm font-semibold">
																	{formatCount(run.releases.releases)}
																</p>
															</div>
															<div className="bg-background/70 px-2 py-1.5">
																<p className="text-[10px] text-muted-foreground">
																	通知
																</p>
																<p className="font-mono text-sm font-semibold">
																	{formatCount(run.notifications.notifications)}
																</p>
															</div>
															<div className="bg-background/70 px-2 py-1.5">
																<p className="text-[10px] text-muted-foreground">
																	失败任务
																</p>
																<p className="font-mono text-sm font-semibold">
																	{formatCount(failedTasks)}
																</p>
															</div>
														</div>
														{failureSummary ? (
															<p className="border-t px-3 py-1.5 text-[11px] text-amber-700 dark:text-amber-200">
																{failureSummary}
															</p>
														) : null}
														<div className="divide-y border-t">
															{run.tasks
																.slice(0, SUBSCRIPTION_RUN_TASK_PREVIEW_LIMIT)
																.map((task) => (
																	<div
																		key={task.id}
																		className="flex flex-wrap items-center justify-between gap-2 px-3 py-2"
																		data-testid="subscription-run-task"
																		data-task-id={task.id}
																	>
																		<div className="min-w-0">
																			<div className="flex flex-wrap items-center gap-2">
																				<p className="text-sm font-medium">
																					{taskTypeLabel(task.task_type)}
																				</p>
																				<span className="rounded bg-muted/50 px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground">
																					#{task.user_id ?? "-"}
																				</span>
																				<StatusBadge
																					label={taskStatusLabel(task.status)}
																					tone={taskStatusTone(task.status)}
																				/>
																			</div>
																			{subscriptionRunTaskSummary(task) ? (
																				<p className="mt-1 text-[11px] text-muted-foreground">
																					{subscriptionRunTaskSummary(task)}
																				</p>
																			) : null}
																			{task.error_message ? (
																				<p className="mt-1 line-clamp-2 text-[11px] text-destructive">
																					{task.error_message}
																				</p>
																			) : null}
																		</div>
																		<Button asChild variant="outline" size="sm">
																			{task.task_type ===
																			"sync.subscriptions" ? (
																				<a
																					href={`/admin/jobs/subscriptions/${task.id}`}
																					aria-label={`查看任务详情 ${task.id}`}
																					onClick={(event) => {
																						if (
																							event.button !== 0 ||
																							event.metaKey ||
																							event.ctrlKey ||
																							event.shiftKey ||
																							event.altKey
																						) {
																							return;
																						}
																						event.preventDefault();
																						onOpenTaskDetail(task.id);
																					}}
																				>
																					详情
																				</a>
																			) : (
																				<a
																					href={`/admin/jobs/tasks/${task.id}?from=subscriptions`}
																					aria-label={`查看任务详情 ${task.id}`}
																					onClick={(event) => {
																						if (
																							event.button !== 0 ||
																							event.metaKey ||
																							event.ctrlKey ||
																							event.shiftKey ||
																							event.altKey
																						) {
																							return;
																						}
																						event.preventDefault();
																						onOpenSubscriptionRunTask(task.id);
																					}}
																				>
																					详情
																				</a>
																			)}
																		</Button>
																	</div>
																))}
															{run.tasks.length >
															SUBSCRIPTION_RUN_TASK_PREVIEW_LIMIT ? (
																<p
																	className="px-3 py-2 text-[11px] text-muted-foreground"
																	data-testid="subscription-run-task-overflow"
																>
																	其余{" "}
																	{formatCount(
																		run.tasks.length -
																			SUBSCRIPTION_RUN_TASK_PREVIEW_LIMIT,
																	)}{" "}
																	个任务请在任务列表中查看
																</p>
															) : null}
														</div>
													</div>
												);
											})}
										</div>
									)}
								</ListSurfaceShell>
								<div className="flex flex-wrap items-center justify-between gap-2 border-t pt-3 text-sm">
									<p className="text-muted-foreground">
										第 {subscriptionRunPage}/{subscriptionRunTotalPages} 页
									</p>
									<div className="flex gap-2">
										<Button
											variant="outline"
											size="sm"
											disabled={
												subscriptionRunPage <= 1 ||
												subscriptionRunsLoadPhase !== "idle"
											}
											onClick={() =>
												setSubscriptionRunPage((prev) => Math.max(1, prev - 1))
											}
										>
											上一页
										</Button>
										<Button
											variant="outline"
											size="sm"
											disabled={
												subscriptionRunPage >= subscriptionRunTotalPages ||
												subscriptionRunsLoadPhase !== "idle"
											}
											onClick={() =>
												setSubscriptionRunPage((prev) =>
													Math.min(subscriptionRunTotalPages, prev + 1),
												)
											}
										>
											下一页
										</Button>
									</div>
								</div>
							</CardContent>
						</Card>
					)}
				</TabsContent>

				<TabsContent value="llm">
					<Card>
						<CardHeader className="flex flex-row items-start justify-between gap-4">
							<div className="space-y-1.5">
								<CardTitle>LLM 调度</CardTitle>
							</div>
							<div className="flex items-center gap-2">
								<fieldset
									className="bg-muted/80 flex h-9 items-center rounded-md border p-0.5 shadow-sm"
									aria-label="LLM 概览视图"
								>
									<Button
										type="button"
										variant="ghost"
										size="icon"
										className={`size-7 border transition-colors ${llmOverviewView === "activity" ? "border-primary bg-primary text-primary-foreground shadow-sm hover:bg-primary/90 hover:text-primary-foreground" : "border-transparent text-muted-foreground hover:bg-background hover:text-foreground"}`}
										aria-label="显示模型活动图"
										aria-pressed={llmOverviewView === "activity"}
										title="活动图"
										onClick={() => setLlmOverviewView("activity")}
									>
										<ChartNoAxesColumnIncreasing />
									</Button>
									<Button
										type="button"
										variant="ghost"
										size="icon"
										className={`size-7 border transition-colors ${llmOverviewView === "cards" ? "border-primary bg-primary text-primary-foreground shadow-sm hover:bg-primary/90 hover:text-primary-foreground" : "border-transparent text-muted-foreground hover:bg-background hover:text-foreground"}`}
										aria-label="显示模型状态卡片"
										aria-pressed={llmOverviewView === "cards"}
										title="模型卡片"
										onClick={() => setLlmOverviewView("cards")}
									>
										<LayoutGrid />
									</Button>
								</fieldset>
								<Button
									type="button"
									variant="outline"
									size="icon"
									aria-label="配置 LLM 运行参数"
									onClick={openLlmSettingsDialog}
									disabled={!llmStatus || llmSettingsSaving}
								>
									<Settings2 />
								</Button>
							</div>
						</CardHeader>
						<CardContent className="space-y-4">
							{llmOverviewView === "activity" ? (
								<LlmActivityGrid
									data={llmActivity}
									loading={llmActivityLoading}
									refreshing={llmActivityRefreshing}
									error={llmActivityError}
									onRetry={() => void loadLlmActivity()}
									onOpenCalls={openLlmCallInvestigation}
								/>
							) : llmStatus?.model_statuses?.length ? (
								<div className="grid gap-2 lg:grid-cols-2">
									{llmStatus.model_statuses.map((modelStatus) => (
										<LlmCallContextMenu
											key={modelStatus.model}
											target={{ model: modelStatus.model }}
											onOpen={openLlmCallInvestigation}
										>
											<div className="rounded-lg border bg-card/70 p-3">
												<div className="flex items-center justify-between gap-3">
													<div className="min-w-0">
														<p className="truncate font-mono text-sm">
															{modelStatus.priority}. {modelStatus.model}
														</p>
														<p className="text-muted-foreground mt-1 text-xs">
															{modelStatus.status === "cooldown"
																? `冷却至 ${formatLocalDateTime(modelStatus.cooldown_until)}`
																: modelStatus.status === "parked"
																	? `凭据被拒绝，已从路由摘除${
																			modelStatus.cooldown_until
																				? `（${formatLocalDateTime(modelStatus.cooldown_until)} 后重试）`
																				: ""
																		}`
																	: "可用"}
														</p>
													</div>
													<div className="flex shrink-0 items-center gap-1">
														<Badge
															variant={
																modelStatus.status === "cooldown" ||
																modelStatus.status === "parked"
																	? "secondary"
																	: "outline"
															}
														>
															{modelStatus.status === "cooldown"
																? "冷却中"
																: modelStatus.status === "parked"
																	? "已摘除"
																	: "就绪"}
														</Badge>
														<LlmCallActionsMenu
															target={{ model: modelStatus.model }}
															onOpen={openLlmCallInvestigation}
															label={`${modelStatus.model} 的调用操作`}
														/>
													</div>
												</div>
												<p className="text-muted-foreground mt-2 text-xs">
													连续最终失败{" "}
													{formatCount(modelStatus.consecutive_final_failures)}{" "}
													次
												</p>
												<p className="text-muted-foreground mt-1 text-xs">
													10 分钟相关失败{" "}
													{formatCount(modelStatus.relevant_failure_count)} 次
												</p>
												<p className="text-muted-foreground mt-1 text-xs">
													输入上限{" "}
													{formatCount(modelStatus.effective_input_limit)}{" "}
													tokens（
													{formatModelInputLimitSource(
														modelStatus.effective_input_limit_source,
													)}
													）
												</p>
											</div>
										</LlmCallContextMenu>
									))}
								</div>
							) : null}

							<div className="max-w-sm">
								<div className="bg-card/70 rounded-lg border p-3">
									<p className="text-muted-foreground text-xs">
										近24h 调用 / 失败
									</p>
									<p className="mt-1 text-sm font-semibold">
										{formatCount(llmStatus?.calls_24h)} /{" "}
										{formatCount(llmStatus?.failed_24h)}
									</p>
									<p className="text-muted-foreground mt-1 text-xs">
										平均等待{" "}
										{formatDurationMs(llmStatus?.avg_wait_ms_24h ?? null)}
									</p>
									<p className="text-muted-foreground mt-1 text-xs">
										并发上限 {formatCount(llmStatus?.max_concurrency)} · 可用{" "}
										{formatCount(llmStatus?.available_slots)} · 输入{" "}
										{formatCount(llmStatus?.effective_model_input_limit)} tokens
									</p>
									<p className="text-muted-foreground mt-1 text-xs">
										当前优先模型：
										<span className="ml-1 font-mono">
											{llmStatus?.selected_model_for_new_calls ?? "-"}
										</span>
									</p>
									<p className="text-muted-foreground mt-1 text-xs">
										自动恢复：
										<span className="ml-1 font-medium">
											{llmStatus?.llm_recovery_enabled ? "已启用" : "已关闭"}
										</span>{" "}
										· 灰度{" "}
										{formatCount(llmStatus?.llm_recovery_rollout_percent)}%
									</p>
								</div>
							</div>

							<LlmCallFilters
								status={llmStatusFilter}
								onStatusChange={(nextValue) => {
									setLlmStatusFilter(nextValue);
									updateLlmCallRouteFilters(
										{ status: nextValue },
										{ replace: true },
									);
								}}
								model={llmModelFilter}
								onModelChange={(nextValue) => {
									setLlmModelFilter(nextValue);
									updateLlmCallRouteFilters(
										{ model: nextValue.trim() },
										{ replace: true },
									);
								}}
								source={llmSourceFilter}
								onSourceChange={(nextValue) => {
									setLlmSourceFilter(nextValue);
									updateLlmCallRouteFilters(
										{ source: nextValue.trim() },
										{ replace: true },
									);
								}}
								requestedBy={llmRequestedByFilter}
								onRequestedByChange={(nextValue) => {
									setLlmRequestedByFilter(nextValue);
									updateLlmCallRouteFilters(
										{ requestedBy: nextValue.trim() },
										{ replace: true },
									);
								}}
								started={{
									from: llmStartedFromFilter,
									to: llmStartedToFilter,
								}}
								onStartedChange={(nextValue) => {
									setLlmStartedFromFilter(nextValue.from);
									setLlmStartedToFilter(nextValue.to);
									updateLlmCallRouteFilters(
										{
											startedFrom: localInputToUtc(nextValue.from),
											startedTo: localInputToUtc(nextValue.to),
										},
										{ replace: true },
									);
								}}
								finished={{
									from: llmFinishedFromFilter,
									to: llmFinishedBeforeFilter,
								}}
								onFinishedChange={(nextValue) => {
									setLlmFinishedFromFilter(nextValue.from);
									setLlmFinishedBeforeFilter(nextValue.to);
									updateLlmCallRouteFilters(
										{
											finishedFrom: localInputToUtc(nextValue.from),
											finishedBefore: localInputToUtc(nextValue.to),
										},
										{ replace: true },
									);
								}}
								hasFilters={hasLlmCallFilters}
								onClear={() => {
									setLlmStatusFilter("all");
									setLlmModelFilter("");
									setLlmSourceFilter("");
									setLlmRequestedByFilter("");
									setLlmStartedFromFilter("");
									setLlmStartedToFilter("");
									setLlmFinishedFromFilter("");
									setLlmFinishedBeforeFilter("");
									updateLlmCallRouteFilters(
										{
											status: "all",
											model: "",
											source: "",
											requestedBy: "",
											startedFrom: "",
											startedTo: "",
											finishedFrom: "",
											finishedBefore: "",
										},
										{ replace: true },
									);
								}}
							/>

							<section
								ref={llmCallResultsRef}
								tabIndex={-1}
								aria-label="LLM 调用记录结果"
								className="space-y-3 scroll-mt-4 outline-none"
							>
								<p className="text-muted-foreground text-xs">
									共 {formatCount(llmCallTotal)} 条调用
								</p>

								<ListSurfaceShell
									state={llmListSurface.state}
									refreshing={llmListSurface.showRefreshing}
									className="space-y-3"
								>
									{llmListSurface.showRefreshing ? (
										<ListRefreshingNotice label="LLM 调度更新中..." />
									) : null}
									{listError && llmCalls.length > 0 ? (
										<ListInlineError
											title="LLM 调用刷新失败"
											summary={listError}
											actionLabel="重试"
											onAction={() =>
												void Promise.all([
													loadLlmSchedulerStatus({ background: true }),
													loadLlmCalls({ background: true }),
												])
											}
										/>
									) : null}
									{llmListSurface.state === "blocking-error" ? (
										<ListBlockingErrorState
											title="LLM 调用加载失败"
											summary={listError ?? "当前无法读取 LLM 调用记录。"}
											actionLabel="重试"
											onAction={() =>
												void Promise.all([
													loadLlmSchedulerStatus(),
													loadLlmCalls(),
												])
											}
										/>
									) : llmListSurface.state === "initial-loading" ? (
										<CardListSkeleton count={4} />
									) : llmListSurface.state === "empty" ? (
										<ListEmptyState
											title="暂无调用记录"
											description="当前筛选条件下没有匹配的 LLM 调用。"
										/>
									) : (
										<div className="space-y-2">
											{llmCalls.map((call) => {
												const tone = taskStatusTone(call.status);
												return (
													<div
														key={call.id}
														className="bg-card/70 flex flex-col gap-3 rounded-lg border p-3 transition-colors duration-200 hover:bg-card/90 lg:flex-row lg:items-center lg:justify-between"
													>
														<div className="min-w-0">
															<div className="flex flex-wrap items-center gap-2">
																<p className="font-medium text-sm">
																	{call.source}
																</p>
																<StatusBadge
																	label={taskStatusLabel(call.status)}
																	tone={tone}
																/>
															</div>
															<p className="text-muted-foreground mt-1 text-xs">
																模型：
																<span className="font-mono">{call.model}</span>
																{call.final_model &&
																call.final_model !== call.model ? (
																	<span className="ml-2">
																		→ 最终 {call.final_model}
																	</span>
																) : null}
															</p>
															<p className="text-muted-foreground mt-1 text-xs">
																用户：{call.requested_by ?? "-"} · 尝试次数：
																{formatCount(call.attempt_count)}
															</p>
															<p className="text-muted-foreground mt-1 text-xs">
																等待 {formatDurationMs(call.scheduler_wait_ms)}{" "}
																· 首字{" "}
																{formatDurationMs(call.first_token_wait_ms)} ·
																耗时 {formatDurationMs(call.duration_ms)}
															</p>
															<p className="text-muted-foreground mt-1 text-xs">
																Token 输入/输出/缓存：
																{formatCount(call.input_tokens)} /{" "}
																{formatCount(call.output_tokens)} /{" "}
																{formatCount(call.cached_input_tokens)}
															</p>
															<p className="text-muted-foreground mt-1 text-xs">
																完成：{formatLocalDateTime(call.finished_at)}
															</p>
															{call.status === "failed" ? (
																<>
																	<p className="text-destructive mt-1 text-xs">
																		失败分类：
																		{llmFailureClassLabel(call.failure_class)}
																	</p>
																	<p className="text-muted-foreground mt-1 text-xs">
																		回退 {formatCount(call.fallback_count)} 次 ·
																		恢复{" "}
																		{formatCount(call.recovery_attempt_count)}{" "}
																		次 · 下次恢复{" "}
																		{formatLocalDateTime(
																			call.retry_scheduled_at,
																		)}
																	</p>
																</>
															) : null}
															<p className="text-muted-foreground mt-1 truncate font-mono text-[11px]">
																ID: {call.id}
															</p>
														</div>
														<div className="flex flex-wrap gap-2">
															<Button
																variant="outline"
																disabled={llmCallActionsDisabled}
																onClick={() =>
																	void onOpenLlmCallDetail(call.id)
																}
															>
																详情
															</Button>
														</div>
													</div>
												);
											})}
										</div>
									)}
								</ListSurfaceShell>

								<div className="flex items-center justify-between">
									<p className="text-muted-foreground text-xs">
										第 {llmCallPage}/{llmCallTotalPages} 页
									</p>
									<div className="flex gap-2">
										<Button
											variant="outline"
											size="sm"
											disabled={
												llmCallPage <= 1 || llmCallsLoadPhase !== "idle"
											}
											onClick={() =>
												setLlmCallPage((prev) => Math.max(1, prev - 1))
											}
										>
											上一页
										</Button>
										<Button
											variant="outline"
											size="sm"
											disabled={
												llmCallPage >= llmCallTotalPages ||
												llmCallsLoadPhase !== "idle"
											}
											onClick={() =>
												setLlmCallPage((prev) =>
													Math.min(llmCallTotalPages, prev + 1),
												)
											}
										>
											下一页
										</Button>
									</div>
								</div>
							</section>
						</CardContent>
					</Card>
				</TabsContent>

				<TabsContent value="translations" className="space-y-4">
					<TranslationSchedulerSection
						viewTab={translationView}
						onViewTabChange={(nextValue) =>
							navigateAdminJobsRoute({
								primaryTab: "translations",
								translationView: nextValue,
								taskDrawerRoute: null,
								drawerFromTab: null,
							})
						}
						refreshNonce={refreshNonce}
						onOpenLlmCallDetail={(callId) => void onOpenLlmCallDetail(callId)}
					/>
				</TabsContent>

				<TabsContent value="ai_records" className="space-y-4">
					<AiOperationsRecordsSection
						detailRoute={aiRecordDetailRoute}
						filters={aiRecordFilters}
						onFiltersChange={(nextFilters) =>
							navigateAdminJobsRoute({
								primaryTab: "ai_records",
								translationView,
								taskDrawerRoute: null,
								drawerFromTab: null,
								subscriptionDetailTaskId: null,
								aiRecordFilters: nextFilters,
								aiRecordDetailRoute: null,
							})
						}
						onOpenRecord={(kind, id) =>
							navigateAdminJobsRoute(
								{
									primaryTab: "ai_records",
									translationView,
									taskDrawerRoute: null,
									drawerFromTab: null,
									subscriptionDetailTaskId: null,
									aiRecordFilters,
									aiRecordDetailRoute: {
										kind,
										id,
										attemptId: null,
										llmCallId: null,
									},
								},
								{ resetScroll: false },
							)
						}
						onOpenAttempt={(attemptId) => {
							if (!aiRecordDetailRoute) return;
							navigateAdminJobsRoute(
								{
									primaryTab: "ai_records",
									translationView,
									taskDrawerRoute: null,
									drawerFromTab: null,
									subscriptionDetailTaskId: null,
									aiRecordFilters,
									aiRecordDetailRoute: {
										...aiRecordDetailRoute,
										attemptId: attemptId || null,
										llmCallId: null,
									},
								},
								{ resetScroll: false },
							);
						}}
						onOpenLlm={(llmCallId) => {
							if (!aiRecordDetailRoute) return;
							navigateAdminJobsRoute(
								{
									primaryTab: "ai_records",
									translationView,
									taskDrawerRoute: null,
									drawerFromTab: null,
									subscriptionDetailTaskId: null,
									aiRecordFilters,
									aiRecordDetailRoute: {
										...aiRecordDetailRoute,
										llmCallId,
									},
								},
								{ resetScroll: false },
							);
						}}
						onCloseRecord={() =>
							navigateAdminJobsRoute(
								{
									primaryTab: "ai_records",
									translationView,
									taskDrawerRoute: null,
									drawerFromTab: null,
									subscriptionDetailTaskId: null,
									aiRecordFilters,
									aiRecordDetailRoute: null,
								},
								{ resetScroll: false },
							)
						}
					/>
				</TabsContent>
			</Tabs>

			<Dialog
				open={taskIntervalSettingsDialogOpen}
				onOpenChange={(open) => {
					setTaskIntervalSettingsDialogOpen(open);
					if (!open) {
						setSyncRuntimeConfigError(null);
						setWebhookPushAuditIntervalError(null);
					}
				}}
			>
				<DialogContent
					className="sm:max-w-2xl"
					onOpenAutoFocus={(event) => {
						event.preventDefault();
						window.requestAnimationFrame(() => {
							document
								.getElementById("retry-recent-failures-interval")
								?.focus();
						});
					}}
				>
					<DialogHeader>
						<div className="flex items-center gap-2">
							<DialogTitle>任务间隔设置</DialogTitle>
						</div>
						<DialogDescription>
							只调整失败数据重试、日报和 Webhook
							计划任务；订阅同步间隔请在订阅同步设置中修改。
						</DialogDescription>
					</DialogHeader>

					<div className="space-y-3">
						<div className="space-y-3 rounded-lg border bg-card/70 px-3 py-4">
							<div className="flex items-center justify-between gap-3">
								<div className="flex items-center gap-2">
									<Label htmlFor="daily-brief-schedule-local-time">
										日报自动出报时间
									</Label>
									<Badge variant="outline">brief.daily_slot</Badge>
								</div>
								<span className="rounded-md border bg-background px-2.5 py-1 font-mono text-sm font-semibold">
									{dailyBriefScheduleLocalTimeInput}
								</span>
							</div>
							<Select
								value={dailyBriefScheduleLocalTimeInput}
								onValueChange={setDailyBriefScheduleLocalTimeInput}
							>
								<SelectTrigger
									id="daily-brief-schedule-local-time"
									aria-label="日报自动出报时间"
								>
									<SelectValue placeholder="选择自动出报时间" />
								</SelectTrigger>
								<SelectContent>
									{DAILY_BRIEF_SCHEDULE_OPTIONS.map((value) => (
										<SelectItem key={value} value={value}>
											{value}
										</SelectItem>
									))}
								</SelectContent>
							</Select>
							<p className="text-muted-foreground text-xs">
								统一控制所有用户在各自本地时间几点自动生成“昨天”日报；内容窗口仍固定按本地自然日
								`00:00 → 次日 00:00` 计算。
							</p>
						</div>
						<div className="space-y-3 rounded-lg border bg-card/70 px-3 py-4">
							<div className="flex items-center justify-between gap-3">
								<div className="flex items-center gap-2">
									<Label htmlFor="webhook-push-audit-interval">
										Webhook 定时巡查周期
									</Label>
									<Badge variant="outline">webhook_push_audit</Badge>
								</div>
								<span className="rounded-md border bg-background px-2.5 py-1 font-mono text-sm font-semibold">
									{webhookPushAuditIntervalDisplayValue} 天
								</span>
							</div>
							<Input
								id="webhook-push-audit-interval"
								type="number"
								min={1}
								max={30}
								value={webhookPushAuditIntervalInput}
								onChange={(event) => {
									setWebhookPushAuditIntervalInput(event.target.value);
									setWebhookPushAuditIntervalError(null);
								}}
								aria-invalid={webhookPushAuditIntervalError !== null}
								aria-describedby="webhook-push-audit-interval-error"
							/>
							{webhookPushAuditIntervalError ? (
								<p
									id="webhook-push-audit-interval-error"
									className="text-destructive text-xs"
									role="alert"
								>
									{webhookPushAuditIntervalError}
								</p>
							) : null}
							<p className="text-muted-foreground text-xs">
								每 1–30 天自动发现新增个人仓库并补齐缺失
								hook；权限暂停仓库会跳过。
							</p>
						</div>
						<div className="space-y-3 rounded-lg border bg-card/70 px-3 py-4">
							<div className="flex items-center justify-between gap-3">
								<div className="flex items-center gap-2">
									<Label>订阅同步间隔</Label>
									<Badge variant="outline">sync.subscriptions</Badge>
								</div>
								<span className="rounded-md border bg-background px-2.5 py-1 font-mono text-sm font-semibold">
									{syncRuntimeConfig?.sync_auto_fetch_interval_minutes ?? 60}{" "}
									分钟
								</span>
							</div>
							<p className="text-muted-foreground text-xs">
								{syncRuntimeConfig?.sync_auto_fetch_effective_at
									? `已保存的变更将在 ${formatLocalDateTime(syncRuntimeConfig.sync_auto_fetch_effective_at)} 生效。`
									: "当前配置已生效，下一轮按对齐边界触发。"}
							</p>
							<Button
								type="button"
								variant="link"
								size="sm"
								className="h-auto px-0"
								onClick={() => {
									setTaskIntervalSettingsDialogOpen(false);
									openSubscriptionSyncSettingsDialog();
								}}
							>
								打开订阅同步设置
							</Button>
						</div>
						<div className="space-y-3 rounded-lg border bg-card/70 px-3 py-4">
							<div className="flex items-center justify-between gap-3">
								<div className="flex items-center gap-2">
									<Label htmlFor="retry-recent-failures-interval">
										失败数据重试间隔
									</Label>
									<Badge variant="outline">retry.recent_failures</Badge>
								</div>
								<span className="rounded-md border bg-background px-2.5 py-1 font-mono text-sm font-semibold">
									{retryRecentFailuresIntervalInput} 分钟
								</span>
							</div>
							<input
								id="retry-recent-failures-interval"
								type="range"
								min={0}
								max={100}
								step={1}
								value={syncIntervalToSliderPosition(
									retryRecentFailuresIntervalInput,
								)}
								onChange={(event) =>
									setRetryRecentFailuresIntervalInput(
										syncSliderPositionToInterval(Number(event.target.value)),
									)
								}
								aria-label="失败数据重试间隔（分钟）"
								aria-valuemin={SYNC_AUTO_FETCH_INTERVAL_MIN}
								aria-valuemax={SYNC_AUTO_FETCH_INTERVAL_MAX}
								aria-valuenow={retryRecentFailuresIntervalInput}
								aria-valuetext={`${retryRecentFailuresIntervalInput} 分钟`}
								className="h-2 w-full cursor-pointer accent-primary"
							/>
							<div className="relative h-11 text-[11px] text-muted-foreground">
								{SYNC_AUTO_FETCH_INTERVAL_MARKS.map((mark) => (
									<button
										key={mark}
										type="button"
										className="-translate-x-1/2 absolute top-0 flex min-h-11 min-w-11 flex-col items-center gap-1 rounded-md px-1 transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
										style={{ left: syncIntervalMarkPosition(mark) }}
										onClick={() => setRetryRecentFailuresIntervalInput(mark)}
									>
										<span className="mt-1 h-1.5 w-px bg-border" />
										<span>{mark}</span>
									</button>
								))}
							</div>
							<p className="text-muted-foreground text-xs">
								按日报、润色、翻译顺序重试最近 24
								小时失败数据；上一轮未完成时下一轮自动跳过。
							</p>
						</div>
						{syncRuntimeConfigError ? (
							<p className="text-destructive text-sm">
								{syncRuntimeConfigError}
							</p>
						) : null}
					</div>

					<DialogFooter>
						<Button
							type="button"
							variant="outline"
							onClick={() => setTaskIntervalSettingsDialogOpen(false)}
							disabled={syncRuntimeConfigSaving}
						>
							取消
						</Button>
						<Button
							type="button"
							onClick={() => void saveTaskIntervalSettings()}
							disabled={syncRuntimeConfigSaving}
						>
							{syncRuntimeConfigSaving ? "保存中…" : "保存设置"}
						</Button>
					</DialogFooter>
				</DialogContent>
			</Dialog>

			<Dialog
				open={subscriptionSyncSettingsDialogOpen}
				onOpenChange={(open) => {
					setSubscriptionSyncSettingsDialogOpen(open);
					if (!open) {
						setSyncRuntimeConfigError(null);
						setRepoReleaseWorkerConcurrencyError(null);
						setRepoRefreshSystemBudgetError(null);
						setStarSyncDeltaIntervalError(null);
						setStarSyncFullSweepIntervalError(null);
					}
				}}
			>
				<DialogContent
					className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-3xl"
					onOpenAutoFocus={(event) => {
						event.preventDefault();
						window.requestAnimationFrame(() => {
							document.getElementById("sync-auto-fetch-interval")?.focus();
						});
					}}
				>
					<DialogHeader>
						<div className="flex items-center gap-1">
							<DialogTitle>订阅同步设置</DialogTitle>
							<Tooltip
								open={syncSettingsHelpTooltip === "dialog" ? true : undefined}
							>
								<TooltipTrigger asChild>
									<Button
										type="button"
										variant="ghost"
										size="icon"
										className={SYNC_SETTINGS_HELP_BUTTON_CLASS}
									>
										<CircleHelp className="size-4" />
										<span className="sr-only">订阅同步配置说明</span>
									</Button>
								</TooltipTrigger>
								<TooltipContent
									align="start"
									className="max-w-72"
									side="bottom"
									sideOffset={4}
								>
									这里统一调整订阅同步的 Release 抓取并发、仓库刷新系统预算，
									并保留最近三次链路记录。
								</TooltipContent>
							</Tooltip>
						</div>
						<DialogDescription className="sr-only">
							订阅同步间隔、Release
							抓取并发、系统刷新预算和新鲜度在此统一配置；间隔从下一个 UTC
							对齐边界生效，活动治理周期保持启动时参数。
						</DialogDescription>
					</DialogHeader>

					<div className="grid gap-6 lg:grid-cols-[minmax(0,0.9fr)_minmax(0,1.1fr)]">
						<div className="space-y-5 lg:border-r lg:border-border/70 lg:pr-6">
							<div className="space-y-2">
								<div className="flex items-center gap-1">
									<Label>Dashboard 手动刷新新鲜度</Label>
									<Tooltip
										open={
											syncSettingsHelpTooltip === "freshness" ? true : undefined
										}
									>
										<TooltipTrigger asChild>
											<Button
												type="button"
												variant="ghost"
												size="icon"
												className={SYNC_SETTINGS_HELP_BUTTON_CLASS}
											>
												<CircleHelp className="size-3.5" />
												<span className="sr-only">
													Dashboard 手动刷新新鲜度策略说明
												</span>
											</Button>
										</TooltipTrigger>
										<TooltipContent
											align="start"
											className="w-72 max-w-[calc(100vw-2rem)] whitespace-normal break-words text-left leading-relaxed"
											side="bottom"
											sideOffset={4}
										>
											<div className="space-y-2">
												<p>
													仅作用于 Dashboard 全量同步，单仓窗口始终限制在 1–30
													分钟。
												</p>
												<ul className="space-y-1">
													<li>
														<span className="font-medium">最新：</span>
														优先获取更新鲜的数据。
													</li>
													<li>
														<span className="font-medium">平衡：</span>
														默认策略，在新鲜度与同步压力之间折中。
													</li>
													<li>
														<span className="font-medium">容量：</span>
														优先降低抓取压力，复用窗口相对更长。
													</li>
												</ul>
												<p>压力只会延长复用窗口，不会跳过有效关注仓库。</p>
											</div>
										</TooltipContent>
									</Tooltip>
								</div>
								<div
									role="radiogroup"
									aria-label="Dashboard 手动刷新新鲜度策略"
									className="grid grid-cols-3 gap-1 rounded-lg border bg-muted/30 p-1"
								>
									{(
										[
											["latest", "最新"],
											["balanced", "平衡"],
											["capacity", "容量"],
										] as const
									).map(([value, label]) => (
										<button
											key={value}
											type="button"
											aria-pressed={
												dashboardReleaseFreshnessProfileInput === value
											}
											className={`min-h-9 rounded-md px-2 text-xs font-medium transition-colors ${
												dashboardReleaseFreshnessProfileInput === value
													? "bg-background text-foreground shadow-sm"
													: "text-muted-foreground hover:text-foreground"
											}`}
											onClick={() =>
												setDashboardReleaseFreshnessProfileInput(value)
											}
										>
											{label}
										</button>
									))}
								</div>
								<p className="text-muted-foreground text-xs">
									仅作用于 Dashboard 全量同步，单仓窗口始终限制在 1–30 分钟。
								</p>
							</div>
							<div className="space-y-3 border-t border-border/70 pt-4">
								<div className="flex items-center justify-between gap-3">
									<Label htmlFor="sync-auto-fetch-interval">订阅同步间隔</Label>
									<span className="rounded-full border border-border/70 bg-background px-3 py-1 font-mono text-sm font-semibold">
										{syncAutoFetchIntervalInput} 分钟
									</span>
								</div>
								<input
									id="sync-auto-fetch-interval"
									type="range"
									min={0}
									max={100}
									step={1}
									value={syncIntervalToSliderPosition(
										syncAutoFetchIntervalInput,
									)}
									onChange={(event) =>
										setSyncAutoFetchIntervalInput(
											syncSliderPositionToInterval(Number(event.target.value)),
										)
									}
									aria-label="订阅同步间隔（分钟）"
									aria-valuemin={SYNC_AUTO_FETCH_INTERVAL_MIN}
									aria-valuemax={SYNC_AUTO_FETCH_INTERVAL_MAX}
									aria-valuenow={syncAutoFetchIntervalInput}
									aria-valuetext={`${syncAutoFetchIntervalInput} 分钟`}
									className="h-2 w-full cursor-pointer accent-primary"
								/>
								<div className="relative h-11 text-[11px] text-muted-foreground">
									{SYNC_AUTO_FETCH_INTERVAL_MARKS.map((mark) => (
										<button
											key={mark}
											type="button"
											className="-translate-x-1/2 absolute top-0 flex min-h-11 min-w-11 flex-col items-center gap-1 rounded-md px-1 transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
											style={{ left: syncIntervalMarkPosition(mark) }}
											onClick={() => setSyncAutoFetchIntervalInput(mark)}
											aria-label={`将订阅同步间隔设为 ${mark} 分钟`}
										>
											<span className="mt-1 h-1.5 w-px bg-border" />
											<span>{mark}</span>
										</button>
									))}
								</div>
								<p className="text-muted-foreground text-xs">
									同步间隔同时定义 Release
									治理窗口；保存后将在严格大于当前时刻的下一个 UTC
									对齐边界生效。
								</p>
								{syncRuntimeConfig?.sync_auto_fetch_effective_at ? (
									<p className="text-muted-foreground text-xs">
										待生效时间：
										{formatLocalDateTime(
											syncRuntimeConfig.sync_auto_fetch_effective_at,
										)}
									</p>
								) : null}
							</div>
							<div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
								<Label htmlFor="repo-release-worker-concurrency">
									Release 抓取并发
								</Label>
								<div className="flex items-center gap-2">
									<input
										id="repo-release-worker-concurrency-input"
										type="number"
										min={REPO_RELEASE_WORKER_MIN}
										max={REPO_RELEASE_WORKER_MAX}
										value={repoReleaseWorkerConcurrencyInput}
										onChange={(event) => {
											setRepoReleaseWorkerConcurrencyInput(event.target.value);
											setRepoReleaseWorkerConcurrencyError(null);
										}}
										aria-label="Release 抓取并发输入"
										aria-invalid={repoReleaseWorkerConcurrencyError !== null}
										aria-describedby="repo-release-worker-concurrency-error"
										className="h-8 w-20 rounded-md border bg-background px-2 font-mono text-sm"
									/>
									<span className="text-muted-foreground text-xs">路</span>
								</div>
							</div>
							{repoReleaseWorkerConcurrencyError ? (
								<p
									id="repo-release-worker-concurrency-error"
									className="text-destructive text-xs"
									role="alert"
								>
									{repoReleaseWorkerConcurrencyError}
								</p>
							) : null}
							<input
								id="repo-release-worker-concurrency"
								type="range"
								min={REPO_RELEASE_WORKER_MIN}
								max={REPO_RELEASE_WORKER_MAX}
								step={1}
								value={repoReleaseWorkerConcurrencySliderValue}
								onChange={(event) => {
									setRepoReleaseWorkerConcurrencyInput(event.target.value);
									setRepoReleaseWorkerConcurrencyError(null);
								}}
								aria-label="Release 抓取并发"
								aria-valuemin={REPO_RELEASE_WORKER_MIN}
								aria-valuemax={REPO_RELEASE_WORKER_MAX}
								aria-valuenow={repoReleaseWorkerConcurrencySliderValue}
								aria-valuetext={`${repoReleaseWorkerConcurrencySliderValue} 路 Release 抓取并发`}
								className="h-2 w-full cursor-pointer accent-primary"
							/>
							<div className="relative h-11 text-[11px] text-muted-foreground">
								{REPO_RELEASE_WORKER_MARKS.map((mark) => (
									<button
										key={mark}
										type="button"
										aria-label={`将 Release 抓取并发设为 ${mark}`}
										className="-translate-x-1/2 absolute top-0 flex min-h-11 min-w-11 flex-col items-center gap-1 rounded-md px-1 transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
										style={{
											left: `${((mark - REPO_RELEASE_WORKER_MIN) / (REPO_RELEASE_WORKER_MAX - REPO_RELEASE_WORKER_MIN)) * 100}%`,
										}}
										onClick={() => {
											setRepoReleaseWorkerConcurrencyInput(String(mark));
											setRepoReleaseWorkerConcurrencyError(null);
										}}
									>
										<span className="mt-1 h-1.5 w-px bg-border" />
										<span>{mark}</span>
									</button>
								))}
							</div>
							<p className="text-muted-foreground text-xs">
								只影响共享 Release
								队列的抓取吞吐；保存后当前进程会按目标并发收敛。
							</p>
							<div className="space-y-3 border-t border-border/70 pt-4">
								<div className="flex items-start justify-between gap-3">
									<div className="space-y-1">
										<Label htmlFor="repo-refresh-budget-worker-input">
											每 {syncAutoFetchIntervalInput} 分钟系统预算
										</Label>
										<p className="text-muted-foreground text-xs leading-5">
											控制系统每 {syncAutoFetchIntervalInput}{" "}
											分钟可选中的仓库上限，不会改变 Release 抓取并发。
										</p>
									</div>
									<span className="rounded-full border border-border/70 bg-background px-3 py-1 font-mono text-sm font-semibold">
										{repoRefreshSystemBudgetDisplayValue}
									</span>
								</div>
								<Input
									id="repo-refresh-budget-worker-input"
									type="number"
									min={REPO_REFRESH_SYSTEM_BUDGET_MIN}
									max={REPO_REFRESH_SYSTEM_BUDGET_MAX}
									value={repoRefreshSystemBudgetInput}
									onChange={(event) => {
										setRepoRefreshSystemBudgetInput(event.target.value);
										setRepoRefreshSystemBudgetError(null);
									}}
									aria-invalid={repoRefreshSystemBudgetError !== null}
									aria-describedby="repo-refresh-budget-worker-input-error"
									inputMode="numeric"
								/>
								{repoRefreshSystemBudgetError ? (
									<p
										id="repo-refresh-budget-worker-input-error"
										className="text-destructive text-xs"
										role="alert"
									>
										{repoRefreshSystemBudgetError}
									</p>
								) : null}
								<p className="text-muted-foreground text-xs">
									这是唯一预算编辑入口；新预算在下一完整治理周期采用，活动周期继续使用启动时快照。
								</p>
							</div>
							{syncRuntimeConfigError ? (
								<p className="text-destructive text-sm">
									{syncRuntimeConfigError}
								</p>
							) : null}
						</div>

						<div className="space-y-3">
							<div className="flex items-center justify-between gap-3">
								<div className="flex items-center gap-1">
									<p className="text-sm font-medium">最近五次同步用时</p>
									<Tooltip
										open={
											syncSettingsHelpTooltip === "duration" ? true : undefined
										}
									>
										<TooltipTrigger asChild>
											<Button
												type="button"
												variant="ghost"
												size="icon"
												className={SYNC_SETTINGS_HELP_BUTTON_CLASS}
											>
												<CircleHelp className="size-3.5" />
												<span className="sr-only">链路用时说明</span>
											</Button>
										</TooltipTrigger>
										<TooltipContent
											align="center"
											className="max-w-80"
											side="top"
											sideOffset={4}
										>
											用时从定时触发开始，直到 Release
											与通知同步完成；点击记录可打开任务详情。
										</TooltipContent>
									</Tooltip>
								</div>
								<Badge variant="outline">
									sync.releases · sync.notifications
								</Badge>
							</div>
							{syncRuntimeConfigLoading && !syncRuntimeConfig ? (
								<LoadingMessage>正在加载同步记录...</LoadingMessage>
							) : !syncRuntimeConfig ||
								syncRuntimeConfig.recent_sync_tasks.length === 0 ? (
								<p className="rounded-lg border bg-card/70 px-3 py-4 text-sm text-muted-foreground">
									暂无同步记录。
								</p>
							) : (
								<div className="space-y-2">
									{syncRuntimeConfig.recent_sync_tasks.map((task) => (
										<SyncTaskDurationButton
											key={task.id}
											task={task}
											disabled={detailLoading}
											onOpen={onOpenSyncTaskDetailFromSettings}
										/>
									))}
								</div>
							)}
						</div>
					</div>

					<DialogFooter>
						<Button
							type="button"
							variant="outline"
							onClick={() => setSubscriptionSyncSettingsDialogOpen(false)}
							disabled={syncRuntimeConfigSaving}
						>
							取消
						</Button>
						<Button
							type="button"
							onClick={() => void saveSubscriptionSyncSettings()}
							disabled={syncRuntimeConfigSaving}
						>
							{syncRuntimeConfigSaving ? "保存中…" : "保存设置"}
						</Button>
					</DialogFooter>
				</DialogContent>
			</Dialog>

			<Dialog
				open={starSyncSettingsDialogOpen}
				onOpenChange={(open) => {
					setStarSyncSettingsDialogOpen(open);
					if (!open) {
						setSyncRuntimeConfigError(null);
						setStarSyncDeltaIntervalError(null);
						setStarSyncFullSweepIntervalError(null);
					}
				}}
			>
				<DialogContent className="max-w-xl">
					<DialogHeader>
						<DialogTitle>用户同步设置</DialogTitle>
						<DialogDescription>
							星标增量与全量对账是独立的用户同步计划；调整频率不会影响订阅
							同步或 Release 治理窗口。
						</DialogDescription>
					</DialogHeader>

					<div className="space-y-6">
						<div className="space-y-3">
							<div className="flex items-center justify-between gap-3">
								<Label htmlFor="star-sync-delta-interval">星标增量间隔</Label>
								<span className="rounded-full border border-border/70 bg-background px-3 py-1 font-mono text-sm font-semibold">
									{starSyncDeltaIntervalSliderValue} 分钟
								</span>
							</div>
							<input
								id="star-sync-delta-interval"
								type="range"
								min={0}
								max={100}
								step={1}
								value={syncIntervalToSliderPosition(
									starSyncDeltaIntervalSliderValue,
								)}
								onChange={(event) => {
									setStarSyncDeltaIntervalInput(
										String(
											syncSliderPositionToInterval(Number(event.target.value)),
										),
									);
									setStarSyncDeltaIntervalError(null);
								}}
								aria-label="星标增量间隔（分钟）"
								aria-valuemin={SYNC_AUTO_FETCH_INTERVAL_MIN}
								aria-valuemax={SYNC_AUTO_FETCH_INTERVAL_MAX}
								aria-valuenow={starSyncDeltaIntervalSliderValue}
								aria-valuetext={`${starSyncDeltaIntervalSliderValue} 分钟`}
								aria-invalid={starSyncDeltaIntervalError !== null}
								aria-describedby={
									starSyncDeltaIntervalError
										? "star-sync-delta-interval-error"
										: undefined
								}
								className="h-2 w-full cursor-pointer accent-primary"
							/>
							<div className="relative h-11 text-[11px] text-muted-foreground">
								{SYNC_AUTO_FETCH_INTERVAL_MARKS.map((mark) => (
									<button
										key={mark}
										type="button"
										className="-translate-x-1/2 absolute top-0 flex min-h-11 min-w-11 flex-col items-center gap-1 rounded-md px-1 transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
										style={{ left: syncIntervalMarkPosition(mark) }}
										onClick={() => {
											setStarSyncDeltaIntervalInput(String(mark));
											setStarSyncDeltaIntervalError(null);
										}}
										aria-label={`将星标增量间隔设为 ${mark} 分钟`}
									>
										<span className="mt-1 h-1.5 w-px bg-border" />
										<span>{mark}</span>
									</button>
								))}
							</div>
							{starSyncDeltaIntervalError ? (
								<p
									id="star-sync-delta-interval-error"
									className="text-destructive text-xs"
									role="alert"
								>
									{starSyncDeltaIntervalError}
								</p>
							) : null}
							<p className="text-muted-foreground text-xs">
								每次只读取最新窗口，用于快速发现新增星标。
							</p>
						</div>

						<div className="space-y-3 border-t border-border/70 pt-5">
							<div className="flex items-center justify-between gap-3">
								<Label htmlFor="star-sync-full-sweep-interval">
									星标全量扫描目标
								</Label>
								<span className="rounded-full border border-border/70 bg-background px-3 py-1 font-mono text-sm font-semibold">
									{formatStarSyncFullSweepInterval(
										starSyncFullSweepIntervalSliderValue,
									)}
								</span>
							</div>
							<input
								id="star-sync-full-sweep-interval"
								type="range"
								min={0}
								max={100}
								step={1}
								value={starSyncFullSweepToSliderPosition(
									starSyncFullSweepIntervalSliderValue,
								)}
								onChange={(event) => {
									setStarSyncFullSweepIntervalInput(
										String(
											starSyncSliderPositionToFullSweep(
												Number(event.target.value),
											),
										),
									);
									setStarSyncFullSweepIntervalError(null);
								}}
								aria-label="星标全量扫描目标（分钟）"
								aria-valuemin={STAR_SYNC_FULL_SWEEP_INTERVAL_MIN}
								aria-valuemax={STAR_SYNC_FULL_SWEEP_INTERVAL_MAX}
								aria-valuenow={starSyncFullSweepIntervalSliderValue}
								aria-valuetext={formatStarSyncFullSweepInterval(
									starSyncFullSweepIntervalSliderValue,
								)}
								aria-invalid={starSyncFullSweepIntervalError !== null}
								aria-describedby={
									starSyncFullSweepIntervalError
										? "star-sync-full-sweep-interval-error"
										: undefined
								}
								className="h-2 w-full cursor-pointer accent-primary"
							/>
							<div className="relative h-11 text-[11px] text-muted-foreground">
								{STAR_SYNC_FULL_SWEEP_INTERVAL_MARKS.map((mark) => (
									<button
										key={mark}
										type="button"
										className="-translate-x-1/2 absolute top-0 flex min-h-11 min-w-11 flex-col items-center gap-1 rounded-md px-1 transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
										style={{ left: starSyncFullSweepMarkPosition(mark) }}
										onClick={() => {
											setStarSyncFullSweepIntervalInput(String(mark));
											setStarSyncFullSweepIntervalError(null);
										}}
										aria-label={`将星标全量扫描目标设为 ${formatStarSyncFullSweepInterval(mark)}`}
									>
										<span className="mt-1 h-1.5 w-px bg-border" />
										<span>{formatStarSyncFullSweepInterval(mark)}</span>
									</button>
								))}
							</div>
							{starSyncFullSweepIntervalError ? (
								<p
									id="star-sync-full-sweep-interval-error"
									className="text-destructive text-xs"
									role="alert"
								>
									{starSyncFullSweepIntervalError}
								</p>
							) : null}
							<p className="text-muted-foreground text-xs">
								每轮按连接顺序切成单页任务；目标周期按整小时对齐。
							</p>
						</div>

						{syncRuntimeConfig?.star_sync ? (
							<div className="grid gap-2 border-t border-border/70 pt-5 text-xs text-muted-foreground sm:grid-cols-2">
								<p>
									上次增量：
									{formatLocalDateTime(
										syncRuntimeConfig.star_sync.last_delta_completed_at,
									)}
								</p>
								<p>
									上次全量：
									{formatLocalDateTime(
										syncRuntimeConfig.star_sync.last_full_sweep_completed_at,
									)}
								</p>
							</div>
						) : null}
						{syncRuntimeConfigError ? (
							<p className="text-destructive text-sm">
								{syncRuntimeConfigError}
							</p>
						) : null}
					</div>

					<DialogFooter>
						<Button
							type="button"
							variant="outline"
							onClick={() => setStarSyncSettingsDialogOpen(false)}
							disabled={syncRuntimeConfigSaving}
						>
							取消
						</Button>
						<Button
							type="button"
							onClick={() => void saveStarSyncSettings()}
							disabled={syncRuntimeConfigSaving}
						>
							{syncRuntimeConfigSaving ? "保存中…" : "保存用户同步设置"}
						</Button>
					</DialogFooter>
				</DialogContent>
			</Dialog>

			<Dialog
				open={llmSettingsDialogOpen}
				onOpenChange={(open) => {
					setLlmSettingsDialogOpen(open);
					if (!open) {
						setLlmSettingsSaveError(null);
					}
				}}
			>
				<DialogContent className="max-w-md">
					<DialogHeader>
						<DialogTitle>配置 LLM 运行参数</DialogTitle>
						<DialogDescription>
							保存后立即生效；并发上限控制同时 in-flight
							调用数，输入长度上限为空时会自动跟随当前模型能力，后续翻译分块会据此计算。
						</DialogDescription>
					</DialogHeader>

					<div className="space-y-4">
						<div className="space-y-2">
							<Label htmlFor="llm-max-concurrency">最大并发数</Label>
							<Input
								id="llm-max-concurrency"
								type="number"
								min={1}
								step={1}
								inputMode="numeric"
								value={llmMaxConcurrencyInput}
								onChange={(event) =>
									setLlmMaxConcurrencyInput(event.target.value)
								}
							/>
						</div>
						<div className="space-y-2">
							<Label htmlFor="llm-model-context-limit">
								LLM 输入长度上限（tokens）
							</Label>
							<Input
								id="llm-model-context-limit"
								type="number"
								min={1}
								step={1}
								inputMode="numeric"
								placeholder="留空则自动跟随模型能力"
								value={llmModelContextLimitInput}
								onChange={(event) =>
									setLlmModelContextLimitInput(event.target.value)
								}
							/>
							<p className="text-muted-foreground text-xs">
								留空时按当前模型目录自动推导；当前生效{" "}
								{formatCount(llmStatus?.effective_model_input_limit)} tokens（
								{formatModelInputLimitSource(
									llmStatus?.effective_model_input_limit_source,
								)}
								）。
							</p>
						</div>
						<div className="space-y-2 rounded-lg border p-3">
							<div className="flex items-center justify-between gap-3">
								<div>
									<Label htmlFor="llm-recovery-enabled">翻译失败自动恢复</Label>
									<p className="text-muted-foreground mt-1 text-xs">
										默认关闭；只恢复已分类的空内容、瞬态和限流失败。
									</p>
								</div>
								<Switch
									id="llm-recovery-enabled"
									aria-label="启用翻译失败自动恢复"
									checked={llmRecoveryEnabledInput}
									onCheckedChange={setLlmRecoveryEnabledInput}
									disabled={llmSettingsSaving}
								/>
							</div>
							<div className="space-y-2">
								<Label htmlFor="llm-recovery-rollout">
									稳定分区灰度（百分比）
								</Label>
								<Input
									id="llm-recovery-rollout"
									type="number"
									min={0}
									max={100}
									step={1}
									inputMode="numeric"
									value={llmRecoveryRolloutInput}
									onChange={(event) =>
										setLlmRecoveryRolloutInput(event.target.value)
									}
									disabled={llmSettingsSaving}
								/>
								<p className="text-muted-foreground text-xs">
									当前为 {llmStatus?.llm_recovery_rollout_percent ?? 0}
									%；未授权放量时请保持 0。
								</p>
							</div>
						</div>
						<div className="space-y-2">
							<div className="flex items-center justify-between gap-2">
								<Label>模型路由顺序</Label>
								<Button
									type="button"
									variant="outline"
									size="sm"
									onClick={() =>
										setLlmModelsInput((prev) => [
											...prev,
											createLlmModelInputRow(""),
										])
									}
									disabled={llmSettingsSaving}
								>
									<Plus className="mr-1 size-4" />
									新增模型
								</Button>
							</div>
							<div className="space-y-2">
								{llmModelsInput.map((model, index) => (
									<div key={model.id} className="flex items-center gap-2">
										<div className="w-6 shrink-0 text-center font-mono text-xs text-muted-foreground">
											{index + 1}
										</div>
										<Input
											value={model.value}
											placeholder="例如 gpt-4o-mini"
											onChange={(event) =>
												setLlmModelsInput((prev) =>
													prev.map((item, itemIndex) =>
														itemIndex === index
															? { ...item, value: event.target.value }
															: item,
													),
												)
											}
										/>
										<div className="flex items-center gap-1">
											<Button
												type="button"
												variant="outline"
												size="icon"
												onClick={() =>
													setLlmModelsInput((prev) => {
														if (index === 0) return prev;
														const next = [...prev];
														[next[index - 1], next[index]] = [
															next[index],
															next[index - 1],
														];
														return next;
													})
												}
												disabled={llmSettingsSaving || index === 0}
												aria-label={`上移模型 ${index + 1}`}
											>
												<ArrowUp className="size-4" />
											</Button>
											<Button
												type="button"
												variant="outline"
												size="icon"
												onClick={() =>
													setLlmModelsInput((prev) => {
														if (index >= prev.length - 1) return prev;
														const next = [...prev];
														[next[index], next[index + 1]] = [
															next[index + 1],
															next[index],
														];
														return next;
													})
												}
												disabled={
													llmSettingsSaving ||
													index >= llmModelsInput.length - 1
												}
												aria-label={`下移模型 ${index + 1}`}
											>
												<ArrowDown className="size-4" />
											</Button>
											<Button
												type="button"
												variant="outline"
												size="icon"
												onClick={() =>
													setLlmModelsInput((prev) =>
														prev.length === 1
															? [createLlmModelInputRow("")]
															: prev.filter(
																	(_, itemIndex) => itemIndex !== index,
																),
													)
												}
												disabled={llmSettingsSaving}
												aria-label={`删除模型 ${index + 1}`}
											>
												<Trash2 className="size-4" />
											</Button>
										</div>
									</div>
								))}
							</div>
							<p className="text-muted-foreground text-xs">
								调度会优先使用排在前面的可用模型；单模型 10
								分钟内两次相关失败后冷却 10 分钟，再自动恢复尝试。
							</p>
						</div>
						{llmSettingsSaveError ? (
							<p className="text-destructive text-sm">{llmSettingsSaveError}</p>
						) : (
							<p className="text-muted-foreground text-xs">
								当前页面会保留正在执行的调用，不会因为缩容而中断已有任务；只有模型目录不准确时，才需要手动填写输入长度上限。
							</p>
						)}
					</div>

					<DialogFooter>
						<Button
							type="button"
							variant="outline"
							onClick={() => setLlmSettingsDialogOpen(false)}
							disabled={llmSettingsSaving}
						>
							取消
						</Button>
						<Button
							type="button"
							onClick={() => void saveLlmSettings()}
							disabled={llmSettingsSaving}
						>
							{llmSettingsSaving ? "保存中…" : "保存设置"}
						</Button>
					</DialogFooter>
				</DialogContent>
			</Dialog>

			<Sheet
				open={isTaskDrawerOpen}
				onOpenChange={(open) => {
					if (!open) {
						onCloseTaskDrawer();
					}
				}}
			>
				<SheetContent
					side="right"
					showCloseButton={false}
					className="w-full gap-0 overflow-y-auto p-0 sm:max-w-4xl"
				>
					<SheetHeader className="gap-3 border-b px-5 py-4 text-left">
						<div className="flex items-start justify-between gap-3">
							<div className="min-w-0 space-y-2">
								<SheetTitle className="text-lg">
									{isTaskDrawerLlmRoute
										? "任务详情 · LLM 调用详情"
										: "任务详情"}
								</SheetTitle>
								<SheetDescription>
									{isTaskDrawerLlmRoute
										? "保留任务路由上下文，查看单次 LLM 调用详情与原始对话。"
										: "查看任务概览、类型详情、关联 LLM 调用与执行时间线。"}
								</SheetDescription>
								{activeTaskDetail ? (
									<>
										<div className="flex flex-wrap items-center gap-2">
											<p className="text-muted-foreground text-sm">
												{taskTypeLabel(activeTaskDetail.task.task_type)}
											</p>
											<StatusBadge
												label={taskStatusLabel(activeTaskDetail.task.status)}
												tone={activeDetailTone}
											/>
											{activeTaskDetail.task.cancel_requested ? (
												<FlagBadge
													label="已请求取消"
													className={cancelRequestedBadgeClass}
												/>
											) : null}
										</div>
										<p className="text-muted-foreground truncate font-mono text-xs">
											{activeTaskDetail.task.id}
										</p>
									</>
								) : activeTaskDrawerTaskId ? (
									<p className="text-muted-foreground truncate font-mono text-xs">
										{activeTaskDrawerTaskId}
									</p>
								) : null}
							</div>
							<Button variant="outline" onClick={onCloseTaskDrawer}>
								关闭
							</Button>
						</div>
					</SheetHeader>
					<div className="space-y-4 px-5 py-4">
						{activeTaskDetail ? (
							isTaskDrawerLlmRoute ? (
								<>
									<div className="rounded-lg border p-3">
										<div className="flex flex-wrap items-center justify-between gap-2">
											<div className="min-w-0">
												<p className="text-muted-foreground text-xs">
													LLM 调用
												</p>
												<p className="mt-1 truncate font-mono text-sm">
													{activeTaskDrawerLlmCallId}
												</p>
												{taskDrawerLlmDetail && activeTaskDrawerLlmTone ? (
													<div className="mt-2">
														<StatusBadge
															label={taskStatusLabel(
																taskDrawerLlmDetail.status,
															)}
															tone={activeTaskDrawerLlmTone}
														/>
													</div>
												) : null}
											</div>
											<Button
												variant="outline"
												size="sm"
												onClick={onBackToTaskDetail}
											>
												返回任务详情
											</Button>
										</div>
									</div>
									{taskDrawerLlmLoading && !taskDrawerLlmDetail ? (
										<LoadingMessage>正在加载 LLM 调用详情...</LoadingMessage>
									) : taskDrawerLlmDetail ? (
										<>
											<p className="text-muted-foreground text-sm">
												来源：
												<span className="font-mono">
													{taskDrawerLlmDetail.source}
												</span>
											</p>
											<LlmCallDetailSection
												detail={taskDrawerLlmDetail}
												onOpenParentTask={onOpenParentTaskFromLlm}
											/>
										</>
									) : (
										<p className="text-muted-foreground text-sm">
											未找到该 LLM 调用详情。
										</p>
									)}
								</>
							) : (
								<>
									<div className="grid gap-2 md:grid-cols-2">
										<div className="rounded-lg border p-3">
											<p className="text-muted-foreground text-xs">任务状态</p>
											<p className="mt-1 font-medium">
												{taskStatusLabel(activeTaskDetail.task.status)}
											</p>
										</div>
										<div className="rounded-lg border p-3">
											<p className="text-muted-foreground text-xs">触发来源</p>
											<p className="mt-1 font-medium">
												{sourceLabel(activeTaskDetail.task.source)}
											</p>
										</div>
										<div className="rounded-lg border p-3">
											<p className="text-muted-foreground text-xs">
												创建 / 开始 / 完成
											</p>
											<p className="mt-1 font-medium">
												{formatLocalDateTime(activeTaskDetail.task.created_at)}
											</p>
											<p className="text-muted-foreground mt-1 text-xs">
												开始{" "}
												{formatLocalDateTime(activeTaskDetail.task.started_at)}{" "}
												· 完成{" "}
												{formatLocalDateTime(activeTaskDetail.task.finished_at)}
											</p>
										</div>
									</div>

									<div className="border-t pt-4">
										<TaskTypeDetailSection
											detail={activeTaskDetail}
											relatedLlmCalls={taskRelatedLlmCalls}
											relatedLlmCallsLoading={taskRelatedLlmLoading}
											onOpenLlmCallDetail={onOpenTaskLlmDetail}
										/>
									</div>

									{activeTaskDetail.task.status === "succeeded" &&
									detailBusinessOutcome &&
									detailBusinessOutcome.code !== "ok" ? (
										<div
											className={`rounded-lg border p-3 ${businessOutcomeBannerClass(
												detailBusinessOutcome.code,
											)}`}
										>
											<p className="text-xs font-semibold">
												业务结果：{detailBusinessOutcome.label}
											</p>
											<p className="mt-1 text-xs opacity-90">
												{detailBusinessOutcome.message}
											</p>
										</div>
									) : null}

									{activeTaskDetail.task.error_message ? (
										<p className="text-destructive text-sm">
											失败原因：{activeTaskDetail.task.error_message}
										</p>
									) : null}

									<div className="border-t pt-4">
										<p className="text-muted-foreground text-xs">执行时间线</p>
										{detailEventMeta?.truncated ? (
											<p className="mt-1 text-xs text-amber-700 dark:text-amber-200">
												仅展示最近 {detailEventMeta.limit} 条事件（已加载{" "}
												{detailEventMeta.returned}/{detailEventMeta.total}）。
											</p>
										) : detailEventMeta ? (
											<p className="text-muted-foreground mt-1 text-xs">
												事件总数 {detailEventMeta.total}，当前已加载{" "}
												{detailEventMeta.returned} 条。
											</p>
										) : null}
									</div>
									<div className="max-h-[52vh] space-y-2 overflow-auto pr-1">
										{taskEvents.length === 0 ? (
											<p className="text-muted-foreground text-sm">
												暂无事件日志。
											</p>
										) : (
											taskEvents
												.slice()
												.reverse()
												.map(({ event, presentation }) => (
													<div
														key={event.id}
														className={`rounded-lg border p-3 ${eventLevelClass(presentation.level)}`}
													>
														<p className="font-medium text-sm">
															{presentation.title}
														</p>
														<p className="text-muted-foreground mt-1 text-xs">
															{presentation.description}
														</p>
														<p className="text-muted-foreground mt-1 font-mono text-[11px]">
															{event.event_type} ·{" "}
															{formatLocalDateTime(event.created_at)}
														</p>
														<details className="mt-2">
															<summary className="text-muted-foreground cursor-pointer text-xs">
																查看原始事件
															</summary>
															<pre className="text-muted-foreground mt-1 overflow-x-auto whitespace-pre-wrap break-all text-[11px]">
																{event.payload_json}
															</pre>
														</details>
													</div>
												))
										)}
									</div>
								</>
							)
						) : detailLoading ? (
							<LoadingMessage>正在加载任务详情...</LoadingMessage>
						) : (
							<div className="space-y-3">
								<p className="text-muted-foreground text-sm">
									任务详情加载失败，请刷新后重试。
								</p>
								<Button variant="outline" onClick={onCloseTaskDrawer}>
									关闭
								</Button>
							</div>
						)}
					</div>
				</SheetContent>
			</Sheet>

			<Sheet
				open={Boolean(llmDetail)}
				onOpenChange={(open) => {
					if (!open) {
						setLlmDetail(null);
					}
				}}
			>
				<SheetContent
					side="right"
					showCloseButton={false}
					className="w-full gap-0 overflow-y-auto p-0 sm:max-w-3xl"
				>
					<SheetHeader className="gap-3 border-b px-5 py-4 text-left">
						<div className="flex items-start justify-between gap-3">
							<div className="min-w-0 space-y-2">
								<SheetTitle className="text-lg">LLM 调用详情</SheetTitle>
								<SheetDescription>
									查看单次 LLM 调用的 prompt、response、错误与等待耗时。
								</SheetDescription>
								{llmDetail ? (
									<>
										<div className="flex flex-wrap items-center gap-2">
											<p className="text-muted-foreground text-sm">
												来源：
												<span className="font-mono">{llmDetail.source}</span>
											</p>
											{openLlmDetailTone ? (
												<StatusBadge
													label={taskStatusLabel(llmDetail.status)}
													tone={openLlmDetailTone}
												/>
											) : null}
										</div>
										<p className="text-muted-foreground truncate font-mono text-xs">
											{llmDetail.id}
										</p>
									</>
								) : null}
							</div>
							<Button variant="outline" onClick={() => setLlmDetail(null)}>
								关闭
							</Button>
						</div>
					</SheetHeader>
					<div className="px-5 py-4">
						{llmDetail ? (
							<LlmCallDetailSection
								detail={llmDetail}
								onOpenParentTask={onOpenParentTaskFromLlm}
							/>
						) : null}
					</div>
				</SheetContent>
			</Sheet>
		</div>
	);
}
