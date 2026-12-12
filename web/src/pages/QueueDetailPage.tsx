import { ArrowLeft, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import {
	type AdminJobsQueueHistorySample,
	type AdminJobsQueueView,
	type AdminRealtimeTaskItem,
	type MeResponse,
	apiGetAdminJobsOverview,
	apiGetAdminJobsQueueHistory,
	apiGetAdminRealtimeTasks,
} from "@/api";
import { HistoryChart } from "@/admin/JobQueueOverview";
import {
	type QueueHistoryWindow,
	type QueueSegmentState,
	formatWait,
} from "@/admin/queueDepthModel";
import { AppMetaFooter } from "@/layout/AppMetaFooter";
import { VersionUpdateNotice } from "@/layout/VersionUpdateNotice";
import { Button } from "@/components/ui/button";
import {
	Card,
	CardContent,
	CardDescription,
	CardHeader,
	CardTitle,
} from "@/components/ui/card";
import { AppShell } from "@/layout/AppShell";
import { AdminHeader } from "@/layout/AdminHeader";
import { cn } from "@/lib/utils";

const SEGMENT_LABELS: { state: QueueSegmentState; label: string }[] = [
	{ state: "awaiting_plan", label: "待编排" },
	{ state: "queued", label: "待派发" },
	{ state: "running", label: "执行中" },
	{ state: "awaiting_session", label: "等待会话" },
	{ state: "blocked", label: "阻塞" },
];

function SourceTable({
	queue,
	loading,
	readFailed,
	aggregate,
}: {
	queue: AdminJobsQueueView | null;
	loading: boolean;
	readFailed: boolean;
	aggregate: boolean;
}) {
	if (!queue) {
		return (
			<p className="text-muted-foreground text-sm">
				{loading
					? "加载中…"
					: readFailed
						? "队列读数失败，来源无法列出。"
						: aggregate
							? "合计行没有自己的来源；各组的来源见各自的详情页。"
							: "没有这个消费组。"}
			</p>
		);
	}
	return (
		<div className="overflow-x-auto">
			<table className="w-full text-left text-xs">
				<thead className="text-muted-foreground">
					<tr className="border-b">
						<th className="py-1.5 pr-3 font-medium">来源</th>
						{SEGMENT_LABELS.map((segment) => (
							<th key={segment.state} className="py-1.5 pr-3 font-medium">
								{segment.label}
							</th>
						))}
					</tr>
				</thead>
				<tbody>
					{queue.sources.map((source) => (
						<tr key={source.source} className="border-b border-dashed">
							<td className="py-1.5 pr-3 font-mono">
								{source.source}
								{source.state === "unavailable" ? (
									<span className="text-muted-foreground ml-1 font-sans">
										不可用
									</span>
								) : null}
							</td>
							{SEGMENT_LABELS.map((segment) => (
								<td key={segment.state} className="py-1.5 pr-3">
									{source.state === "unavailable"
										? "—"
										: (source[segment.state] ?? "未接入")}
								</td>
							))}
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}

const TASK_PAGE_SIZE = 20;

const TASK_STATUS_LABELS: Record<string, string> = {
	queued: "待派发",
	running: "执行中",
	succeeded: "成功",
	failed: "失败",
	cancelled: "已取消",
	skipped: "已跳过",
};

function PageFooter({
	total,
	page,
	pageCount,
	onPageChange,
}: {
	total: number;
	page: number;
	pageCount: number;
	onPageChange: (page: number) => void;
}) {
	return (
		<div className="text-muted-foreground mt-2 flex items-center justify-between gap-2 text-[11px]">
			<span>
				第 {page}/{pageCount} 页 · 共 {total} 条（24 小时内）
			</span>
			<div className="flex gap-2">
				<button
					type="button"
					disabled={page <= 1}
					onClick={() => onPageChange(page - 1)}
					className="hover:text-foreground disabled:opacity-40"
				>
					上一页
				</button>
				<button
					type="button"
					disabled={page >= pageCount}
					onClick={() => onPageChange(page + 1)}
					className="hover:text-foreground disabled:opacity-40"
				>
					下一页
				</button>
			</div>
		</div>
	);
}

function TaskRecords({
	tasks,
	error,
	total,
	page,
	pageCount,
	onPageChange,
}: {
	tasks: AdminRealtimeTaskItem[] | null;
	error: string | null;
	total: number;
	page: number;
	pageCount: number;
	onPageChange: (page: number) => void;
}) {
	if (error) {
		return (
			<div className="space-y-2">
				<p className="text-muted-foreground text-sm">{error}</p>
				{total > 0 ? (
					<PageFooter
						total={total}
						page={page}
						pageCount={pageCount}
						onPageChange={onPageChange}
					/>
				) : null}
			</div>
		);
	}
	if (tasks === null) {
		return <p className="text-muted-foreground text-sm">加载中…</p>;
	}
	if (tasks.length === 0 && page > 1) {
		return (
			<div className="space-y-2">
				<p className="text-muted-foreground text-sm">该页没有记录。</p>
				<PageFooter
					total={total}
					page={page}
					pageCount={pageCount}
					onPageChange={onPageChange}
				/>
			</div>
		);
	}

	if (tasks.length === 0) {
		return (
			<p className="text-muted-foreground text-sm">
				该消费组近 24 小时没有任务记录。
			</p>
		);
	}
	return (
		<div className="overflow-x-auto">
			<table className="w-full text-left text-xs">
				<thead className="text-muted-foreground">
					<tr className="border-b">
						<th className="py-1.5 pr-3 font-medium">任务</th>
						<th className="py-1.5 pr-3 font-medium">状态</th>
						<th className="py-1.5 pr-3 font-medium">来源</th>
						<th className="py-1.5 pr-3 font-medium">创建</th>
						<th className="py-1.5 pr-3 font-medium">失败原因</th>
					</tr>
				</thead>
				<tbody>
					{tasks.map((task) => (
						<tr key={task.id} className="border-b border-dashed align-top">
							<td className="max-w-[18rem] py-1.5 pr-3">
								<span className="inline-flex items-baseline gap-1.5">
									<span className="font-medium">
										{task.label ?? task.task_type}
									</span>
									<span className="text-muted-foreground font-mono">
										{task.id.slice(0, 12)}
									</span>
								</span>
							</td>
							<td className="py-1.5 pr-3">
								{task.skipped
									? "已跳过"
									: (TASK_STATUS_LABELS[task.status] ?? task.status)}
							</td>
							<td className="py-1.5 pr-3">{task.source}</td>
							<td className="text-muted-foreground py-1.5 pr-3 whitespace-nowrap">
								{new Date(task.created_at).toLocaleString()}
							</td>
							<td className="text-muted-foreground max-w-[20rem] truncate py-1.5 pr-3">
								{task.error_message ?? "—"}
							</td>
						</tr>
					))}
				</tbody>
			</table>
			<PageFooter
				total={total}
				page={page}
				pageCount={pageCount}
				onPageChange={onPageChange}
			/>
		</div>
	);
}

export function QueueDetailPage(props: {
	me: MeResponse;
	groupKey: string;
	onBack: () => void;
}) {
	const { me, groupKey, onBack } = props;
	const [queue, setQueue] = useState<AdminJobsQueueView | null>(null);
	const [loading, setLoading] = useState(true);
	const [error, setError] = useState<string | null>(null);
	const [history, setHistory] = useState<AdminJobsQueueHistorySample[] | null>(
		null,
	);
	const [historyError, setHistoryError] = useState<string | null>(null);
	const [historyWindow, setHistoryWindow] = useState<QueueHistoryWindow>("24h");
	const [tasks, setTasks] = useState<AdminRealtimeTaskItem[] | null>(null);
	const [tasksTotal, setTasksTotal] = useState(0);
	const [tasksPage, setTasksPage] = useState(1);
	const [tasksError, setTasksError] = useState<string | null>(null);
	const [tasksLoading, setTasksLoading] = useState(true);
	const [windowStart] = useState(() =>
		new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString(),
	);
	const overviewRequestRef = useRef(0);
	const historyRequestRef = useRef(0);
	const tasksRequestRef = useRef(0);

	const load = useCallback(async () => {
		const requestId = overviewRequestRef.current + 1;
		overviewRequestRef.current = requestId;
		setLoading(true);
		try {
			const overview = await apiGetAdminJobsOverview();
			if (requestId !== overviewRequestRef.current) return;
			setQueue(overview.queues.find((entry) => entry.key === groupKey) ?? null);
			setError(null);
		} catch (err) {
			if (requestId !== overviewRequestRef.current) return;
			setError(err instanceof Error ? err.message : "队列读数不可用");
		} finally {
			if (requestId === overviewRequestRef.current) setLoading(false);
		}
	}, [groupKey]);

	const loadHistory = useCallback(async () => {
		// A 7d read is much slower than 24h: without this guard the older
		// response lands last and draws a week of samples under "24 小时".
		const requestId = historyRequestRef.current + 1;
		historyRequestRef.current = requestId;
		try {
			const res = await apiGetAdminJobsQueueHistory(historyWindow);
			if (requestId !== historyRequestRef.current) return;
			setHistory(
				res.samples.filter((sample) => sample.consumer_group === groupKey),
			);
			setHistoryError(null);
		} catch (err) {
			if (requestId !== historyRequestRef.current) return;
			setHistoryError(err instanceof Error ? err.message : "历史不可用");
		}
	}, [groupKey, historyWindow]);

	const loadTasks = useCallback(async () => {
		const requestId = tasksRequestRef.current + 1;
		tasksRequestRef.current = requestId;
		setTasksLoading(true);
		try {
			const res = await apiGetAdminRealtimeTasks(
				new URLSearchParams({
					status: "all",
					consumer_group: groupKey,
					// One fixed edge for the whole visit: recomputing it per page
					// moves the offset base and can repeat or skip a row.
					created_since: windowStart,
					page: String(tasksPage),
					page_size: String(TASK_PAGE_SIZE),
				}),
			);
			if (requestId !== tasksRequestRef.current) return;
			setTasks(res.items);
			setTasksTotal(res.total);
			setTasksError(null);
		} catch (err) {
			if (requestId !== tasksRequestRef.current) return;
			setTasksError(err instanceof Error ? err.message : "记录不可用");
		} finally {
			if (requestId === tasksRequestRef.current) setTasksLoading(false);
		}
	}, [groupKey, tasksPage, windowStart]);

	useEffect(() => {
		void load();
	}, [load]);

	useEffect(() => {
		void loadHistory();
	}, [loadHistory]);

	// Paging only refetches the list; the counters and history do not change.
	useEffect(() => {
		const pageCount = Math.max(1, Math.ceil(tasksTotal / TASK_PAGE_SIZE));
		if (tasksPage > pageCount) {
			setTasksPage(pageCount);
			return;
		}
		void loadTasks();
	}, [loadTasks, tasksPage, tasksTotal]);

	return (
		<AppShell
			header={<AdminHeader user={me.user} activeNav="jobs" />}
			notice={<VersionUpdateNotice />}
			footer={<AppMetaFooter />}
			mobileChrome
		>
			<div className="space-y-4" data-testid="queue-detail-page">
				<button
					type="button"
					onClick={onBack}
					className="text-muted-foreground hover:text-foreground inline-flex items-center gap-1 text-sm"
				>
					<ArrowLeft className="size-4" />
					返回任务中心
				</button>

				<Card>
					<CardHeader className="px-4 pb-3 sm:px-6">
						<div className="flex flex-wrap items-baseline justify-between gap-2">
							<div className="space-y-1">
								<CardTitle>{queue?.label ?? groupKey}</CardTitle>
								<CardDescription>
									该消费组的队列来源与计数；分段是打开页面时的即时值。
								</CardDescription>
							</div>
							<div className="flex items-center gap-3">
								<span className="text-muted-foreground text-[11px]">
									近 24h 失败 {queue?.failed_24h ?? "—"} · 最老等待{" "}
									{formatWait(queue?.oldest_wait_seconds ?? null)}
								</span>
								<Button
									type="button"
									variant="ghost"
									size="sm"
									className="h-7 px-2"
									onClick={() => {
										void load();
										void loadHistory();
										void loadTasks();
									}}
									aria-label="重新读取该队列"
								>
									<RefreshCw
										className={cn(
											"size-3.5",
											(loading || tasksLoading) && "animate-spin",
										)}
									/>
								</Button>
							</div>
						</div>
					</CardHeader>
					<CardContent className="space-y-4 px-4 pb-4 pt-0 sm:px-6">
						{error ? (
							<p className="text-muted-foreground text-sm">{error}</p>
						) : null}
						<SourceTable
							queue={queue}
							loading={loading}
							readFailed={error !== null}
							aggregate={groupKey === "total"}
						/>
					</CardContent>
				</Card>

				<Card>
					<CardHeader className="px-4 pb-3 sm:px-6">
						<div className="flex flex-wrap items-baseline justify-between gap-2">
							<CardTitle className="text-base">历史</CardTitle>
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
										onClick={() => setHistoryWindow(value)}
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
						</div>
					</CardHeader>
					<CardContent className="space-y-2 px-4 pb-4 pt-0 sm:px-6">
						<div data-queue-detail-chart="true">
							<HistoryChart
								samples={history ?? []}
								emptyLabel={
									historyError
										? "历史不可用"
										: history === null
											? "加载历史…"
											: "暂无采样"
								}
								cursor={null}
								onCursorChange={() => {}}
							/>
						</div>
					</CardContent>
				</Card>

				<Card>
					<CardHeader className="px-4 pb-3 sm:px-6">
						<div className="space-y-1">
							<CardTitle className="text-base">任务记录</CardTitle>
							<CardDescription>
								该消费组最近 24
								小时的任务，最新在前；失败与跳过保持原样，不做合并。
							</CardDescription>
						</div>
					</CardHeader>
					<CardContent className="px-4 pb-4 pt-0 sm:px-6">
						<TaskRecords
							tasks={tasks}
							error={tasksError}
							total={tasksTotal}
							page={tasksPage}
							pageCount={Math.max(1, Math.ceil(tasksTotal / TASK_PAGE_SIZE))}
							onPageChange={setTasksPage}
						/>
					</CardContent>
				</Card>
			</div>
		</AppShell>
	);
}
