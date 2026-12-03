import { createLazyFileRoute, Navigate } from "@tanstack/react-router";

import { validateAdminJobsSearch } from "@/admin/jobsRouteState";

export const Route = createLazyFileRoute("/admin/jobs/translations")({
	component: AdminJobsTranslationsRouteComponent,
});

function AdminJobsTranslationsRouteComponent() {
	return (
		<Navigate
			to="/admin/jobs/ai-records"
			search={validateAdminJobsSearch({})}
			replace
		/>
	);
}
