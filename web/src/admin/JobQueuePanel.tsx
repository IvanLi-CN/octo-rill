import { useCallback, useEffect, useRef, useState } from "react";

import {
	type AdminJobsOverviewResponse,
	type AdminJobsQueueHistoryResponse,
	type AdminJobsQueueView,
	apiGetAdminJobsOverview,
	apiGetAdminJobsQueueHistory,
} from "@/api";
import { JobQueueOverview } from "@/admin/JobQueueOverview";
import {
	DEFAULT_AI_RECORD_ROUTE_FILTERS,
	type AdminJobsPrimaryTab,
	type AdminJobsRouteState,
} from "@/admin/jobsRouteState";
import {
	type QueueHistoryWindow,
	type QueueSegmentState,
	rememberConsumerGroupLabels,
} from "@/admin/queueDepthModel";

/** How long a cached overview stays warm when the panel mounts again. */
const OVERVIEW_FRESH_MS = 15_000;

/**
 * The queue depth panel, owned by the job center page rather than by the tabbed
 * body.
 *
 * Switching a tab only changes which list is shown; the queue depth above it
 * describes the whole job center and does not depend on the tab. Keeping this
 * outside the tabbed subtree is what stops a tab switch from reloading the six
 * charts.
 */
export function JobQueuePanel({
	navigate,
}: {
	navigate: (next: AdminJobsRouteState) => void;
}) {
	const [overview, setOverview] = useState<AdminJobsOverviewResponse | null>(
		null,
	);
	const [loading, setLoading] = useState(false);
	const [history, setHistory] = useState<AdminJobsQueueHistoryResponse | null>(
		null,
	);
	const [historyWindow, setHistoryWindow] = useState<QueueHistoryWindow>("24h");
	const [historyLoading, setHistoryLoading] = useState(false);
	const [historyError, setHistoryError] = useState<string | null>(null);
	const overviewRequestRef = useRef(0);
	const historyRequestRef = useRef(0);
	const loadedAtRef = useRef(0);

	const loadOverview = useCallback(
		async (options?: { background?: boolean }) => {
			const requestId = overviewRequestRef.current + 1;
			overviewRequestRef.current = requestId;
			if (!options?.background) setLoading(true);
			try {
				const res = await apiGetAdminJobsOverview();
				if (requestId !== overviewRequestRef.current) return;
				rememberConsumerGroupLabels(res.queues);
				setOverview(res);
				loadedAtRef.current = Date.now();
			} catch {
				// The panel keeps the last reading; a transient failure must not blank
				// the grid and hide the numbers an operator is watching.
			} finally {
				if (requestId === overviewRequestRef.current) setLoading(false);
			}
		},
		[],
	);

	const loadHistory = useCallback(async (window: QueueHistoryWindow) => {
		const requestId = historyRequestRef.current + 1;
		historyRequestRef.current = requestId;
		setHistoryLoading(true);
		setHistoryError(null);
		try {
			const res = await apiGetAdminJobsQueueHistory(window);
			if (requestId !== historyRequestRef.current) return;
			setHistory(res);
		} catch (err) {
			if (requestId !== historyRequestRef.current) return;
			setHistoryError(err instanceof Error ? err.message : "历史不可用");
		} finally {
			if (requestId === historyRequestRef.current) setHistoryLoading(false);
		}
	}, []);

	useEffect(() => {
		// A returning visit inside the freshness window reuses the reading it
		// already showed instead of flashing a reload.
		const warm = Date.now() - loadedAtRef.current < OVERVIEW_FRESH_MS;
		void loadOverview({ background: warm && overview !== null });
	}, [loadOverview]);

	useEffect(() => {
		void loadHistory(historyWindow);
	}, [loadHistory, historyWindow]);

	const onDrilldown = useCallback(
		(groupKey: string, segment: QueueSegmentState) => {
			// Provider and configuration blocks live in the content work items, not
			// in the job list: that segment opens the content tab with its own
			// polish-status filter instead of an empty task filter.
			if (segment === "blocked" && groupKey === "polish") {
				navigate({
					primaryTab: "ai_records",
					taskDrawerRoute: null,
					drawerFromTab: null,
					aiRecordFilters: {
						...DEFAULT_AI_RECORD_ROUTE_FILTERS,
						polishStatus: ["blocked_config", "deferred_provider"],
					},
				});
				return;
			}
			// Every segment stays navigable: the waiting state is a real task
			// status, a block outside the content ledger shows as failed work,
			// and the planning backlog has no task row yet, so it opens the
			// group's list unfiltered.
			const status =
				segment === "blocked"
					? "failed"
					: segment === "awaiting_plan"
						? "all"
						: segment;
			navigate({
				primaryTab: "realtime" satisfies AdminJobsPrimaryTab,
				taskDrawerRoute: null,
				drawerFromTab: null,
				realtimeFilters: {
					status,
					consumerGroup: groupKey,
				},
			});
		},
		[navigate],
	);

	const queues: AdminJobsQueueView[] | null = overview?.queues ?? null;

	return (
		<JobQueueOverview
			queues={queues}
			history={history?.samples ?? null}
			historyWindow={historyWindow}
			historyLoading={historyLoading}
			historyError={historyError}
			historyGeneratedAt={history?.generated_at ?? null}
			onWindowChange={setHistoryWindow}
			onRefresh={() => {
				void loadOverview({ background: true });
				void loadHistory(historyWindow);
			}}
			loading={loading}
			onDrilldown={onDrilldown}
		/>
	);
}
