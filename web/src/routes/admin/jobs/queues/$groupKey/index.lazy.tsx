import {
	createLazyFileRoute,
	getRouteApi,
	useRouter,
} from "@tanstack/react-router";

import { ADMIN_JOBS_BASE_PATH } from "@/admin/jobsRouteState";
import { QueueDetailPage } from "@/pages/QueueDetailPage";

const routeApi = getRouteApi("/admin/jobs/queues/$groupKey/");

export const Route = createLazyFileRoute("/admin/jobs/queues/$groupKey/")({
	component: AdminJobsQueueDetailRouteComponent,
});

function AdminJobsQueueDetailRouteComponent() {
	const { groupKey } = routeApi.useParams();
	const router = useRouter();

	// The jobs layout owns the admin shell and the boot gate, so this page only
	// renders its own content.
	return (
		<QueueDetailPage
			groupKey={groupKey}
			onBack={() => {
				void router.navigate({ href: ADMIN_JOBS_BASE_PATH });
			}}
		/>
	);
}
