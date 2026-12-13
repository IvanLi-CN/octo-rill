import {
	createFileRoute,
	Outlet,
	useRouter,
	useRouterState,
} from "@tanstack/react-router";

import { JobQueuePanel } from "@/admin/JobQueuePanel";
import {
	type AdminJobsRouteState,
	ADMIN_JOBS_BASE_PATH,
	ADMIN_JOBS_AI_RECORDS_PATH,
	buildAdminJobsRouteUrl,
} from "@/admin/jobsRouteState";

export const Route = createFileRoute("/admin/jobs")({
	component: AdminJobsLayout,
});

/**
 * The layout every job-center tab renders under.
 *
 * The queue depth lives here rather than inside a tab page: each tab is its own
 * route with its own pathname, so anything rendered by a tab page remounts on
 * every tab switch. Depth describes the whole job center and must survive that.
 */
function AdminJobsLayout() {
	const router = useRouter();
	const pathname = useRouterState({
		select: (state) => state.location.pathname,
	});
	// Depth describes the job center's own queues. The AI record browser and the
	// per-group detail pages are read-only views reached from it, so they keep
	// their own header instead of repeating the whole overview.
	const showsQueueDepth =
		!pathname.startsWith(ADMIN_JOBS_AI_RECORDS_PATH) &&
		!pathname.startsWith(`${ADMIN_JOBS_BASE_PATH}/queues`);

	return (
		<div className="space-y-4">
			{showsQueueDepth ? (
				<JobQueuePanel
					navigate={(next: AdminJobsRouteState) => {
						void router.navigate({ href: buildAdminJobsRouteUrl(next) });
					}}
				/>
			) : null}
			<Outlet />
		</div>
	);
}
