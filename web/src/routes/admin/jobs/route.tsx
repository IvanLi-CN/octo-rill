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
import { useAuthBootstrap } from "@/auth/AuthBootstrap";
import { AdminHeader } from "@/layout/AdminHeader";
import { AppMetaFooter } from "@/layout/AppMetaFooter";
import { AppShell } from "@/layout/AppShell";
import { VersionUpdateNotice } from "@/layout/VersionUpdateNotice";
import { AdminJobsStartupSkeleton, AppBoot } from "@/pages/AppBoot";

import { useRequiredAdmin } from "../../-adminGuard";

export const Route = createFileRoute("/admin/jobs")({
	component: AdminJobsLayout,
});

/**
 * The shell every job-center page renders inside, plus the queue depth above it.
 *
 * Both belong to the layout, not to a tab page. Each tab is its own route with
 * its own pathname, so anything a tab page renders remounts on every switch;
 * depth describes the whole job center and must survive that. The shell sits
 * here for the same reason, and because the depth panel belongs inside it.
 */
function AdminJobsLayout() {
	const router = useRouter();
	const pathname = useRouterState({
		select: (state) => state.location.pathname,
	});
	const auth = useAuthBootstrap();
	const me = useRequiredAdmin();
	const isBooting = auth.isBootstrapping && auth.bootPresentation !== "live";

	if (isBooting && !me) {
		return <AppBoot />;
	}

	if (!me) {
		return null;
	}

	if (isBooting) {
		return <AdminJobsStartupSkeleton me={me} />;
	}

	// Depth describes the job center's own queues. The AI record browser and the
	// per-group detail pages are read-only views reached from it, so they keep
	// the shell but not the overview.
	const showsQueueDepth =
		!pathname.startsWith(ADMIN_JOBS_AI_RECORDS_PATH) &&
		!pathname.startsWith(`${ADMIN_JOBS_BASE_PATH}/queues`);

	return (
		<AppShell
			header={<AdminHeader user={me.user} activeNav="jobs" />}
			notice={<VersionUpdateNotice />}
			footer={<AppMetaFooter />}
			mobileChrome
		>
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
		</AppShell>
	);
}
