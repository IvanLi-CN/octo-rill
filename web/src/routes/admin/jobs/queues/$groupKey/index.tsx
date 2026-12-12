import { createFileRoute } from "@tanstack/react-router";

import { AdminRoutePending } from "../../../-pending";

export const Route = createFileRoute("/admin/jobs/queues/$groupKey/")({
	validateSearch: () => ({}),
	pendingMs: 0,
	pendingMinMs: 200,
	pendingComponent: AdminJobsRoutePendingComponent,
});

function AdminJobsRoutePendingComponent() {
	return <AdminRoutePending variant="jobs" />;
}
