import type { AdminJobsQueueSource, AdminJobsQueueView } from "@/api";
import { Badge } from "@/components/ui/badge";
import {
	Card,
	CardContent,
	CardDescription,
	CardHeader,
	CardTitle,
} from "@/components/ui/card";
import { cn } from "@/lib/utils";

export type QueueSegmentState =
	| "awaiting_plan"
	| "queued"
	| "running"
	| "awaiting_session"
	| "blocked";

type SegmentSpec = {
	state: QueueSegmentState;
	label: string;
	barClass: string;
	dotClass: string;
};

export const QUEUE_SEGMENTS: SegmentSpec[] = [
	{
		state: "awaiting_plan",
		label: "待编排",
		barClass: "bg-muted-foreground/40",
		dotClass: "bg-muted-foreground/60",
	},
	{
		state: "queued",
		label: "待派发",
		barClass: "bg-amber-500",
		dotClass: "bg-amber-500",
	},
	{
		state: "running",
		label: "执行中",
		barClass: "bg-sky-500",
		dotClass: "bg-sky-500",
	},
	{
		state: "awaiting_session",
		label: "等待会话",
		barClass: "bg-violet-500",
		dotClass: "bg-violet-500",
	},
	{
		state: "blocked",
		label: "阻塞",
		barClass: "bg-red-500",
		dotClass: "bg-red-500",
	},
];

type RowTotals = Record<QueueSegmentState, number>;

type Applicable = Record<QueueSegmentState, boolean>;

type FoldedQueue = {
	totals: RowTotals;
	applicable: Applicable;
	unavailableSources: number;
};

const EMPTY_TOTALS: RowTotals = {
	awaiting_plan: 0,
	queued: 0,
	running: 0,
	awaiting_session: 0,
	blocked: 0,
};

const EMPTY_APPLICABLE: Applicable = {
	awaiting_plan: false,
	queued: false,
	running: false,
	awaiting_session: false,
	blocked: false,
};

/**
 * Sum a group's sources into one row.
 *
 * Sources are displayed separately underneath the bar; a segment only claims to
 * be "applicable" when some healthy source actually reports it. A source the
 * server marked unavailable is counted, never summed as zero.
 */
function foldQueue(queue: AdminJobsQueueView): FoldedQueue {
	const totals = { ...EMPTY_TOTALS };
	const applicable = { ...EMPTY_APPLICABLE };
	let unavailableSources = 0;
	for (const source of queue.sources) {
		if (source.state !== "ok") {
			unavailableSources += 1;
			continue;
		}
		totals.queued += source.queued;
		totals.running += source.running;
		applicable.queued = applicable.queued || source.queued > 0;
		applicable.running = applicable.running || source.running > 0;
		if (source.awaiting_plan !== null) {
			totals.awaiting_plan += source.awaiting_plan;
			applicable.awaiting_plan = true;
		}
		if (source.awaiting_session !== null) {
			totals.awaiting_session += source.awaiting_session;
			applicable.awaiting_session = true;
		}
		if (source.blocked !== null) {
			totals.blocked += source.blocked;
			applicable.blocked = true;
		}
	}
	return { totals, applicable, unavailableSources };
}

function formatWait(seconds: number | null): string {
	if (seconds === null) {
		return "—";
	}
	if (seconds < 60) {
		return `${seconds} 秒`;
	}
	const minutes = Math.floor(seconds / 60);
	if (minutes < 60) {
		return `${minutes} 分`;
	}
	const hours = Math.floor(minutes / 60);
	const rest = minutes % 60;
	return rest === 0 ? `${hours} 小时` : `${hours} 小时 ${rest} 分`;
}

function sourceDetail(source: AdminJobsQueueSource): string {
	return [
		source.awaiting_plan !== null ? `待编排 ${source.awaiting_plan}` : null,
		`待派发 ${source.queued}`,
		`执行中 ${source.running}`,
		source.awaiting_session !== null
			? `等待会话 ${source.awaiting_session}`
			: null,
		source.blocked !== null ? `阻塞 ${source.blocked}` : null,
	]
		.filter((part): part is string => part !== null)
		.join(" · ");
}

function SegmentBar({
	queue,
	folded,
	onDrilldown,
}: {
	queue: AdminJobsQueueView;
	folded: FoldedQueue;
	onDrilldown: (groupKey: string, state: QueueSegmentState) => void;
}) {
	const parts = QUEUE_SEGMENTS.filter(
		(segment) =>
			folded.applicable[segment.state] && folded.totals[segment.state] > 0,
	);
	if (parts.length === 0) {
		return (
			<div
				className="bg-muted h-2.5 w-full rounded-full"
				title={
					folded.unavailableSources === queue.sources.length
						? "来源不可用"
						: folded.unavailableSources > 0
							? "可读来源当前无待办"
							: "该消费组当前无待办"
				}
			/>
		);
	}
	const total = parts.reduce(
		(sum, segment) => sum + folded.totals[segment.state],
		0,
	);
	return (
		<div className="bg-muted flex h-2.5 w-full overflow-hidden rounded-full">
			{parts.map((segment) => {
				const value = folded.totals[segment.state];
				return (
					<button
						key={segment.state}
						type="button"
						title={`${segment.label} ${value}`}
						aria-label={`${queue.label} ${segment.label} ${value}`}
						onClick={() => onDrilldown(queue.key, segment.state)}
						className={cn(
							"h-full min-w-2 transition-opacity hover:opacity-80",
							segment.barClass,
						)}
						style={{ width: `${(value / total) * 100}%` }}
					/>
				);
			})}
		</div>
	);
}

