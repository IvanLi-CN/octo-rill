import { AlertTriangle } from "lucide-react";

import type { GitHubConnectionResponse } from "@/api";
import { Button } from "@/components/ui/button";
import {
	GITHUB_AUTH_INVALID_NOTICE_MESSAGE,
	startGitHubReauthorization,
} from "@/dashboard/githubAuth";
import { InternalLink } from "@/lib/internalNavigation";
import { buildSettingsHref, buildSettingsSearch } from "@/settings/routeState";

export function GitHubAuthInvalidNotice(props: {
	connections: GitHubConnectionResponse[];
}) {
	const refusedConnections = props.connections.filter(
		(connection) => connection.auth_invalid_at,
	);
	if (refusedConnections.length === 0) {
		return null;
	}

	return (
		<div
			className="border-b border-amber-200/70 bg-amber-50/80 dark:border-amber-500/25 dark:bg-amber-500/10"
			data-dashboard-github-auth-notice="true"
			role="status"
		>
			<div
				className="mx-auto flex max-w-6xl flex-col gap-2 px-4 py-2.5 sm:flex-row sm:flex-wrap sm:items-center sm:gap-x-3 sm:px-6 sm:py-2"
				data-dashboard-github-auth-notice-content="true"
			>
				<div className="flex min-w-0 flex-1 items-start gap-2.5 sm:items-center">
					<AlertTriangle
						aria-hidden="true"
						className="mt-0.5 size-4 shrink-0 text-amber-700 dark:text-amber-300 sm:mt-0"
					/>
					<p className="min-w-0 text-[13px] leading-5 text-amber-950/85 dark:text-amber-100/90 sm:text-sm">
						{GITHUB_AUTH_INVALID_NOTICE_MESSAGE}
					</p>
				</div>
				<div className="flex shrink-0 flex-wrap items-center gap-2 sm:flex-nowrap">
					<Button
						type="button"
						variant="outline"
						size="sm"
						className="relative h-7 border-amber-300/70 bg-amber-100/70 px-2.5 text-xs text-amber-950 hover:bg-amber-100 hover:text-amber-950 dark:border-amber-400/30 dark:bg-amber-500/10 dark:text-amber-50 dark:hover:bg-amber-500/20 dark:hover:text-amber-50"
						data-dashboard-github-reauth-action="true"
						onClick={startGitHubReauthorization}
					>
						重新授权 GitHub
					</Button>
					<InternalLink
						href={buildSettingsHref("github-accounts")}
						to="/settings"
						search={buildSettingsSearch("github-accounts")}
						className="inline-flex h-7 items-center whitespace-nowrap rounded-md px-2 text-xs font-medium text-amber-950 underline-offset-4 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:text-amber-50"
						data-dashboard-github-settings-link="true"
					>
						设置 → GitHub 账号
					</InternalLink>
				</div>
			</div>
		</div>
	);
}
