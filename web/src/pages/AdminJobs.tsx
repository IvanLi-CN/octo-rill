import { JobManagement } from "@/admin/JobManagement";
import type { AdminJobsRouteState } from "@/admin/jobsRouteState";
import type { MeResponse } from "@/api";

export function AdminJobs(props: {
	me: MeResponse;
	routeState?: AdminJobsRouteState;
	onNavigateRoute?: (
		nextRoute: AdminJobsRouteState,
		options?: {
			replace?: boolean;
			resetScroll?: boolean;
		},
	) => void;
	taskIntervalSettingsDialogDefaultOpen?: boolean;
	subscriptionSyncSettingsDialogDefaultOpen?: boolean;
	starSyncSettingsDialogDefaultOpen?: boolean;
	syncSettingsHelpTooltip?: "dialog" | "freshness" | "duration";
}) {
	const {
		me,
		routeState,
		onNavigateRoute,
		taskIntervalSettingsDialogDefaultOpen,
		subscriptionSyncSettingsDialogDefaultOpen,
		starSyncSettingsDialogDefaultOpen,
		syncSettingsHelpTooltip,
	} = props;

	return (
		<JobManagement
			currentUserId={me.user.id}
			routeState={routeState}
			onNavigateRoute={onNavigateRoute}
			taskIntervalSettingsDialogDefaultOpen={
				taskIntervalSettingsDialogDefaultOpen
			}
			subscriptionSyncSettingsDialogDefaultOpen={
				subscriptionSyncSettingsDialogDefaultOpen
			}
			starSyncSettingsDialogDefaultOpen={starSyncSettingsDialogDefaultOpen}
			syncSettingsHelpTooltip={syncSettingsHelpTooltip}
		/>
	);
}
