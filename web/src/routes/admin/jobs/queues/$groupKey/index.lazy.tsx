import {
	createLazyFileRoute,
	getRouteApi,
	useRouter,
} from "@tanstack/react-router";

import { ADMIN_JOBS_BASE_PATH } from "@/admin/jobsRouteState";
import { useAuthBootstrap } from "@/auth/AuthBootstrap";
import { AdminJobsStartupSkeleton, AppBoot } from "@/pages/AppBoot";
import { QueueDetailPage } from "@/pages/QueueDetailPage";

import { useRequiredAdmin } from "../../../../-adminGuard";

const routeApi = getRouteApi("/admin/jobs/queues/$groupKey/");

export const Route = createLazyFileRoute("/admin/jobs/queues/$groupKey/")({
	component: AdminJobsQueueDetailRouteComponent,
});

function AdminJobsQueueDetailRouteComponent() {
	const { groupKey } = routeApi.useParams();
	const auth = useAuthBootstrap();
	const me = useRequiredAdmin();
	const router = useRouter();

	if (auth.isBootstrapping && auth.bootPresentation !== "live" && !me) {
		return <AppBoot />;
	}

	if (!me) {
		return null;
	}

	if (auth.isBootstrapping && auth.bootPresentation !== "live") {
		return <AdminJobsStartupSkeleton me={me} />;
	}

	return (
		<QueueDetailPage
			me={me}
			groupKey={groupKey}
			onBack={() => {
				void router.navigate({ href: ADMIN_JOBS_BASE_PATH });
			}}
		/>
	);
}
