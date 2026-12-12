import type { AdminJobsQueueHistorySample, AdminJobsQueueView } from "@/api";

/** The five queue-depth segments, in the order every surface renders them. */
export type QueueSegmentState =
	| "awaiting_plan"
	| "queued"
	| "running"
	| "awaiting_session"
	| "blocked";

export type SegmentSpec = {
	state: QueueSegmentState;
	label: string;
	barClass: string;
	dotClass: string;
	/** History series colour, matched to the segment bar. */
	stroke: string;
};

export const QUEUE_SEGMENTS: SegmentSpec[] = [
	{
		state: "awaiting_plan",
		label: "待编排",
		barClass: "bg-muted-foreground/40",
		dotClass: "bg-muted-foreground/60",
		stroke: "#78716c",
	},
	{
		state: "queued",
		label: "待派发",
		barClass: "bg-amber-500",
		dotClass: "bg-amber-500",
		stroke: "#f59e0b",
	},
	{
		state: "running",
		label: "执行中",
		barClass: "bg-sky-500",
		dotClass: "bg-sky-500",
		stroke: "#0ea5e9",
	},
	{
		state: "awaiting_session",
		label: "等待会话",
		barClass: "bg-violet-500",
		dotClass: "bg-violet-500",
		stroke: "#8b5cf6",
	},
	{
		state: "blocked",
		label: "阻塞",
		barClass: "bg-red-500",
		dotClass: "bg-red-500",
		stroke: "#ef4444",
	},
];

export type RowTotals = Record<QueueSegmentState, number>;

export type Applicable = Record<QueueSegmentState, boolean>;

export type FoldedQueue = {
	totals: RowTotals;
	applicable: Applicable;
	unavailableSources: number;
};

/** The aggregate row's key in queue samples and in the overview grid. */
export const QUEUE_TOTAL_KEY = "total";

/**
 * Labels for the consumer groups the overview has already reported.
 *
 * Labels are server-owned; the list below the panel shows the group a
 * drill-down selected and must not refetch the overview just to name it.
 */
const consumerGroupLabels = new Map<string, string>();

export function rememberConsumerGroupLabels(queues: AdminJobsQueueView[]) {
	for (const queue of queues) {
		consumerGroupLabels.set(queue.key, queue.label);
	}
}

export function consumerGroupLabel(key: string): string {
	return consumerGroupLabels.get(key) ?? key;
}

/** One consumer group's own page: its sources, counters and history. */
export function buildQueueDetailPath(groupKey: string): string {
	return `/admin/jobs/queues/${encodeURIComponent(groupKey)}`;
}

export type QueueHistoryWindow = "24h" | "7d";

export const EMPTY_TOTALS: RowTotals = {
	awaiting_plan: 0,
	queued: 0,
	running: 0,
	awaiting_session: 0,
	blocked: 0,
};

export const EMPTY_APPLICABLE: Applicable = {
	awaiting_plan: false,
	queued: false,
	running: false,
	awaiting_session: false,
	blocked: false,
};

/**
 * Sum a group's sources into one row.
 *
 * Sources are displayed separately; a segment only claims to be "applicable"
 * when some healthy source actually reports it. A source the server marked
 * unavailable is counted, never summed as zero.
 */
export function foldQueue(queue: AdminJobsQueueView): FoldedQueue {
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

export function formatWait(seconds: number | null): string {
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

export type HistoryPoint = { at: number; label: string } & Partial<RowTotals>;

const HISTORY_TIME_FORMATTER = new Intl.DateTimeFormat(undefined, {
	month: "2-digit",
	day: "2-digit",
	hour: "2-digit",
	minute: "2-digit",
	hour12: false,
});

/**
 * Turn stored samples into chart rows.
 *
 * A segment nobody ever reported is not drawn at all: a flat zero line would
 * claim the state was measured and empty, while the group simply has no source
 * producing it yet.
 */
export function sampleTimestamps(
	samples: AdminJobsQueueHistorySample[],
): number[] {
	return samples.map((sample) => new Date(sample.bucket_start).getTime());
}

/**
 * The hovered sample bucket, shared by every chart on the panel.
 *
 * The charts are compared column by column, so they all read one instant. The
 * bucket comes from the sampled timestamps rather than the per-chart row index:
 * a group that had no sample in some minute must not shift its own curve
 * against the others.
 */
export function nearestSampleIndex(
	timestamps: number[],
	at: number,
): number | null {
	if (timestamps.length === 0) {
		return null;
	}
	let best = 0;
	let bestDistance = Number.POSITIVE_INFINITY;
	for (let index = 0; index < timestamps.length; index += 1) {
		const distance = Math.abs(timestamps[index] - at);
		if (distance < bestDistance) {
			best = index;
			bestDistance = distance;
		}
	}
	return best;
}

export function buildHistoryPoints(samples: AdminJobsQueueHistorySample[]): {
	points: HistoryPoint[];
	segments: SegmentSpec[];
} {
	const seen = new Set<QueueSegmentState>();
	const points = samples.map((sample) => {
		const point: HistoryPoint = {
			at: new Date(sample.bucket_start).getTime(),
			label: HISTORY_TIME_FORMATTER.format(new Date(sample.bucket_start)),
		};
		for (const segment of QUEUE_SEGMENTS) {
			const value = sample[segment.state];
			if (value === null) {
				continue;
			}
			seen.add(segment.state);
			point[segment.state] = value;
		}
		return point;
	});
	return {
		points,
		segments: QUEUE_SEGMENTS.filter((segment) => seen.has(segment.state)),
	};
}
