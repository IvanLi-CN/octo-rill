import { RefreshCw } from "lucide-react";
import { type ReactNode, useMemo, useState } from "react";
import {
	Area,
	AreaChart,
	CartesianGrid,
	ReferenceLine,
	ResponsiveContainer,
	Tooltip,
	XAxis,
	YAxis,
} from "recharts";

import type { AdminJobsQueueHistorySample, AdminJobsQueueView } from "@/api";
import {
	buildHistoryPoints,
	buildQueueDetailPath,
	EMPTY_APPLICABLE,
	EMPTY_TOTALS,
	foldQueue,
	type FoldedQueue,
	formatWait,
	nearestSampleIndex,
	QUEUE_SEGMENTS,
	QUEUE_TOTAL_KEY,
	type QueueHistoryWindow,
	sampleTimestamps,
	type QueueSegmentState,
	type SegmentSpec,
} from "@/admin/queueDepthModel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
	Card,
	CardContent,
	CardDescription,
	CardHeader,
	CardTitle,
} from "@/components/ui/card";
import { InternalLink } from "@/lib/internalNavigation";
import { cn } from "@/lib/utils";

/**
 * The legend carries the current numbers and the drill-down. It replaced the
 * proportional bars: the history chart already shows how the segments compare,
 * so a second proportional rendering only cost vertical space.
 */
function SegmentLegend({
	queue,
	folded,
	onDrilldown,
}: {
	queue: AdminJobsQueueView | null;
	folded: FoldedQueue;
	onDrilldown: (groupKey: string, state: QueueSegmentState) => void;
}) {
	return (
		<div className="flex flex-wrap gap-x-3 gap-y-1">
			{QUEUE_SEGMENTS.filter((segment) => folded.applicable[segment.state]).map(
				(segment) => {
					const value = folded.totals[segment.state];
					const content = (
						<>
							<span className={cn("size-2 rounded-full", segment.dotClass)} />
							{segment.label} {value}
						</>
					);
					return queue === null ? (
						<span
							key={segment.state}
							className="text-muted-foreground inline-flex items-center gap-1 text-[11px]"
						>
							{content}
						</span>
					) : (
						<button
							key={segment.state}
							type="button"
							title={`${segment.label} ${value}`}
							aria-label={`${queue.label} ${segment.label} ${value}`}
							onClick={() => onDrilldown(queue.key, segment.state)}
							className="text-muted-foreground inline-flex items-center gap-1 rounded text-[11px] transition-colors hover:text-foreground hover:underline focus-visible:underline focus-visible:outline-none"
						>
							{content}
						</button>
					);
				},
			)}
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
		</div>
	);
}

type HistoryCursor = { at: number; label: string } | null;

/**
 * How far a tooltip may sit from the pointer before it is pushed back inside
 * the chart. Cards are narrow, so the default overflow flip would leave a
 * tooltip pointing at nothing.
 */
const CURSOR_TOOLTIP_OFFSET = 16;

/** Every card shares one hovered instant, so the charts are compared column by column. */
const QUEUE_HISTORY_SYNC_ID = "queue-history";

