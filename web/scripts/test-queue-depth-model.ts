import type {
	AdminJobsQueueHistorySample,
	AdminJobsQueueSource,
	AdminJobsQueueView,
} from "../src/api";
import {
	QUEUE_SEGMENTS,
	buildHistoryPoints,
	buildQueueDetailPath,
	consumerGroupLabel,
	foldQueue,
	formatWait,
	nearestSampleIndex,
	rememberConsumerGroupLabels,
} from "../src/admin/queueDepthModel";

function assert(condition: unknown, message: string): asserts condition {
	if (!condition) {
		throw new Error(message);
	}
}

function source(
	patch: Partial<AdminJobsQueueSource> = {},
): AdminJobsQueueSource {
	return {
		source: "job_tasks",
		state: "ok",
		awaiting_plan: null,
		queued: 0,
		running: 0,
		awaiting_session: null,
		blocked: null,
		...patch,
	};
}

function view(sources: AdminJobsQueueSource[]): AdminJobsQueueView {
	return {
		key: "polish",
		label: "润色",
		oldest_wait_seconds: null,
		failed_24h: null,
		sources,
	};
}

function sample(
	at: string,
	patch: Partial<AdminJobsQueueHistorySample> = {},
): AdminJobsQueueHistorySample {
	return {
		bucket_start: at,
		consumer_group: "polish",
		awaiting_plan: null,
		queued: 0,
		running: 0,
		awaiting_session: null,
		blocked: null,
		failed_24h: null,
		oldest_wait_seconds: null,
		...patch,
	};
}

// An unavailable source is not a zero source: its numbers are unknown, so it
// must be counted and skipped rather than summed into the row.
const unavailableFold = foldQueue(
	view([
		source({ queued: 3, running: 1 }),
		source({ state: "unavailable", queued: 9 }),
	]),
);
assert(
	unavailableFold.unavailableSources === 1,
	"an unavailable source must be counted so the cell can say so",
);
assert(
	unavailableFold.totals.queued === 3,
	`an unavailable source must not be summed (got ${unavailableFold.totals.queued})`,
);

// A segment nobody reports is not measured: it stays inapplicable and the
// surface shows "未接入" instead of a zero.
const unmeasuredFold = foldQueue(view([source({ queued: 2, running: 1 })]));
assert(
	!unmeasuredFold.applicable.blocked,
	"blocked must not claim to be measured",
);
assert(
	!unmeasuredFold.applicable.awaiting_plan,
	"awaiting_plan must stay unmeasured",
);
assert(
	unmeasuredFold.applicable.queued && unmeasuredFold.applicable.running,
	"queued and running are always reported",
);
assert(
	unmeasuredFold.totals.blocked === 0,
	"an unmeasured segment totals zero",
);

// Once any source reports a segment, the ones that do not are a real zero for
// that source, so the segment is measured and the values add up.
const instrumentedFold = foldQueue(
	view([source({ blocked: 2 }), source({ blocked: null, queued: 1 })]),
);
assert(
	instrumentedFold.applicable.blocked,
	"one reporting source instruments the segment",
);
assert(
	instrumentedFold.totals.blocked === 2,
	`a non-reporting source contributes zero (got ${instrumentedFold.totals.blocked})`,
);
assert(instrumentedFold.totals.queued === 1, "other segments still sum");

// A curve for a segment no sample ever carried would claim the state was
// measured and empty; the chart must not draw it at all.
const reportedOnly = buildHistoryPoints([
	sample("2026-12-13T09:00:00Z", { queued: 3, running: 1 }),
	sample("2026-12-13T09:01:00Z", { queued: 4, running: 1 }),
]);
const drawnStates = reportedOnly.segments.map((segment) => segment.state);
assert(
	drawnStates.join(",") === "queued,running",
	`only reported segments are drawn (got ${drawnStates.join(",")})`,
);
const declarationOrder = QUEUE_SEGMENTS.map((segment) => segment.state).filter(
	(state) => drawnStates.includes(state),
);
assert(
	drawnStates.join(",") === declarationOrder.join(","),
	"segments keep the declaration order every surface renders them in",
);

// A gap in one sample is a gap, not a drop to zero: a null must not become a
// point at 0 or a line that says the queue emptied.
const gapped = buildHistoryPoints([
	sample("2026-12-13T09:00:00Z", { queued: 3, blocked: 2 }),
	sample("2026-12-13T09:01:00Z", { queued: 3, blocked: null }),
]);
assert(
	gapped.segments.some((segment) => segment.state === "blocked"),
	"a segment reported once is still drawn",
);
assert(gapped.points[0].blocked === 2, "the reported sample keeps its value");
assert(
	gapped.points[1].blocked === undefined,
	`an unreported sample leaves a gap, not a zero (got ${String(gapped.points[1].blocked)})`,
);

// The shared cursor resolves inside each chart's own series. A group that
// skipped a minute must not shift its curve against the others, which is what
// happens when one flat index is used for every chart.
const denseTimestamps = [
	new Date("2026-12-13T09:00:00Z").getTime(),
	new Date("2026-12-13T09:01:00Z").getTime(),
	new Date("2026-12-13T09:02:00Z").getTime(),
];
const sparseTimestamps = [denseTimestamps[0], denseTimestamps[2]];
const hoveredAt = denseTimestamps[1];

assert(
	nearestSampleIndex([], hoveredAt) === null,
	"an empty chart has no cursor",
);
assert(
	nearestSampleIndex(denseTimestamps, hoveredAt) === 1,
	"the chart with a sample at that minute points at it",
);
const sparseIndex = nearestSampleIndex(sparseTimestamps, hoveredAt);
assert(sparseIndex !== null, "the sparse chart still resolves a cursor");
assert(
	sparseIndex < sparseTimestamps.length,
	"the index must address this chart's own points",
);
const sparseResolved = sparseTimestamps[sparseIndex];
assert(
	Math.abs(sparseResolved - hoveredAt) <=
		Math.abs(sparseTimestamps[0] - hoveredAt) &&
		Math.abs(sparseResolved - hoveredAt) <=
			Math.abs(sparseTimestamps[1] - hoveredAt),
	"the sparse chart picks its nearest own sample",
);

// Waits are read at a glance; an unknown wait is a dash, never 0.
assert(formatWait(null) === "—", "an unknown wait renders as a dash");
assert(formatWait(0) === "0 秒", "a zero wait is a real value");
assert(formatWait(59) === "59 秒", "seconds under a minute stay seconds");
assert(formatWait(60) === "1 分", "a minute is a minute");
assert(formatWait(3599) === "59 分", "under an hour stays minutes");
assert(formatWait(3600) === "1 小时", "an exact hour drops the minutes");
assert(formatWait(3660) === "1 小时 1 分", "remainder minutes are kept");
assert(formatWait(7200) === "2 小时", "whole hours carry no remainder");

// A drill-down target must survive group keys with characters a path cannot
// carry verbatim.
assert(
	buildQueueDetailPath("star") === "/admin/jobs/queues/star",
	"a plain key is used as-is",
);
assert(
	buildQueueDetailPath("a b") === "/admin/jobs/queues/a%20b",
	"a key with a space is encoded",
);

// The drill-down list names a group it was handed by the URL, which may arrive
// before the overview has ever been read.
assert(
	consumerGroupLabel("never-seen") === "never-seen",
	"an unknown key falls back to itself instead of rendering blank",
);
rememberConsumerGroupLabels([view([])]);
assert(
	consumerGroupLabel("polish") === "润色",
	"a label the overview reported is reused",
);

console.log("queue depth model checks passed");