export function JobQueueOverview({
	queues,
	loading,
	onDrilldown,
}: {
	queues: AdminJobsQueueView[] | null;
	loading: boolean;
	onDrilldown: (groupKey: string, state: QueueSegmentState) => void;
}) {
	const rows = (queues ?? []).map((queue) => ({
		queue,
		folded: foldQueue(queue),
	}));
	const totals = { ...EMPTY_TOTALS };
	const applicable = { ...EMPTY_APPLICABLE };
	let failed24h: number | null = 0;
	let oldestWait: number | null = null;
	for (const row of rows) {
		// A group whose aggregate failed reports null: the total is then
		// incomplete, never a sum that silently drops it.
		if (row.queue.failed_24h === null) {
			failed24h = null;
		} else if (failed24h !== null) {
			failed24h += row.queue.failed_24h;
		}
		if (row.queue.oldest_wait_seconds !== null) {
			oldestWait =
				oldestWait === null
					? row.queue.oldest_wait_seconds
					: Math.max(oldestWait, row.queue.oldest_wait_seconds);
		}
		for (const segment of QUEUE_SEGMENTS) {
			totals[segment.state] += row.folded.totals[segment.state];
			applicable[segment.state] =
				applicable[segment.state] || row.folded.applicable[segment.state];
		}
	}

	return (
		<Card
			className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm"
			data-testid="job-queue-overview"
		>
			<CardHeader className="px-0 pb-3 sm:px-6 sm:pb-4">
				<CardTitle>队列深度</CardTitle>
				<CardDescription>
					按消费组与队列来源统计；点分段可下钻到已筛选的任务列表。
				</CardDescription>
			</CardHeader>
			<CardContent className="space-y-3 px-4 pb-4 pt-0 sm:px-6">
				{loading && rows.length === 0 ? (
					<p className="text-muted-foreground text-sm">加载中…</p>
				) : null}
				{!loading && rows.length === 0 ? (
					<p className="text-muted-foreground text-sm">暂无队列数据。</p>
				) : null}
				{rows.length > 0 ? (
					<div className="flex flex-wrap items-baseline justify-between gap-2 border-b pb-2">
						<span className="text-sm font-medium">合计</span>
						<div className="flex flex-wrap gap-x-3 gap-y-1">
							{QUEUE_SEGMENTS.filter(
								(segment) => applicable[segment.state],
							).map((segment) => (
								<span
									key={`total-${segment.state}`}
									className="text-muted-foreground inline-flex items-center gap-1 text-xs"
								>
									<span
										className={cn("size-2 rounded-full", segment.dotClass)}
									/>
									{segment.label} {totals[segment.state]}
								</span>
							))}
							<span className="text-muted-foreground text-xs">
								近 24h 失败 {failed24h ?? "—"} · 最老等待{" "}
								{formatWait(oldestWait)}
							</span>
						</div>
					</div>
				) : null}
				{rows.map(({ queue, folded }) => (
					<div key={queue.key} className="space-y-1.5">
						<div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
							<div className="flex min-w-0 items-center gap-2">
								<span className="truncate text-sm font-medium">
									{queue.label}
								</span>
								{folded.unavailableSources > 0 ? (
									<Badge
										variant="outline"
										className="border-amber-300 bg-amber-100/80 text-amber-900 dark:border-amber-500/60 dark:bg-amber-500/20 dark:text-amber-100"
									>
										{folded.unavailableSources} 个来源不可用
									</Badge>
								) : null}
							</div>
							<span className="text-muted-foreground text-xs">
								近 24h 失败 {queue.failed_24h ?? "—"} · 最老等待{" "}
								{formatWait(queue.oldest_wait_seconds)}
							</span>
						</div>
						<SegmentBar
							queue={queue}
							folded={folded}
							onDrilldown={onDrilldown}
						/>
						<div className="flex flex-wrap gap-x-3 gap-y-1">
							{QUEUE_SEGMENTS.filter(
								(segment) => folded.applicable[segment.state],
							).map((segment) => (
								<span
									key={segment.state}
									className="text-muted-foreground inline-flex items-center gap-1 text-[11px]"
								>
									<span
										className={cn("size-2 rounded-full", segment.dotClass)}
									/>
									{segment.label} {folded.totals[segment.state]}
								</span>
							))}
							{QUEUE_SEGMENTS.filter(
								(segment) =>
									!folded.applicable[segment.state] &&
									segment.state !== "queued" &&
									segment.state !== "running",
							).map((segment) => (
								<span
									key={`missing-${segment.state}`}
									className="text-muted-foreground text-[11px]"
								>
									{segment.label} 未接入
								</span>
							))}
							{queue.sources.map((source) => (
								<span
									key={`${queue.key}-${source.source}`}
									className="text-muted-foreground text-[11px]"
								>
									{source.source}
									{source.state === "ok"
										? ` ${sourceDetail(source)}`
										: " 不可用"}
								</span>
							))}
						</div>
					</div>
				))}
			</CardContent>
		</Card>
	);
}