export function HistoryChart({
	samples,
	timestamps,
	emptyLabel,
	cursor,
	onCursorChange,
	children,
}: {
	samples: AdminJobsQueueHistorySample[];
	timestamps: number[];
	emptyLabel: string;
	cursor: HistoryCursor;
	onCursorChange: (cursor: HistoryCursor) => void;
	children?: ReactNode;
}) {
	const { points, segments } = buildHistoryPoints(samples);
	const cursorIndex = cursor ? nearestSampleIndex(timestamps, cursor.at) : null;
	const cursorX =
		cursorIndex === null || cursorIndex < 0 ? null : points[cursorIndex]?.at;
	const readCursor = (state: { activeLabel?: string | number } | undefined) => {
		if (state?.activeLabel === undefined) {
			onCursorChange(null);
			return;
		}
		const at = Number(state.activeLabel);
		if (!Number.isFinite(at)) {
			onCursorChange(null);
			return;
		}
		onCursorChange({ at, label: new Date(at).toLocaleString() });
	};
	if (points.length === 0) {
		return (
			<div
				className="bg-muted/40 text-muted-foreground flex h-[7.5rem] items-center justify-center rounded-md text-xs"
				data-queue-history-empty="true"
			>
				{emptyLabel}
			</div>
		);
	}
	return (
		<div className="h-[7.5rem] w-full" data-queue-history-chart="true">
			<ResponsiveContainer width="100%" height="100%">
				<AreaChart
					data={points}
					margin={{ top: 4, right: 4, bottom: 0, left: 0 }}
					syncId={QUEUE_HISTORY_SYNC_ID}
					syncMethod="index"
					onMouseMove={readCursor}
					onMouseLeave={() => onCursorChange(null)}
				>
					<defs>
						{segments.map((segment) => (
							<linearGradient
								key={`fill-${segment.state}`}
								id={`queue-history-${segment.state}`}
								x1="0"
								y1="0"
								x2="0"
								y2="1"
							>
								<stop
									offset="5%"
									stopColor={segment.stroke}
									stopOpacity={0.28}
								/>
								<stop offset="95%" stopColor={segment.stroke} stopOpacity={0} />
							</linearGradient>
						))}
					</defs>
					<CartesianGrid
						stroke="var(--border)"
						strokeDasharray="3 3"
						vertical={false}
					/>
					<XAxis
						dataKey="at"
						type="number"
						scale="time"
						domain={["dataMin", "dataMax"]}
						interval="preserveStartEnd"
						tickFormatter={(value: number) =>
							new Date(value).toLocaleTimeString(undefined, {
								hour: "2-digit",
								minute: "2-digit",
							})
						}
						tickLine={false}
						axisLine={false}
						minTickGap={24}
						tick={{ fill: "var(--muted-foreground)", fontSize: 10 }}
					/>
					<YAxis
						tickLine={false}
						axisLine={false}
						allowDecimals={false}
						width={28}
						tick={{ fill: "var(--muted-foreground)", fontSize: 10 }}
					/>
					<ReferenceLine
						x={cursorX ?? undefined}
						stroke="var(--foreground)"
						strokeOpacity={0.45}
						strokeWidth={1}
					/>
					<Tooltip
						labelFormatter={() =>
							cursorX === null || cursorX === undefined
								? ""
								: new Date(cursorX).toLocaleString()
						}
						offset={CURSOR_TOOLTIP_OFFSET}
						allowEscapeViewBox={{ x: false, y: false }}
						contentStyle={{
							fontSize: 12,
							background: "var(--popover)",
							border: "1px solid var(--border)",
							color: "var(--popover-foreground)",
						}}
					/>
					{segments.map((segment: SegmentSpec) => (
						<Area
							key={segment.state}
							type="monotone"
							dataKey={segment.state}
							name={segment.label}
							stroke={segment.stroke}
							fill={`url(#queue-history-${segment.state})`}
							strokeWidth={2}
							connectNulls={false}
							isAnimationActive={false}
						/>
					))}
				</AreaChart>
			</ResponsiveContainer>
			{children}
		</div>
	);
}

function CellHeader({
	title,
	badge,
	href,
}: {
	title: string;
	badge: string | null;
	href?: string;
}) {
	return (
		<div className="flex min-w-0 items-center gap-2">
			{href ? (
				<InternalLink
					href={href}
					to={href}
					className="truncate text-sm font-medium hover:underline"
					data-queue-detail-link={href}
				>
					{title}
				</InternalLink>
			) : (
				<span className="truncate text-sm font-medium">{title}</span>
			)}
			{badge ? (
				<Badge
					variant="outline"
					className="border-amber-300 bg-amber-100/80 text-amber-900 dark:border-amber-500/60 dark:bg-amber-500/20 dark:text-amber-100"
				>
					{badge}
				</Badge>
			) : null}
		</div>
	);
}

