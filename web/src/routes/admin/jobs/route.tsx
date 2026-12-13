import { createFileRoute, Outlet, useRouter } from "@tanstack/react-router";

import { JobQueuePanel } from "@/admin/JobQueuePanel";
import {
	type AdminJobsRouteState,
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
	return (
		<div className="space-y-4">
			<JobQueuePanel
				navigate={(next: AdminJobsRouteState) => {
					void router.navigate({ href: buildAdminJobsRouteUrl(next) });
				}}
			/>
			<Outlet />
		</div>
	);
}