export function JobQueueOverview({
	queues,
	history,
	historyWindow,
	historyLoading,
	historyError,
	historyGeneratedAt,
	onWindowChange,
	onRefresh,
	loading,
	onDrilldown,
}: {
	queues: AdminJobsQueueView[] | null;
	history: AdminJobsQueueHistorySample[] | null;
	historyWindow: QueueHistoryWindow;
	historyLoading: boolean;
	historyError: string | null;
	historyGeneratedAt: string | null;
	onWindowChange: (window: QueueHistoryWindow) => void;
	onRefresh: () => void;
	loading: boolean;
	onDrilldown: (groupKey: string, state: QueueSegmentState) => void;
}) {
	const [cursor, setCursor] = useState<HistoryCursor>(null);
	const timestamps = useMemo(() => sampleTimestamps(history ?? []), [history]);
	const rows = (queues ?? []).map((queue) => ({
		queue,
		folded: foldQueue(queue),
	}));

	const totals = { ...EMPTY_TOTALS };
	const applicable = { ...EMPTY_APPLICABLE };
	let failed24h: number | null = 0;
	let oldestWait: number | null = null;
	let unavailableSources = 0;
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
		unavailableSources += row.folded.unavailableSources;
		for (const segment of QUEUE_SEGMENTS) {
			totals[segment.state] += row.folded.totals[segment.state];
			applicable[segment.state] =
				applicable[segment.state] || row.folded.applicable[segment.state];
		}
	}

	const samplesFor = (key: string) =>
		(history ?? []).filter((sample) => sample.consumer_group === key);
	const emptyLabel = historyLoading
		? "加载历史…"
		: historyError
			? "历史不可用"
			: "暂无采样";

	const header = (
		<CardHeader className="px-0 pb-3 sm:px-6 sm:pb-4">
			<div className="flex flex-wrap items-start justify-between gap-2">
				<div className="space-y-1">
					<CardTitle>队列深度</CardTitle>
					<CardDescription>
						按消费组与队列来源统计。分段是打开页面时的即时值；曲线是队列采样历史，每分钟一次，两者不同源，最多相差一个采样间隔。
					</CardDescription>
				</div>
				<div className="flex items-center gap-2">
					<div className="bg-muted inline-flex rounded-md p-0.5">
						{(
							[
								["24h", "24 小时"],
								["7d", "7 天"],
							] as const
						).map(([value, label]) => (
							<button
								key={value}
								type="button"
								aria-pressed={historyWindow === value}
								onClick={() => onWindowChange(value)}
								className={cn(
									"rounded px-2 py-0.5 text-[11px] transition-colors",
									historyWindow === value
										? "bg-background text-foreground shadow-sm"
										: "text-muted-foreground hover:text-foreground",
								)}
							>
								{label}
							</button>
						))}
					</div>
					<Button
						type="button"
						variant="ghost"
						size="sm"
						className="h-7 px-2"
						onClick={onRefresh}
						aria-label="重新读取队列深度与历史"
						title={
							historyGeneratedAt
								? `历史生成于 ${new Date(historyGeneratedAt).toLocaleString()}`
								: "重新读取队列深度与历史"
						}
					>
						<RefreshCw
							className={cn("size-3.5", historyLoading && "animate-spin")}
						/>
					</Button>
				</div>
			</div>
		</CardHeader>
	);

	if (rows.length === 0) {
		return (
			<Card
				className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm"
				data-testid="job-queue-overview"
			>
				{header}
				<CardContent className="px-4 pb-4 pt-0 sm:px-6">
					<p className="text-muted-foreground text-sm">
						{queues === null
							? loading
								? "加载中…"
								: "队列数据不可用。"
							: "暂无队列数据。"}
					</p>
				</CardContent>
			</Card>
		);
	}

	return (
		<Card
			className="border-0 bg-transparent shadow-none sm:border sm:bg-card sm:shadow-sm"
			data-testid="job-queue-overview"
		>
			{header}
			<CardContent className="px-4 pb-4 pt-0 sm:px-6">
				<div className="relative">
					<div
						className="grid grid-cols-1 gap-3 md:grid-cols-3"
						data-queue-overview-grid="true"
					>
						<div
							className="min-w-0 space-y-1.5 rounded-lg border p-3"
							data-queue-overview-cell={QUEUE_TOTAL_KEY}
						>
							<div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
								<CellHeader
									title="合计"
									badge={
										unavailableSources > 0
											? `${unavailableSources} 个来源不可用`
											: null
									}
								/>
								<span className="text-muted-foreground text-[11px]">
									近 24h 失败 {failed24h ?? "—"} · 最老等待{" "}
									{formatWait(oldestWait)}
								</span>
							</div>
							<SegmentLegend
								queue={null}
								folded={{ totals, applicable, unavailableSources }}
								onDrilldown={onDrilldown}
							/>
							<HistoryChart
								samples={samplesFor(QUEUE_TOTAL_KEY)}
								timestamps={timestamps}
								emptyLabel={emptyLabel}
								cursor={cursor}
								onCursorChange={setCursor}
							/>
						</div>
						{rows.map(({ queue, folded }) => (
							<div
								key={queue.key}
								className="min-w-0 space-y-1.5 rounded-lg border p-3"
								data-queue-overview-cell={queue.key}
							>
								<div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
									<CellHeader
										title={queue.label}
										badge={
											folded.unavailableSources > 0
												? `${folded.unavailableSources} 个来源不可用`
												: null
										}
										href={buildQueueDetailPath(queue.key)}
									/>
									<span className="text-muted-foreground text-[11px]">
										近 24h 失败 {queue.failed_24h ?? "—"} · 最老等待{" "}
										{formatWait(queue.oldest_wait_seconds)}
									</span>
								</div>
								<SegmentLegend
									queue={queue}
									folded={folded}
									onDrilldown={onDrilldown}
								/>
								<HistoryChart
									samples={samplesFor(queue.key)}
									timestamps={timestamps}
									emptyLabel={emptyLabel}
									cursor={cursor}
									onCursorChange={setCursor}
								/>
							</div>
						))}
					</div>
				</div>
				{cursor ? (
					<p
						className="text-muted-foreground mt-2 text-[11px]"
						data-queue-cursor-label="true"
					>
						{cursor.label} · 纵向游标跨全部图表
					</p>
				) : null}
			</CardContent>
		</Card>
	);
}
