import type { AdminUserItem } from "@/admin/UserManagement";
import type {
	AdminJobsOverviewResponse,
	AdminJobsQueueHistoryResponse,
	AdminJobsQueueHistorySample,
	AdminLlmCallDetailResponse,
	AdminLlmCallItem,
	AdminLlmActivityResponse,
	AdminRealtimeTaskDetailResponse,
	AdminRealtimeTaskItem,
	AdminSubscriptionRunItem,
	AdminTaskDiagnostics,
	AdminUserProfileResponse,
	AdminRepoGovernanceListResponse,
	AdminRepoGovernanceOverviewResponse,
	AnnouncementDetailResponse,
	ApiKeySummary,
	AuthBindContextResponse,
	FollowingReposResponse,
	PersonalReposResponse,
	GitHubConnectionResponse,
	MeLinuxDoResponse,
	MeProfileResponse,
	MeResponse,
	PasskeySummary,
	PublicReleaseListResponse,
	ReactionTokenStatusResponse,
	ReleaseDetailResponse,
	RepoPublicReleasePublicationStatusResponse,
	WebhookPushRepoStatus,
	WebhookPushSettingsResponse,
} from "@/api";
import type { FeedItem, FeedResponse } from "@/feed/types";
import type { RepoVisual } from "@/lib/repoVisual";
import type { NotificationItem } from "@/sidebar/InboxQuickList";
import type { BriefItem } from "@/sidebar/ReleaseDailyCard";
import type {
	DemoGitHubConnectionHealth,
	DemoJobsModel,
	DemoModel,
	DemoPersonaId,
	DemoPublicationState,
	DemoSceneId,
	DemoWebhookScenario,
} from "@/demo/types";

function svgAvatarDataUrl(
	label: string,
	background: string,
	foreground = "#ffffff",
) {
	return `data:image/svg+xml;utf8,${encodeURIComponent(
		`<svg xmlns="http://www.w3.org/2000/svg" width="240" height="240" viewBox="0 0 240 240"><rect width="240" height="240" rx="120" fill="${background}"/><text x="120" y="137" font-family="ui-sans-serif, system-ui, sans-serif" font-size="76" font-weight="700" letter-spacing="-2" text-anchor="middle" fill="${foreground}">${label}</text></svg>`,
	)}`;
}

function buildRepoVisual(ownerLabel: string, color: string): RepoVisual {
	return {
		owner_avatar_url: svgAvatarDataUrl(ownerLabel, color),
		open_graph_image_url: null,
		uses_custom_open_graph_image: false,
	};
}

const NOW = "2026-07-08T10:30:00+08:00";
const USER_ID = "demo-user-01";
const ADMIN_USER_ID = "demo-admin-01";
const OWNER_SCOPE = { owner: "octo-demo", repo: "release-lab" } as const;
const OWNER_REPO_FULL_NAME = `${OWNER_SCOPE.owner}/${OWNER_SCOPE.repo}`;
const OWNER_REPO_VISUAL = buildRepoVisual("OR", "#0f4c81");
export const DEMO_OWNER_RELEASE_ID = "release-owner-1";
const DOCS_SCOPE = { owner: "octo-demo", repo: "docs-hub" } as const;
const DOCS_REPO_FULL_NAME = `${DOCS_SCOPE.owner}/${DOCS_SCOPE.repo}`;
const DOCS_REPO_VISUAL = buildRepoVisual("DS", "#0f766e");
const DEMO_API_KEY_FIELD = ["api", "key"].join("_") as "api_key";
const DEMO_API_KEY_VALUE = [
	"orill",
	"demo",
	"key",
	"not",
	"real",
	"plaintext",
].join("_");

function buildMe(
	personaId: DemoPersonaId,
	includeOwnReleases: boolean,
	accountStatus: "enabled" | "paused" = "enabled",
): MeResponse | null {
	if (personaId === "guest") {
		return null;
	}

	const isAdmin = personaId === "admin";

	return {
		user: {
			id: isAdmin ? ADMIN_USER_ID : USER_ID,
			github_user_id: isAdmin ? 1 : 2,
			login: isAdmin ? "octo-admin" : "octo-member",
			name: isAdmin ? "Octo Admin" : "Octo Member",
			avatar_url: svgAvatarDataUrl(
				isAdmin ? "AD" : "ME",
				isAdmin ? "#9f1239" : "#1d4ed8",
			),
			email: isAdmin ? "admin@octo.demo" : "member@octo.demo",
			is_admin: isAdmin,
			account_status: accountStatus,
			paused_at:
				accountStatus === "paused" ? "2026-06-08T03:15:00+08:00" : null,
		},
		access_sync: {
			task_id: null,
			task_type: null,
			event_path: null,
			reason: "none",
		},
		dashboard: {
			daily_boundary_local: "00:00",
			daily_boundary_time_zone: "Asia/Shanghai",
			daily_boundary_utc_offset_minutes: 480,
			include_own_releases: includeOwnReleases,
		},
	};
}

function buildProfile(
	me: MeResponse | null,
	includeOwnReleases: boolean,
): MeProfileResponse {
	return {
		user_id: me?.user.id ?? USER_ID,
		daily_brief_schedule_local_time: "06:00",
		daily_brief_time_zone: "Asia/Shanghai",
		include_own_releases: includeOwnReleases,
		last_active_at: "2026-07-08T09:58:00+08:00",
	};
}

function buildGitHubConnections(
	health: DemoGitHubConnectionHealth,
): GitHubConnectionResponse[] {
	const refused = health === "auth-invalid";
	return [
		{
			id: "gh-primary",
			github_user_id: 2,
			login: "octo-demo-owner",
			name: "Octo Demo Owner",
			avatar_url: svgAvatarDataUrl("IV", "#111827"),
			email: "owner@octo.demo",
			scopes: "read:user,user:email,notifications,public_repo",
			linked_at: "2026-07-06T09:12:00+08:00",
			updated_at: "2026-07-08T09:30:00+08:00",
			auth_invalid_at: refused ? "2026-07-09T10:20:00+08:00" : null,
			auth_error: refused
				? "GitHub notifications returned HTTP 401 Unauthorized"
				: null,
		},
		{
			id: "gh-ops",
			github_user_id: 5,
			login: "octo-ops",
			name: "Octo Ops",
			avatar_url: svgAvatarDataUrl("OP", "#0f766e"),
			email: "ops@octo.demo",
			scopes: "read:user,user:email,notifications,public_repo",
			linked_at: "2026-07-05T08:30:00+08:00",
			updated_at: "2026-07-08T09:31:00+08:00",
			auth_invalid_at: null,
			auth_error: null,
		},
	];
}

function buildLinuxDo(): MeLinuxDoResponse {
	return {
		available: true,
		connection: {
			linuxdo_user_id: 9527,
			username: "octo-linuxdo",
			name: "Octo LinuxDO",
			avatar_url: svgAvatarDataUrl("LD", "#ca8a04"),
			trust_level: 3,
			active: true,
			silenced: false,
			linked_at: "2026-07-05T15:00:00+08:00",
			updated_at: "2026-07-08T08:40:00+08:00",
		},
	};
}

function buildPasskeys(): PasskeySummary[] {
	return [
		{
			id: "passkey-macbook",
			label: "MacBook Pro Touch ID",
			created_at: "2026-07-03T18:00:00+08:00",
			last_used_at: "2026-07-08T09:00:00+08:00",
		},
		{
			id: "passkey-yubikey",
			label: "YubiKey 5C NFC",
			created_at: "2026-07-02T20:00:00+08:00",
			last_used_at: null,
		},
	];
}

function buildApiKeys(): ApiKeySummary[] {
	return [
		{
			id: "api-key-demo-1",
			name: "Demo automation",
			[DEMO_API_KEY_FIELD]: DEMO_API_KEY_VALUE,
			masked_key: "orill_demo_key...ckup",
			created_at: "2026-07-01T10:00:00+08:00",
			last_used_at: "2026-07-08T09:25:00+08:00",
		},
	];
}

function buildReactionToken(): ReactionTokenStatusResponse {
	return {
		configured: true,
		masked_token: "demo_pat_token_xxxxxxxx",
		owner: {
			github_connection_id: "gh-primary",
			github_user_id: 2,
			login: "octo-demo-owner",
		},
		check: {
			state: "valid",
			message: "PAT 可用",
			checked_at: "2026-07-08T09:12:00+08:00",
		},
	};
}

function buildWebhookPushSettings(
	includeOwnReleases: boolean,
	scenario: DemoWebhookScenario = includeOwnReleases
		? "waiting-registration"
		: "deleted",
): WebhookPushSettingsResponse {
	const nonActionableStatuses = new Set([
		"archived",
		"pat_scope_excluded",
		"out_of_scope",
	]);
	const needsAttention = (repo: WebhookPushRepoStatus) =>
		!nonActionableStatuses.has(repo.status) &&
		(Boolean(repo.error_message) ||
			[
				"missing",
				"error",
				"conflict",
				"permission_paused",
				"waiting_registration",
				"registering",
				"processing",
				"delete_pending",
			].includes(repo.status));
	const desiredState =
		scenario === "paused-retained"
			? "paused"
			: scenario === "deleted" || scenario === "delete-pending"
				? "deleted"
				: "enabled";
	const checkedAt = "2026-07-08T09:45:00+08:00";
	const registeredAt = "2026-07-07T18:20:00+08:00";
	const baseRepo = (
		repoId: number,
		ownerLogin: string,
		repoName: string,
	): WebhookPushRepoStatus => ({
		repo_id: repoId,
		owner_login: ownerLogin,
		repo_name: repoName,
		repo_full_name: `${ownerLogin}/${repoName}`,
		is_private: false,
		hook_id: null,
		status: "waiting_registration",
		error_kind: null,
		error_message: null,
		permission_paused: false,
		last_checked_at: null,
		last_registered_at: null,
	});
	const repos = [baseRepo(7001, "octo-demo-owner", "release-lab")];
	let operation: WebhookPushSettingsResponse["operation"] = null;
	let lastCompletedCheckAt: string | null = null;
	let lastOperationFailure: WebhookPushSettingsResponse["last_operation_failure"] =
		null;

	const markRegistered = (
		repo: WebhookPushRepoStatus,
		hookId: number,
	): WebhookPushRepoStatus => ({
		...repo,
		hook_id: hookId,
		status: "registered",
		last_checked_at: checkedAt,
		last_registered_at: registeredAt,
	});

	switch (scenario) {
		case "registering":
			repos[0] = { ...repos[0], status: "registering" };
			operation = {
				task_id: "demo-webhook-registering",
				status: "running",
				operation: "reconcile",
				available_at: null,
			};
			break;
		case "healthy-registered":
			repos[0] = markRegistered(repos[0], 91001);
			lastCompletedCheckAt = checkedAt;
			break;
		case "paused-retained":
			repos[0] = markRegistered(repos[0], 91001);
			lastCompletedCheckAt = checkedAt;
			break;
		case "permission-paused":
			repos[0] = {
				...repos[0],
				hook_id: 91001,
				status: "permission_paused",
				permission_paused: true,
				error_kind: "permission",
				error_message: "当前 classic PAT 缺少 repo 或 public_repo 权限。",
			};
			break;
		case "archived-error":
			repos[0] = {
				...repos[0],
				hook_id: 91001,
				status: "archived",
				error_kind: "archived",
				error_message: "GitHub 已将此仓库归档，归档状态下不能修改 Webhook。",
			};
			break;
		case "pat-scope-excluded":
			repos[0] = {
				...repos[0],
				is_private: true,
				status: "pat_scope_excluded",
				error_kind: "pat_scope_excluded",
				error_message:
					"当前 classic PAT 不包含 repo 权限，暂不请求此私有仓库的 Webhook。",
			};
			break;
		case "out-of-scope":
			repos[0] = {
				...repos[0],
				owner_login: "previous-owner",
				repo_full_name: "previous-owner/release-lab",
				hook_id: 91002,
				status: "out_of_scope",
				error_kind: "out_of_scope",
				error_message: "此仓库已不属于当前 PAT owner，已停止接收 Release。",
			};
			break;
		case "temporary-error":
			repos[0] = {
				...repos[0],
				status: "error",
				error_kind: "github_rate_limit",
				error_message: "GitHub 暂时限流，稍后可再次检查并修复。",
			};
			lastOperationFailure = {
				task_id: "demo-webhook-temporary-error",
				operation: "reconcile",
				error_message: "GitHub 暂时限流，自动重试已耗尽。",
				failed_at: checkedAt,
				retry_count: 3,
			};
			break;
		case "delete-pending":
			repos[0] = { ...repos[0], hook_id: 91001, status: "delete_pending" };
			operation = {
				task_id: "demo-webhook-delete-pending",
				status: "queued",
				operation: "reconcile",
				available_at: "2026-07-08T10:35:00+08:00",
			};
			break;
		case "multi-owner":
			repos.splice(
				0,
				1,
				markRegistered(repos[0], 91001),
				{
					...baseRepo(7002, "octo-demo-owner", "docs-hub"),
					status: "missing",
				},
				{
					...baseRepo(7003, "release-team", "mobile-app"),
					status: "error",
					error_kind: "github_timeout",
					error_message: "GitHub 响应超时，可逐仓重试。",
				},
			);
			lastCompletedCheckAt = checkedAt;
			break;
		case "non-actionable-mixed":
			repos.splice(
				0,
				1,
				{
					...repos[0],
					hook_id: 91001,
					status: "archived",
					error_kind: "archived",
					error_message: "GitHub 已将此仓库归档，归档状态下不能修改 Webhook。",
				},
				{
					...baseRepo(7002, "octo-demo-owner", "private-lab"),
					is_private: true,
					status: "pat_scope_excluded",
					error_kind: "pat_scope_excluded",
					error_message:
						"当前 classic PAT 不包含 repo 权限，暂不请求此私有仓库的 Webhook。",
				},
				{
					...baseRepo(7003, "previous-owner", "moved-project"),
					hook_id: 91003,
					status: "out_of_scope",
					error_kind: "out_of_scope",
					error_message: "此仓库已不属于当前 PAT owner，已停止接收 Release。",
				},
			);
			break;
		case "waiting-registration":
			repos[0] = { ...repos[0], status: "waiting_registration" };
			break;
		case "deleted":
			repos[0] = {
				...repos[0],
				status: "not_configured",
			};
			break;
	}

	const ownerGroups = Array.from(
		repos.reduce((groups, repo) => {
			const group = groups.get(repo.owner_login) ?? [];
			group.push(repo);
			groups.set(repo.owner_login, group);
			return groups;
		}, new Map<string, WebhookPushRepoStatus[]>()),
	).map(([ownerLogin, ownerRepos]) => ({
		owner_login: ownerLogin,
		repo_count: ownerRepos.length,
		pending_count: ownerRepos.filter(needsAttention).length,
		repos: ownerRepos,
	}));
	const registered = repos.filter(
		(repo) => repo.status === "registered",
	).length;
	const permissionPaused = repos.filter(
		(repo) => repo.permission_paused,
	).length;
	const errors = repos.filter((repo) =>
		["error", "conflict"].includes(repo.status),
	).length;
	const removable = repos.filter(
		(repo) =>
			repo.hook_id !== null &&
			!["archived", "pat_scope_excluded", "out_of_scope"].includes(repo.status),
	).length;
	const pending = repos.filter(needsAttention).length;
	return {
		desired_state: desiredState,
		enabled: desiredState === "enabled" && includeOwnReleases,
		include_own_releases: includeOwnReleases,
		callback_ready: true,
		pat: {
			configured: true,
			valid: true,
			owner_login: "octo-demo-owner",
		},
		summary: {
			total: repos.length,
			registered,
			missing: repos.filter((repo) =>
				["missing", "waiting_registration"].includes(repo.status),
			).length,
			permission_paused: permissionPaused,
			errors,
			removable,
			pending,
		},
		schedule: {
			audit_interval_days: 7,
			last_started_at: "2026-07-07T06:00:00+08:00",
			next_started_at: "2026-07-14T06:00:00+08:00",
		},
		operation,
		last_operation_failure: lastOperationFailure,
		last_completed_check_at: lastCompletedCheckAt,
		owner_groups: ownerGroups,
	};
}

function buildFeed(includeOwnReleases: boolean): FeedResponse {
	const items: FeedItem[] = [
		{
			kind: "release",
			id: DEMO_OWNER_RELEASE_ID,
			ts: "2026-07-08T09:20:00+08:00",
			repo_full_name: OWNER_REPO_FULL_NAME,
			repo_visual: OWNER_REPO_VISUAL,
			title: "v2.31.0 web demo contract",
			body: "把 `/demo/` 收口成公开页面级验收面，并统一 inspector / share / simulated write 合同。",
			body_truncated: false,
			subtitle: "owner-only release · mock publish controls",
			reason: "release",
			subject_type: "Release",
			html_url: "https://github.com/octo-demo/release-lab/releases/tag/v2.31.0",
			unread: null,
			actor: null,
			smart: {
				lang: "zh-CN",
				status: "ready",
				title: "Web Demo 作为页面验收主来源",
				summary:
					"该版本把页面级视觉证据、深链分享与 mock-only 写操作统一到 `/demo/` 子应用。",
			},
			reactions: {
				status: "ready",
				counts: {
					plus1: 4,
					laugh: 0,
					heart: 2,
					hooray: 1,
					rocket: 3,
					eyes: 1,
				},
				viewer: {
					plus1: false,
					laugh: false,
					heart: true,
					hooray: false,
					rocket: false,
					eyes: false,
				},
			},
		},
		{
			kind: "release",
			id: "release-public-2",
			ts: "2026-07-08T08:50:00+08:00",
			repo_full_name: DOCS_REPO_FULL_NAME,
			repo_visual: DOCS_REPO_VISUAL,
			title: "v1.12.0 pages docs refresh",
			body: "公开文档新增 `/demo/` 入口与 404 deep-link recovery 说明。",
			body_truncated: false,
			subtitle: "public repo",
			reason: "release",
			subject_type: "Release",
			html_url: "https://github.com/octo-demo/docs-hub/releases/tag/v1.12.0",
			unread: null,
			actor: null,
			smart: {
				lang: "zh-CN",
				status: "ready",
				title: "公开入口补齐",
				summary: "文档站加入 demo 入口，避免组件 QA 和页面证据混用。",
			},
			reactions: {
				status: "ready",
				counts: {
					plus1: 2,
					laugh: 0,
					heart: 0,
					hooray: 1,
					rocket: 1,
					eyes: 0,
				},
				viewer: {
					plus1: true,
					laugh: false,
					heart: false,
					hooray: false,
					rocket: false,
					eyes: false,
				},
			},
		},
		{
			kind: "repo_star_received",
			id: "star-1",
			ts: "2026-07-08T08:10:00+08:00",
			repo_full_name: OWNER_REPO_FULL_NAME,
			repo_visual: OWNER_REPO_VISUAL,
			title: "Demo Scout 为 OctoRill 点了星",
			body: null,
			body_truncated: false,
			subtitle: "story-driven demo evidence",
			reason: "star",
			subject_type: "Star",
			html_url: "https://github.com/octo-demo/release-lab/stargazers",
			unread: null,
			actor: {
				login: "demo-scout",
				avatar_url: svgAvatarDataUrl("DS", "#9333ea"),
				html_url: "https://github.com/octo-demo-scout",
			},
			smart: null,
			reactions: null,
		},
	];

	return {
		items: includeOwnReleases
			? items
			: items.filter((item) => item.id !== DEMO_OWNER_RELEASE_ID),
		next_cursor: null,
	};
}

export function buildDemoOwnerReleaseFeedItem() {
	return buildFeed(true).items.find(
		(item) => item.id === DEMO_OWNER_RELEASE_ID,
	)!;
}

function buildBriefs(): BriefItem[] {
	return [
		{
			id: "brief-2026-07-08",
			date: "2026-07-08",
			window_start: "2026-07-07T08:00:00+08:00",
			window_end: "2026-07-08T08:00:00+08:00",
			effective_time_zone: "Asia/Shanghai",
			effective_local_boundary: "08:00",
			release_count: 2,
			release_ids: ["release-owner-1", "release-public-2"],
			preview_markdown:
				"- 新增 `/demo/` Web Demo 子应用\n- Settings / Admin 页面支持 simulated writes\n",
			content_markdown:
				"## 今日摘要\n\n- 新增公开 `/demo/` 页面级 demo。\n- Dashboard repo scope 支持 simulated publish / unpublish。\n- Admin Jobs 的运行态与设置保存进入 mock-only contract。\n",
			created_at: "2026-07-08T08:06:00+08:00",
			updated_at: "2026-07-08T08:12:00+08:00",
		},
		{
			id: "brief-2026-07-07",
			date: "2026-07-07",
			window_start: "2026-07-06T08:00:00+08:00",
			window_end: "2026-07-07T08:00:00+08:00",
			effective_time_zone: "Asia/Shanghai",
			effective_local_boundary: "08:00",
			release_count: 1,
			release_ids: ["release-public-2"],
			preview_markdown: "- 补齐 docs-site 与 Storybook 的职责分界\n",
			content_markdown: null,
			created_at: "2026-07-07T08:04:00+08:00",
			updated_at: "2026-07-07T08:05:00+08:00",
		},
	];
}

function buildNotifications(): NotificationItem[] {
	return [
		{
			thread_id: "thread-1",
			repo_full_name: OWNER_REPO_FULL_NAME,
			subject_title: "PR #207: Web demo inspector contract",
			subject_type: "PullRequest",
			reason: "review_requested",
			updated_at: "2026-07-08T09:26:00+08:00",
			unread: 2,
			html_url: "https://github.com/octo-demo/release-lab/pull/207",
		},
		{
			thread_id: "thread-2",
			repo_full_name: DOCS_REPO_FULL_NAME,
			subject_title: "Pages artifact updated for /demo/",
			subject_type: "CheckSuite",
			reason: "subscribed",
			updated_at: "2026-07-08T08:44:00+08:00",
			unread: 0,
			html_url: "https://github.com/octo-demo/docs-hub/actions",
		},
	];
}

function buildFollowingRepos(): FollowingReposResponse {
	const ownerRepo: FollowingReposResponse["items"][number] = {
		repo_id: 1001,
		full_name: OWNER_REPO_FULL_NAME,
		owner_login: OWNER_SCOPE.owner,
		name: OWNER_SCOPE.repo,
		html_url: "https://github.com/octo-demo/release-lab",
		description: "Fictional private repo for mock-only acceptance.",
		is_private: true,
		first_source: "personal_owned",
		first_associated_at: "2026-07-01T10:00:00+08:00",
		last_seen_at: NOW,
		is_following: true,
		follow_state_source: "manual_feed",
		repo_visual: OWNER_REPO_VISUAL,
		sources: {
			personal_owned: true,
			github_star: false,
			manual_feed: true,
		},
	};
	const docsRepo: FollowingReposResponse["items"][number] = {
		repo_id: 1002,
		full_name: DOCS_REPO_FULL_NAME,
		owner_login: DOCS_SCOPE.owner,
		name: DOCS_SCOPE.repo,
		html_url: "https://github.com/octo-demo/docs-hub",
		description: "Public docs and Pages assembly",
		is_private: false,
		first_source: "github_star",
		first_associated_at: "2026-07-03T10:00:00+08:00",
		last_seen_at: NOW,
		is_following: true,
		follow_state_source: "github_star",
		repo_visual: DOCS_REPO_VISUAL,
		sources: {
			personal_owned: false,
			github_star: true,
			manual_feed: false,
		},
	};
	const associatedRepo: FollowingReposResponse["items"][number] = {
		repo_id: 1003,
		full_name: "octo-demo/release-notes",
		owner_login: "octo-demo",
		name: "release-notes",
		html_url: "https://github.com/octo-demo/release-notes",
		description: "Associated repository without an active follow.",
		is_private: false,
		first_source: "manual_feed",
		first_associated_at: "2026-07-04T10:00:00+08:00",
		last_seen_at: NOW,
		is_following: false,
		follow_state_source: "manual_feed",
		repo_visual: null,
		sources: {
			personal_owned: false,
			github_star: false,
			manual_feed: true,
		},
	};
	const associatedOnlyRepo: FollowingReposResponse["items"][number] = {
		...associatedRepo,
		repo_id: 1004,
		full_name: "octo-demo/security-lab",
		name: "security-lab",
		html_url: "https://github.com/octo-demo/security-lab",
		description: "Associated security review fixtures.",
		first_associated_at: "2026-07-08T10:00:00+08:00",
	};
	const extraFollowingRepos = [
		["octo-demo/mobile-lab", "Mobile release experiments"],
		["octo-demo/changelog", "Product changelog and release notes"],
		["octo-demo/ops-console", "Operations dashboard"],
		["octo-demo/design-system", "Shared UI primitives"],
		["octo-demo/automation-kit", "Workflow automation examples"],
		["octo-demo/archive-room", "Archived project fixtures"],
		["octo-demo/webhooks", "Webhook delivery fixtures"],
		["octo-demo/polish-lab", "Polish QA workspace"],
		["octo-demo/release-train", "Release train planning"],
		["octo-demo/api-gateway", "API gateway examples"],
		["octo-demo/playground", "Experimental playground"],
		["octo-demo/metrics-hub", "Repository metrics"],
		["octo-demo/docs-preview", "Documentation preview"],
		["octo-demo/integration-tests", "Integration test fixtures"],
		["octo-demo/community", "Community examples"],
		["octo-demo/nightly-build", "Nightly build status"],
	] as const;
	const extraItems: FollowingReposResponse["items"] = extraFollowingRepos.map(
		([fullName, description], index) => {
			const [ownerLogin, name] = fullName.split("/");
			return {
				repo_id: 1_100 + index,
				full_name: fullName,
				owner_login: ownerLogin,
				name,
				html_url: `https://github.com/${fullName}`,
				description,
				is_private: false,
				first_source: "manual_feed",
				first_associated_at: `2026-07-${String(5 + index).padStart(2, "0")}T10:00:00+08:00`,
				last_seen_at: NOW,
				is_following: true,
				follow_state_source: "manual_feed",
				repo_visual: null,
				sources: {
					personal_owned: false,
					github_star: false,
					manual_feed: true,
				},
			};
		},
	);
	const followingItems = [ownerRepo, docsRepo, ...extraItems];
	const associatedItems = [
		...followingItems,
		associatedRepo,
		associatedOnlyRepo,
	];

	return {
		following_count: followingItems.length,
		associated_count: associatedItems.length,
		items: followingItems,
		associated_items: associatedItems,
	};
}

function buildPersonalRepos(): PersonalReposResponse {
	const ownerLogin = "octo-demo-owner";
	const names = [
		"release-lab",
		"docs-hub",
		"quiet-project",
		"mobile-lab",
		"changelog",
		"ops-console",
		"archive-room",
		"design-system",
		"webhooks",
		"polish-lab",
		"release-train",
		"api-gateway",
		"playground",
		"metrics-hub",
		"docs-preview",
		"integration-tests",
		"community",
		"nightly-build",
	];
	return {
		owner_login: ownerLogin,
		total_count: names.length,
		repos: names.map((name, index) => ({
			repo_id: 7_001 + index,
			full_name: `${ownerLogin}/${name}`,
			owner_login: ownerLogin,
			name,
			html_url: `https://github.com/${ownerLogin}/${name}`,
			updated_at: "2026-07-08T08:00:00+08:00",
			release_count:
				name === "quiet-project" || name === "archive-room"
					? 0
					: index % 3 === 0
						? 2
						: 1,
			repo_visual: null,
		})),
	};
}

function buildPublicReleaseDetail(): ReleaseDetailResponse {
	return {
		release_id: "291058027",
		repo_full_name: OWNER_REPO_FULL_NAME,
		repo_visual: OWNER_REPO_VISUAL,
		tag_name: "v2.31.0",
		previous_tag_name: "v2.30.2",
		name: "v2.31.0 web demo contract",
		body: "## Changes\n\n- Public `/demo/` sub app\n- Shared MSW scenes\n- Floating inspector with bubble + edge snap\n",
		html_url: "https://github.com/octo-demo/release-lab/releases/tag/v2.31.0",
		published_at: "2026-07-08T08:00:00Z",
		is_prerelease: 0,
		is_draft: 0,
		smart: {
			lang: "zh-CN",
			status: "ready",
			title: "页面证据与组件 QA 分流",
			summary:
				"Storybook 继续负责组件/局部状态，最终页面证据转到 mock-only `/demo/` 子应用。",
		},
	};
}

function buildPublicReleaseList(): PublicReleaseListResponse {
	const releaseTagAt = (index: number) => {
		if (index <= 31) return `v2.${31 - index}.0`;
		return `v1.${131 - index}.0`;
	};
	const releaseBodyAt = (tagName: string, index: number) => {
		const focus = [
			"公开时间线的首屏定位与分页窗口",
			"目录与详情列表的滚动锚点",
			"润色和原文 lane 的一致性",
			"缓存数据在网络抖动下的恢复路径",
		][index % 4];
		const validation = [
			"Playwright desktop and mobile smoke flow",
			"cursor pagination and focus restoration",
			"reduced-motion and keyboard navigation",
			"API cache fallback and empty-state handling",
		][index % 4];
		const lines = [
			`## What's changed`,
			`- Improved ${focus}.`,
			`- Kept the original GitHub release content available as a fallback.`,
			"",
			"### Reader notes",
			`This ${tagName} fixture represents a release with a measurable content shape, so long-range navigation can be inspected without hiding layout shifts.`,
			`The change is intentionally scoped to the ${index % 2 === 0 ? "desktop reader" : "responsive reader"} path and keeps the public URL contract stable.`,
			"",
			"### Validation",
			`- ${validation}`,
			`- Focus target: ${index + 1} / 100 in the demo timeline.`,
		];
		if (index % 3 === 0) {
			lines.push(
				"",
				"### Compatibility",
				"| Surface | Result |",
				"| --- | --- |",
				"| Original | available |",
				"| Polished | ready or on demand |",
			);
		}
		if (index % 5 === 0) {
			lines.push(
				"",
				"> The important part is that the card remains readable while its neighbors are virtualized.",
			);
		}
		if (index % 7 === 0) {
			lines.push(
				"",
				"### Follow-up",
				"- Continue watching the measured card height during pagination.",
				"- Keep URL focus and reader focus independent.",
			);
		}
		return `${lines.join("\n")}\n`;
	};
	const items: PublicReleaseListResponse["items"] = Array.from(
		{ length: 100 },
		(_, index) => {
			const releaseId = String(291058027 - index);
			const tagName = releaseTagAt(index);
			const publishedAt = new Date(Date.UTC(2026, 6, 8 - index)).toISOString();
			return {
				release_id: releaseId,
				repo_full_name: OWNER_REPO_FULL_NAME,
				repo_visual: OWNER_REPO_VISUAL,
				tag_name: tagName,
				previous_tag_name: index === 99 ? null : releaseTagAt(index + 1),
				name: `${tagName} release window`,
				body: releaseBodyAt(tagName, index),
				html_url: `https://github.com/octo-demo/release-lab/releases/tag/${tagName}`,
				published_at: publishedAt,
				is_prerelease: index === 7 ? 1 : 0,
				is_draft: 0,
				is_highlighted: false,
				is_active_highlight: false,
				smart: {
					lang: "zh-CN",
					status: index % 5 === 3 ? "missing" : "ready",
					title: index % 5 === 3 ? null : `${tagName} 更新重点`,
					summary:
						index % 5 === 3
							? null
							: index % 3 === 0
								? "本次更新聚焦公开页面性能、可分享定位与滚动稳定性。"
								: "Release 内容已润色为更适合快速浏览的摘要。",
				},
			};
		},
	);
	return {
		status: "ready",
		repo_full_name: OWNER_REPO_FULL_NAME,
		next_cursor: null,
		previous_cursor: null,
		items,
	};
}

function buildPublicationStatus(
	publicationState: DemoPublicationState,
): RepoPublicReleasePublicationStatusResponse {
	return {
		repo_full_name: OWNER_REPO_FULL_NAME,
		public_path: `/public/${OWNER_SCOPE.owner}/${OWNER_SCOPE.repo}/releases`,
		visibility: "private",
		publication_state:
			publicationState === "published"
				? "private_owner_published"
				: "private_owner_unpublished",
		can_publish: publicationState !== "published",
		can_unpublish: publicationState === "published",
		last_sync_status: "ready",
		published_at:
			publicationState === "published" ? "2026-07-08T09:05:00+08:00" : null,
		reason: null,
		cache_cleanup: null,
	};
}

function buildAdminUsers(): AdminUserItem[] {
	return [
		{
			id: ADMIN_USER_ID,
			github_user_id: 1,
			login: "octo-admin",
			name: "Octo Admin",
			avatar_url: svgAvatarDataUrl("AD", "#9f1239"),
			email: "admin@octo.demo",
			is_admin: true,
			is_disabled: false,
			paused_at: null,
			account_status: "enabled",
			repo_total: 48,
			include_own_releases: true,
			last_active_at: "2026-07-08T09:58:00+08:00",
			created_at: "2026-06-01T09:00:00+08:00",
			updated_at: "2026-07-08T09:58:00+08:00",
		},
		{
			id: USER_ID,
			github_user_id: 2,
			login: "octo-member",
			name: "Octo Member",
			avatar_url: svgAvatarDataUrl("ME", "#1d4ed8"),
			email: "member@octo.demo",
			is_admin: false,
			is_disabled: false,
			paused_at: null,
			account_status: "enabled",
			repo_total: 21,
			include_own_releases: false,
			last_active_at: "2026-07-08T09:26:00+08:00",
			created_at: "2026-06-04T12:00:00+08:00",
			updated_at: "2026-07-08T09:26:00+08:00",
		},
		{
			id: "disabled-user",
			github_user_id: 9,
			login: "octo-paused",
			name: "Paused Member",
			avatar_url: null,
			email: "paused@octo.demo",
			is_admin: false,
			is_disabled: true,
			paused_at: null,
			account_status: "disabled",
			repo_total: 3,
			include_own_releases: false,
			last_active_at: null,
			created_at: "2026-05-20T12:00:00+08:00",
			updated_at: "2026-07-06T11:20:00+08:00",
		},
		{
			id: "paused-user",
			github_user_id: 10,
			login: "octo-paused",
			name: "Paused Member",
			avatar_url: null,
			email: "paused@octo.demo",
			is_admin: false,
			is_disabled: false,
			paused_at: "2026-06-08T03:15:00+08:00",
			account_status: "paused",
			repo_total: 0,
			include_own_releases: false,
			last_active_at: "2026-05-08T10:00:00+08:00",
			created_at: "2026-04-20T12:00:00+08:00",
			updated_at: "2026-06-08T03:15:00+08:00",
		},
	];
}

function buildAdminUserProfiles(
	users: AdminUserItem[],
): Record<string, AdminUserProfileResponse> {
	return Object.fromEntries(
		users.map((user) => [
			user.id,
			{
				user_id: user.id,
				daily_brief_schedule_local_time: "06:00",
				daily_brief_time_zone: "Asia/Shanghai",
				include_own_releases: user.include_own_releases,
				last_active_at: user.last_active_at,
			},
		]),
	);
}

function buildTaskDiagnostics(): AdminTaskDiagnostics {
	return {
		business_outcome: {
			code: "partial",
			label: "Partial",
			message: "2 repos need retry after upstream rate limit.",
		},
		sync_subscriptions: {
			trigger: "manual",
			schedule_key: null,
			skipped: false,
			skip_reason: null,
			log_available: true,
			log_download_path: "/api/admin/jobs/realtime/task-sync-subscriptions/log",
			collect: {
				total_users: 28,
			},
			release: {
				total_repos: 92,
				succeeded_repos: 88,
				failed_repos: 2,
				candidate_failures: 2,
				fetched_count: 1140,
				inserted_count: 140,
				updated_count: 88,
				unchanged_count: 912,
				pages_fetched: 92,
			},
			social: {
				total_users: 28,
				succeeded_users: 28,
				failed_users: 0,
				repo_stars: 32,
				followers: 4,
				events: 128,
			},
			notifications: {
				total_users: 28,
				succeeded_users: 28,
				failed_users: 0,
				notifications: 41,
			},
			releases_written: 1140,
			critical_events: 2,
			recent_events: [
				{
					id: "evt-1",
					stage: "release",
					event_type: "candidate.failed",
					severity: "warn",
					recoverable: true,
					attempt: 2,
					user_id: USER_ID,
					repo_id: 1002,
					repo_full_name: DOCS_REPO_FULL_NAME,
					message: "upstream GitHub API secondary rate limit",
					created_at: NOW,
				},
			],
		},
	};
}

const LLM_ACTIVITY_BUCKET_COUNT = 50;
const LLM_ACTIVITY_BUCKET_MS = 60 * 60 * 1000;
const LLM_FAILOVER_BUCKETS = new Set([13, 39]);
const LLM_ACTIVITY_MODELS = [
	{ model: "gpt-5-mini", priority: 1, configured: true },
	{ model: "gpt-4.1-mini", priority: 2, configured: true },
	{
		model: "retired-summary-model",
		priority: null,
		configured: false,
	},
] as const;

function intendedLlmCallCounts(model: string, bucketIndex: number) {
	if (model === "gpt-5-mini") {
		if (LLM_FAILOVER_BUCKETS.has(bucketIndex)) {
			return { succeeded: 0, failed: 3 };
		}
		return {
			succeeded: bucketIndex % 7 === 0 ? 8 : bucketIndex % 3 === 0 ? 4 : 1,
			failed: 0,
		};
	}
	if (model === "gpt-4.1-mini") {
		return LLM_FAILOVER_BUCKETS.has(bucketIndex)
			? { succeeded: 3, failed: 0 }
			: { succeeded: 0, failed: 0 };
	}
	return {
		succeeded: bucketIndex === 6 || bucketIndex === 7 ? 2 : 0,
		failed: bucketIndex === 7 ? 1 : 0,
	};
}

function llmCallFinishedMinute(
	model: string,
	bucketIndex: number,
	status: "succeeded" | "failed",
	statusIndex: number,
	sequence: number,
) {
	if (LLM_FAILOVER_BUCKETS.has(bucketIndex)) {
		if (model === "gpt-5-mini" && status === "failed") {
			return 5 + statusIndex * 3;
		}
		if (model === "gpt-4.1-mini" && status === "succeeded") {
			return 14 + statusIndex * 3;
		}
	}
	return 5 + sequence * 3;
}

function buildHistoricalLlmCalls(
	activityWindowStart: Date,
): AdminLlmCallItem[] {
	return Array.from({ length: LLM_ACTIVITY_BUCKET_COUNT }, (_, bucketIndex) => {
		const bucketStartedAt =
			activityWindowStart.getTime() + bucketIndex * LLM_ACTIVITY_BUCKET_MS;
		return LLM_ACTIVITY_MODELS.flatMap(({ model }) => {
			const counts = intendedLlmCallCounts(model, bucketIndex);
			return (["succeeded", "failed"] as const).flatMap((status) =>
				Array.from({ length: counts[status] }, (_, statusIndex) => {
					const sequence =
						status === "succeeded"
							? statusIndex
							: counts.succeeded + statusIndex;
					const durationMs = 900 + ((bucketIndex + sequence) % 7) * 170;
					const schedulerWaitMs = 120 + ((bucketIndex + sequence) % 6) * 45;
					const finishedMinute = llmCallFinishedMinute(
						model,
						bucketIndex,
						status,
						statusIndex,
						sequence,
					);
					const finishedAt = new Date(
						bucketStartedAt + finishedMinute * 60 * 1000,
					);
					const startedAt = new Date(finishedAt.getTime() - durationMs);
					const createdAt = new Date(startedAt.getTime() - schedulerWaitMs);
					const isShowcaseFailure =
						model === "gpt-5-mini" &&
						bucketIndex === 39 &&
						status === "failed" &&
						statusIndex === 0;
					const modelId = model.replace(/[^a-z0-9]+/gi, "-");
					const inputTokens = 780 + ((bucketIndex + sequence) % 8) * 77;
					const outputTokens =
						status === "succeeded" ? 180 + sequence * 13 : null;
					return {
						id: isShowcaseFailure
							? "llm-call-demo-failed-1"
							: `llm-call-history-${bucketIndex}-${modelId}-${status}-${statusIndex}`,
						status,
						source:
							model === "gpt-5-mini"
								? "job.api.summarize_release_smart"
								: model === "gpt-4.1-mini"
									? "scheduler.polish.deadline"
									: "brief.summary.backfill",
						model,
						requested_by:
							model === "retired-summary-model" ? null : ADMIN_USER_ID,
						parent_task_id:
							model === "retired-summary-model"
								? null
								: "task-sync-subscriptions",
						parent_task_type:
							model === "retired-summary-model" ? null : "sync.subscriptions",
						max_tokens: 900,
						attempt_count: status === "failed" ? 2 : 1,
						scheduler_wait_ms: schedulerWaitMs,
						first_token_wait_ms:
							status === "succeeded" ? 320 + sequence * 40 : null,
						duration_ms: durationMs,
						input_tokens: inputTokens,
						output_tokens: outputTokens,
						cached_input_tokens: sequence % 3 === 0 ? 64 : 0,
						total_tokens:
							outputTokens === null ? inputTokens : inputTokens + outputTokens,
						failure_class: status === "failed" ? "transient" : null,
						final_model: status === "succeeded" ? model : null,
						fallback_count: status === "failed" && isShowcaseFailure ? 1 : 0,
						retry_scheduled_at:
							status === "failed"
								? new Date(finishedAt.getTime() + 5 * 60 * 1000).toISOString()
								: null,
						recovery_attempt_count: status === "failed" ? 1 : 0,
						created_at: createdAt.toISOString(),
						started_at: startedAt.toISOString(),
						finished_at: finishedAt.toISOString(),
						updated_at: finishedAt.toISOString(),
					};
				}),
			);
		});
	}).flat();
}

export function buildLlmActivityFromCalls(
	llmCalls: AdminLlmCallItem[],
	activityWindowStart: Date,
	activityWindowEnd: Date,
	models: Readonly<AdminLlmActivityResponse["models"]> = LLM_ACTIVITY_MODELS,
): AdminLlmActivityResponse {
	return {
		bucket_minutes: 60,
		bucket_count: LLM_ACTIVITY_BUCKET_COUNT,
		window_started_at: activityWindowStart.toISOString(),
		window_ended_at: activityWindowEnd.toISOString(),
		models: [...models],
		buckets: Array.from({ length: LLM_ACTIVITY_BUCKET_COUNT }, (_, index) => {
			const bucketStartedAt = new Date(
				activityWindowStart.getTime() + index * LLM_ACTIVITY_BUCKET_MS,
			);
			const bucketEndedAt = new Date(
				bucketStartedAt.getTime() + LLM_ACTIVITY_BUCKET_MS,
			);
			const bucketCalls = llmCalls.filter((call) => {
				if (call.status !== "succeeded" && call.status !== "failed")
					return false;
				const finishedAt = new Date(
					call.finished_at ?? call.updated_at ?? call.created_at,
				).getTime();
				return (
					finishedAt >= bucketStartedAt.getTime() &&
					finishedAt < bucketEndedAt.getTime()
				);
			});
			return {
				started_at: bucketStartedAt.toISOString(),
				ended_at: bucketEndedAt.toISOString(),
				counts: models.map(({ model }) => ({
					model,
					succeeded: bucketCalls.filter(
						(call) => call.model === model && call.status === "succeeded",
					).length,
					failed: bucketCalls.filter(
						(call) => call.model === model && call.status === "failed",
					).length,
				})),
			};
		}),
	};
}

function buildLlmCallDetails(llmCalls: AdminLlmCallItem[]) {
	return Object.fromEntries(
		llmCalls.map((call) => [
			call.id,
			{
				...call,
				input_messages_json: JSON.stringify([
					{
						role: "user",
						content: `Run ${call.source} with ${call.model}.`,
					},
				]),
				output_messages_json:
					call.status === "succeeded"
						? JSON.stringify([{ role: "assistant", content: "Demo result." }])
						: null,
				prompt_text: `Run ${call.source} with ${call.model}.`,
				response_text:
					call.status === "succeeded"
						? "Completed by the deterministic Web Demo fixture."
						: null,
				error_text:
					call.status === "failed"
						? "LLM upstream temporarily unavailable"
						: null,
				attempt_history:
					call.status === "failed"
						? [
								{
									event_type: "attempt.failed",
									status: "failed",
									model: call.model,
									attempt: call.attempt_count,
									failure_class: call.failure_class,
									retry_after_ms: call.retry_scheduled_at ? 300_000 : null,
									from_model: call.model,
									to_model: call.final_model,
									fallback_count: call.fallback_count,
									created_at: call.finished_at ?? call.updated_at,
								},
							]
						: [],
			} satisfies AdminLlmCallDetailResponse,
		]),
	);
}

function roundedAverage(values: number[]) {
	return values.length === 0
		? null
		: Math.round(values.reduce((sum, value) => sum + value, 0) / values.length);
}

function latestFinishedAt(llmCalls: AdminLlmCallItem[], status: string) {
	return (
		llmCalls
			.filter((call) => call.status === status && call.finished_at)
			.map((call) => call.finished_at as string)
			.sort((left, right) => right.localeCompare(left))[0] ?? null
	);
}

/**
 * Synthesize a sampled queue history from the live overview.
 *
 * Every group gets a line shaped like its live numbers, plus the aggregate row
 * the server stores. Groups whose segments are `null` keep them `null` for the
 * whole window, so the demo exercises the "not instrumented" path too.
 */
/** One wave every six hours: the same phase whether the window is 24h or 7d. */
const WAVE_PERIOD_MS = 12 * 60 * 60 * 1000;

function buildQueueHistory(
	overview: AdminJobsOverviewResponse,
	window: "24h" | "7d",
	points: number,
	stepMinutes: number,
): AdminJobsQueueHistoryResponse {
	const end = new Date(NOW);
	end.setUTCSeconds(0, 0);
	const bucketMs = stepMinutes * 60_000;
	const samples: AdminJobsQueueHistorySample[] = [];
	for (let index = points - 1; index >= 0; index -= 1) {
		const bucket = new Date(end.getTime() - index * bucketMs).toISOString();
		let totalQueued = 0;
		let totalRunning = 0;
		let totalAwaitingUntil: number | null = null;
		let totalBlocked: number | null = null;
		let totalPlan: number | null = null;
		for (const queue of overview.queues) {
			const live = {
				awaiting_plan: queue.sources.reduce<number | null>(
					(sum, source) =>
						source.awaiting_plan === null
							? sum
							: (sum ?? 0) + source.awaiting_plan,
					null,
				),
				queued: queue.sources.reduce(
					(sum, source) => sum + (source.state === "ok" ? source.queued : 0),
					0,
				),
				running: queue.sources.reduce(
					(sum, source) => sum + (source.state === "ok" ? source.running : 0),
					0,
				),
				awaiting_session: queue.sources.reduce<number | null>(
					(sum, source) =>
						source.awaiting_session === null
							? sum
							: (sum ?? 0) + source.awaiting_session,
					null,
				),
				blocked: queue.sources.reduce<number | null>(
					(sum, source) =>
						source.blocked === null ? sum : (sum ?? 0) + source.blocked,
					null,
				),
			};
			// A slow trend, not per-sample noise; the phase follows absolute time
			// so the 24h and 7d views agree about the same instant.
			const wave = Math.sin(
				((end.getTime() - Date.parse(bucket)) / WAVE_PERIOD_MS) * Math.PI * 2 +
					queue.key.length * 0.7,
			);
			const queued = Math.max(
				0,
				Math.round(live.queued + wave * Math.max(2, live.queued * 0.6)),
			);
			const running = Math.max(0, Math.round(live.running + wave));
			totalQueued += queued;
			totalRunning += running;
			totalPlan =
				live.awaiting_plan === null
					? totalPlan
					: (totalPlan ?? 0) +
						Math.max(0, Math.round(live.awaiting_plan + wave * 4));
			totalAwaitingUntil =
				live.awaiting_session === null
					? totalAwaitingUntil
					: (totalAwaitingUntil ?? 0) +
						Math.max(0, Math.round(live.awaiting_session + wave));
			totalBlocked =
				live.blocked === null
					? totalBlocked
					: (totalBlocked ?? 0) + Math.max(0, Math.round(live.blocked + wave));
			samples.push({
				bucket_start: bucket,
				consumer_group: queue.key,
				awaiting_plan:
					live.awaiting_plan === null
						? null
						: Math.max(0, Math.round(live.awaiting_plan + wave * 4)),
				queued,
				running,
				awaiting_session:
					live.awaiting_session === null
						? null
						: Math.max(0, Math.round(live.awaiting_session + wave)),
				blocked: live.blocked,
				failed_24h: queue.failed_24h,
				oldest_wait_seconds: queue.oldest_wait_seconds,
			});
		}
		samples.push({
			bucket_start: bucket,
			consumer_group: "total",
			awaiting_plan: totalPlan,
			queued: totalQueued,
			running: totalRunning,
			awaiting_session: totalAwaitingUntil,
			blocked: totalBlocked,
			failed_24h: overview.failed_24h,
			oldest_wait_seconds: 60,
		});
	}
	// Oldest first, like the endpoint's `ORDER BY bucket_start ASC`.
	samples.sort((left, right) =>
		left.bucket_start.localeCompare(right.bucket_start),
	);
	return {
		window,
		bucket_seconds: stepMinutes * 60,
		generated_at: NOW,
		samples,
	};
}

function buildAdminJobs(): DemoJobsModel {
	const demoNow = new Date(NOW);
	const activityWindowEnd = new Date(demoNow);
	activityWindowEnd.setUTCHours(activityWindowEnd.getUTCHours() + 1, 0, 0, 0);
	const activityWindowStart = new Date(
		activityWindowEnd.getTime() -
			LLM_ACTIVITY_BUCKET_COUNT * LLM_ACTIVITY_BUCKET_MS,
	);
	const realtimeTasks: AdminRealtimeTaskItem[] = [
		{
			id: "task-sync-subscriptions",
			task_type: "sync.subscriptions",
			task_group: null,
			legacy: true,
			status: "running",
			source: "manual",
			requested_by: ADMIN_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-07-08T09:10:00+08:00",
			started_at: "2026-07-08T09:10:02+08:00",
			finished_at: null,
			updated_at: NOW,
			diagnostics: buildTaskDiagnostics(),
		},
		{
			id: "task-sync-releases",
			task_type: "sync.releases",
			task_group: "sync",
			legacy: false,
			status: "succeeded",
			source: "manual",
			requested_by: ADMIN_USER_ID,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-07-08T08:42:00+08:00",
			started_at: "2026-07-08T08:42:02+08:00",
			finished_at: "2026-07-08T08:43:12+08:00",
			updated_at: "2026-07-08T08:43:12+08:00",
		},
	];

	const scheduledRuns: AdminRealtimeTaskItem[] = [
		{
			id: "task-starred-reconcile-0845",
			task_type: "sync.starred",
			task_group: "sync",
			legacy: false,
			status: "running",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-07-08T08:45:00+08:00",
			started_at: "2026-07-08T08:45:01+08:00",
			finished_at: null,
			updated_at: NOW,
		},
		{
			id: "task-starred-delta-0840",
			task_type: "sync.notifications",
			task_group: "sync",
			legacy: false,
			status: "succeeded",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-07-08T08:40:00+08:00",
			started_at: "2026-07-08T08:40:01+08:00",
			finished_at: "2026-07-08T08:40:05+08:00",
			updated_at: "2026-07-08T08:40:05+08:00",
		},
		{
			id: "task-brief-slot-08",
			task_type: "brief.daily_slot",
			task_group: "briefs",
			legacy: false,
			status: "running",
			source: "scheduler",
			requested_by: null,
			parent_task_id: null,
			cancel_requested: false,
			error_message: null,
			created_at: "2026-07-08T08:00:00+08:00",
			started_at: "2026-07-08T08:00:02+08:00",
			finished_at: null,
			updated_at: NOW,
		},
	];

	const subscriptionRuns: AdminSubscriptionRunItem[] = [
		{
			schedule_key: "interval:10:1795485000",
			created_at: "2026-07-08T08:40:00+08:00",
			finished_at: "2026-07-08T08:43:12+08:00",
			status: "succeeded",
			users: 2,
			releases: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				repositories: 402,
				releases: 1500,
				failed_repositories: 0,
				degraded_tasks: 0,
			},
			notifications: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				notifications: 14,
			},
			tasks: [
				{
					id: "task-starred-delta-0840",
					task_type: "sync.notifications",
					status: "succeeded",
					user_id: USER_ID,
					created_at: "2026-07-08T08:40:00+08:00",
					finished_at: "2026-07-08T08:40:05+08:00",
					error_message: null,
					notifications: 14,
				},
				{
					id: "task-sync-releases",
					task_type: "sync.releases",
					status: "succeeded",
					user_id: ADMIN_USER_ID,
					created_at: "2026-07-08T08:42:00+08:00",
					finished_at: "2026-07-08T08:43:12+08:00",
					error_message: null,
					repositories: 402,
					releases: 1500,
				},
			],
		},
		{
			schedule_key: "interval:10:1795484400",
			created_at: "2026-07-08T08:20:00+08:00",
			finished_at: "2026-07-08T08:22:00+08:00",
			status: "partial",
			users: 28,
			releases: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				repositories: 88,
				releases: 140,
				failed_repositories: 2,
				degraded_tasks: 1,
			},
			notifications: {
				tasks: 1,
				succeeded: 1,
				failed: 0,
				running: 0,
				notifications: 41,
			},
			tasks: [
				{
					id: "task-sync-subscriptions-history",
					task_type: "sync.subscriptions",
					status: "succeeded",
					user_id: null,
					created_at: "2026-07-08T08:20:00+08:00",
					finished_at: "2026-07-08T08:22:00+08:00",
					error_message: null,
					repositories: 88,
					releases: 140,
					notifications: 41,
				},
			],
		},
	];

	const currentLlmCalls: AdminLlmCallItem[] = [
		{
			id: "llm-call-queued-1",
			status: "queued",
			source: "scheduler.polish.deadline",
			model: "gpt-4.1-mini",
			requested_by: ADMIN_USER_ID,
			parent_task_id: "task-sync-subscriptions",
			parent_task_type: "sync.subscriptions",
			max_tokens: 900,
			attempt_count: 0,
			scheduler_wait_ms: 0,
			first_token_wait_ms: null,
			duration_ms: null,
			input_tokens: null,
			output_tokens: null,
			cached_input_tokens: null,
			total_tokens: null,
			failure_class: null,
			final_model: null,
			fallback_count: 0,
			retry_scheduled_at: null,
			recovery_attempt_count: 0,
			created_at: "2026-07-08T10:20:00+08:00",
			started_at: null,
			finished_at: null,
			updated_at: NOW,
		},
		{
			id: "llm-call-1",
			status: "running",
			source: "job.api.summarize_release_smart",
			model: "gpt-5-mini",
			requested_by: ADMIN_USER_ID,
			parent_task_id: "task-sync-subscriptions",
			parent_task_type: "sync.subscriptions",
			max_tokens: 900,
			attempt_count: 1,
			scheduler_wait_ms: 220,
			first_token_wait_ms: 840,
			duration_ms: null,
			input_tokens: 1220,
			output_tokens: null,
			cached_input_tokens: 0,
			total_tokens: null,
			failure_class: null,
			final_model: null,
			fallback_count: 0,
			retry_scheduled_at: null,
			recovery_attempt_count: 0,
			created_at: "2026-07-08T09:10:05+08:00",
			started_at: "2026-07-08T09:10:06+08:00",
			finished_at: null,
			updated_at: NOW,
		},
	];
	const historicalLlmCalls = buildHistoricalLlmCalls(activityWindowStart).sort(
		(left, right) => right.created_at.localeCompare(left.created_at),
	);
	const llmCalls = [...currentLlmCalls, ...historicalLlmCalls];
	const llmActivity = buildLlmActivityFromCalls(
		llmCalls,
		activityWindowStart,
		activityWindowEnd,
	);
	const llmCallDetails = buildLlmCallDetails(llmCalls);
	const recentCutoff = demoNow.getTime() - 24 * 60 * 60 * 1000;
	const recentLlmCalls = llmCalls.filter((call) => {
		const createdAt = new Date(call.created_at).getTime();
		return createdAt >= recentCutoff && createdAt <= demoNow.getTime();
	});
	const recentWaits = recentLlmCalls.map((call) => call.scheduler_wait_ms);
	const recentDurations = recentLlmCalls.flatMap((call) =>
		call.duration_ms === null ? [] : [call.duration_ms],
	);
	const maxConcurrency = 4;
	const waitingCalls = llmCalls.filter(
		(call) => call.status === "queued",
	).length;
	const inFlightCalls = llmCalls.filter(
		(call) => call.status === "running",
	).length;

	const taskDetails: Record<string, AdminRealtimeTaskDetailResponse> = {
		"task-starred-reconcile-0845": {
			task: {
				...scheduledRuns[0],
				payload_json: JSON.stringify({
					user_id: USER_ID,
					trigger: "schedule",
					github_connection_id: "github-connection-demo",
					epoch_id: "star-epoch-demo",
				}),
				result_json: null,
			},
			events: [
				{
					id: "task-starred-reconcile-event-1",
					event_type: "task.progress",
					payload_json: JSON.stringify({
						processed_pages: 8,
						processed_items: 576,
						total_count_at_start: 2880,
					}),
					created_at: NOW,
				},
			],
			event_meta: {
				returned: 1,
				total: 1,
				limit: 50,
				truncated: false,
			},
			diagnostics: null,
		},
		"task-starred-delta-0840": {
			task: {
				...scheduledRuns[1],
				payload_json: JSON.stringify({
					user_id: USER_ID,
					trigger: "schedule",
					github_connection_id: "github-connection-demo",
				}),
				result_json: JSON.stringify({
					user_id: USER_ID,
					github_connection_id: "github-connection-demo",
					items_observed: 14,
				}),
			},
			events: [],
			event_meta: {
				returned: 0,
				total: 0,
				limit: 50,
				truncated: false,
			},
			diagnostics: null,
		},
		"task-sync-releases": {
			task: {
				...realtimeTasks[1],
				source: "scheduler",
				payload_json: JSON.stringify({
					user_id: ADMIN_USER_ID,
					trigger: "schedule",
					schedule_key: "interval:10:1795485000",
					interval_minutes: 10,
				}),
				result_json: JSON.stringify({
					user_id: ADMIN_USER_ID,
					releases: 1500,
					repositories: 402,
					failed_count: 0,
					degraded: false,
					failure_reasons: {},
				}),
			},
			events: [],
			event_meta: {
				returned: 0,
				total: 0,
				limit: 50,
				truncated: false,
			},
			diagnostics: null,
		},
		"task-sync-subscriptions-history": {
			task: {
				id: "task-sync-subscriptions-history",
				task_type: "sync.subscriptions",
				task_group: null,
				legacy: true,
				status: "succeeded",
				source: "scheduler",
				requested_by: null,
				parent_task_id: null,
				cancel_requested: false,
				error_message: null,
				created_at: "2026-07-08T08:20:00+08:00",
				started_at: "2026-07-08T08:20:02+08:00",
				finished_at: "2026-07-08T08:22:00+08:00",
				updated_at: "2026-07-08T08:22:00+08:00",
				payload_json: JSON.stringify({
					trigger: "schedule",
					schedule_key: "interval:10:1795484400",
				}),
				result_json: JSON.stringify({
					collect: { total_users: 28 },
					release: { succeeded_repos: 88, failed_repos: 2 },
					social: { failed_users: 0 },
					notifications: { failed_users: 0, notifications: 41 },
					releases_written: 140,
					critical_events: 0,
				}),
			},
			events: [],
			event_meta: {
				returned: 0,
				total: 0,
				limit: 50,
				truncated: false,
			},
			diagnostics: buildTaskDiagnostics(),
		},
		"task-sync-subscriptions": {
			task: {
				...realtimeTasks[0],
				payload_json: JSON.stringify({
					trigger: "manual",
					scope: "all-followed-releases",
				}),
				result_json: null,
			},
			events: [
				{
					id: "task-evt-1",
					event_type: "task.progress",
					payload_json: JSON.stringify({
						stage: "release_summary",
						succeeded: 88,
						total: 92,
					}),
					created_at: NOW,
				},
			],
			event_meta: {
				returned: 1,
				total: 1,
				limit: 50,
				truncated: false,
			},
			diagnostics: buildTaskDiagnostics(),
		},
	};

	const overview: AdminJobsOverviewResponse = {
		queued: 1,
		running: 2,
		failed_24h: 1,
		succeeded_24h: 19,
		generated_at: "2026-07-08T09:58:00+08:00",
		queues: [
			{
				key: "star",
				label: "星标与账号采集",
				oldest_wait_seconds: 12,
				failed_24h: 0,
				sources: [
					{
						source: "job_tasks",
						state: "ok",
						awaiting_plan: null,
						queued: 0,
						running: 1,
						awaiting_session: 0,
						blocked: null,
					},
					{
						source: "star_sync_epochs",
						state: "ok",
						awaiting_plan: null,
						queued: 1,
						running: 0,
						awaiting_session: null,
						blocked: null,
					},
				],
			},
			{
				key: "release",
				label: "Release 同步与仓库刷新",
				oldest_wait_seconds: 48,
				failed_24h: 0,
				sources: [
					{
						source: "job_tasks",
						state: "ok",
						awaiting_plan: null,
						queued: 0,
						running: 0,
						awaiting_session: 0,
						blocked: null,
					},
					{
						source: "repo_release_work_items",
						state: "ok",
						awaiting_plan: null,
						queued: 2,
						running: 0,
						awaiting_session: null,
						blocked: null,
					},
					{
						source: "repo_release_backoff",
						state: "ok",
						awaiting_plan: null,
						queued: 1,
						running: 0,
						awaiting_session: null,
						blocked: null,
					},
				],
			},
			{
				key: "brief",
				label: "日报",
				oldest_wait_seconds: 120,
				failed_24h: 0,
				sources: [
					{
						source: "job_tasks",
						state: "ok",
						awaiting_plan: null,
						queued: 0,
						running: 1,
						awaiting_session: 0,
						blocked: null,
					},
					{
						// One unreadable source keeps the "来源不可用" badge and the
						// per-source failure rendering in the demo data.
						source: "briefs_backlog",
						state: "unavailable",
						awaiting_plan: null,
						queued: 0,
						running: 0,
						awaiting_session: null,
						blocked: null,
					},
				],
			},
			{
				key: "polish",
				label: "润色",
				oldest_wait_seconds: 96,
				failed_24h: 1,
				sources: [
					{
						source: "job_tasks",
						state: "ok",
						awaiting_plan: null,
						queued: 0,
						running: 0,
						awaiting_session: 0,
						blocked: null,
					},
					{
						source: "content_work_items",
						state: "ok",
						awaiting_plan: null,
						queued: 3,
						running: 0,
						awaiting_session: null,
						blocked: 1,
					},
				],
			},
			{
				key: "ops",
				label: "运维",
				oldest_wait_seconds: null,
				failed_24h: 0,
				sources: [
					{
						source: "job_tasks",
						state: "ok",
						awaiting_plan: null,
						queued: 0,
						running: 0,
						awaiting_session: 0,
						blocked: null,
					},
				],
			},
		],
	};
	return {
		overview,
		queueHistory: {
			"24h": buildQueueHistory(overview, "24h", 288, 5),
			// The server serves 7d at five-minute buckets; 12h waves keep their
			// shape once 2016 points are drawn into a few hundred pixels.
			"7d": buildQueueHistory(overview, "7d", 2016, 5),
		},
		realtimeTasks,
		scheduledRuns,
		subscriptionRuns,
		syncRuntimeConfig: {
			sync_auto_fetch_interval_minutes: 60,
			star_sync_delta_interval_minutes: 30,
			star_sync_full_sweep_interval_minutes: 1440,
			star_sync: {
				last_delta_completed_at: "2026-07-08T08:40:00+08:00",
				last_full_sweep_completed_at: "2026-07-07T08:40:00+08:00",
				active_epochs: [
					{
						github_connection_id: "github-connection-demo",
						processed_pages: 8,
						processed_items: 576,
						total_count_at_start: 2880,
						completion_percent: 20,
						next_slice_not_before: "2026-07-08T08:46:00+08:00",
					},
				],
			},
			retry_recent_failures_interval_minutes: 30,
			repo_release_worker_concurrency: 6,
			daily_brief_schedule_local_time: "06:00",
			recent_sync_tasks: [
				{
					id: "task-sync-releases",
					task_type: "sync.releases",
					task_group: "sync",
					legacy: false,
					status: "succeeded",
					source: "manual",
					skipped: false,
					duration_ms: 70123,
					created_at: "2026-07-08T08:42:00+08:00",
					started_at: "2026-07-08T08:42:02+08:00",
					finished_at: "2026-07-08T08:43:12+08:00",
				},
			],
		},
		webhookPushRuntimeConfig: {
			audit_interval_days: 7,
			last_started_at: "2026-07-07T06:00:00+08:00",
			next_started_at: "2026-07-14T06:00:00+08:00",
		},
		llmStatus: {
			scheduler_enabled: true,
			llm_models: ["gpt-5-mini", "gpt-4.1-mini"],
			selected_model_for_new_calls: "gpt-5-mini",
			max_concurrency: maxConcurrency,
			ai_model_context_limit: 120000,
			effective_model_input_limit: 120000,
			effective_model_input_limit_source: "admin_override",
			model_statuses: [
				{
					model: "gpt-5-mini",
					priority: 1,
					status: "ready",
					consecutive_final_failures: 0,
					relevant_failure_count: 0,
					cooldown_until: null,
					effective_input_limit: 120000,
					effective_input_limit_source: "admin_override",
				},
				{
					model: "gpt-4.1-mini",
					priority: 2,
					status: "ready",
					consecutive_final_failures: 0,
					relevant_failure_count: 0,
					cooldown_until: null,
					effective_input_limit: 120000,
					effective_input_limit_source: "admin_override",
				},
			],
			available_slots: Math.max(0, maxConcurrency - inFlightCalls),
			waiting_calls: waitingCalls,
			in_flight_calls: inFlightCalls,
			calls_24h: recentLlmCalls.length,
			failed_24h: recentLlmCalls.filter((call) => call.status === "failed")
				.length,
			avg_wait_ms_24h: roundedAverage(recentWaits),
			avg_duration_ms_24h: roundedAverage(recentDurations),
			last_success_at: latestFinishedAt(llmCalls, "succeeded"),
			last_failure_at: latestFinishedAt(llmCalls, "failed"),
			llm_recovery_enabled: false,
			llm_recovery_rollout_percent: 0,
		},
		llmActivity,
		llmCalls,
		taskDetails,
		llmCallDetails,
	};
}

function buildTaskStreams(): Record<
	string,
	{ delayMs: number; type: string; data?: unknown }[]
> {
	return {
		"task-demo-sync-all": [
			{
				delayMs: 120,
				type: "task.running",
				data: { task_id: "task-demo-sync-all" },
			},
			{
				delayMs: 420,
				type: "task.progress",
				data: { stage: "star_refreshed", succeeded: 14, total: 14 },
			},
			{
				delayMs: 980,
				type: "task.progress",
				data: { stage: "release_summary", succeeded: 24, total: 24 },
			},
			{
				delayMs: 1380,
				type: "task.progress",
				data: { stage: "social_summary", succeeded: 8, total: 8 },
			},
			{
				delayMs: 1820,
				type: "task.progress",
				data: { stage: "notifications_summary", succeeded: 4, total: 4 },
			},
			{
				delayMs: 2400,
				type: "task.completed",
				data: { status: "succeeded" },
			},
		],
		"task-demo-sync-inbox": [
			{
				delayMs: 120,
				type: "task.running",
				data: { task_id: "task-demo-sync-inbox" },
			},
			{
				delayMs: 720,
				type: "task.completed",
				data: { status: "succeeded" },
			},
		],
	};
}

function buildAdminJobsStream(): {
	delayMs: number;
	type: string;
	data?: unknown;
}[] {
	return [
		{
			delayMs: 1800,
			type: "job",
			data: {
				event_id: "job-evt-1",
				task_id: "task-sync-subscriptions",
				task_type: "sync.subscriptions",
				status: "running",
				event_type: "task.progress",
				created_at: NOW,
			},
		},
	];
}

function buildAdminRepoGovernance(
	adminJobs: DemoJobsModel,
): DemoModel["adminRepoGovernance"] {
	const settings = adminJobs.syncRuntimeConfig;
	const items: AdminRepoGovernanceListResponse["items"] = [
		{
			repo_id: 1,
			repo_full_name: OWNER_REPO_FULL_NAME,
			watcher_user_count: 24,
			watcher_repo_total_sum: 38,
			cached_stargazer_count: 412,
			priority_rank: 1,
			age_minutes: 4,
			age_bucket: "fresh",
			last_success_at: "2026-07-08T10:00:00+08:00",
			last_attempt_at: NOW,
			last_attempt_status: "succeeded",
			last_attempt_error: null,
		},
		{
			repo_id: 2,
			repo_full_name: DOCS_REPO_FULL_NAME,
			watcher_user_count: 12,
			watcher_repo_total_sum: 17,
			cached_stargazer_count: 96,
			priority_rank: 2,
			age_minutes: 120,
			age_bucket: "warm",
			last_success_at: "2026-07-08T08:00:00+08:00",
			last_attempt_at: "2026-07-08T09:20:03+08:00",
			last_attempt_status: "failed",
			last_attempt_error: "upstream timeout",
		},
	];

	const gridCells: AdminRepoGovernanceOverviewResponse["grid_cells"] =
		items.map((item) => ({
			repo_id: item.repo_id,
			age_bucket: item.age_bucket,
			age_minutes: item.age_minutes,
			last_attempt_status: item.last_attempt_status,
		}));

	return {
		overview: {
			summary: {
				dedup_repo_count: items.length,
				pressure_windows: 1.03,
				last_account_sync_at: "2026-07-08T09:58:00+08:00",
			},
			account_sync: {
				interval_minutes: settings.sync_auto_fetch_interval_minutes,
				active_users: 2,
				running: 0,
				coverage_ratio: 1.0,
			},
			grid_cells: gridCells,
		},
		list: {
			items,
			page: 1,
			page_size: 60,
			total: items.length,
		},
	};
}

function buildBindContext(): AuthBindContextResponse {
	return {
		linuxdo_available: true,
		pending_linuxdo: {
			linuxdo_user_id: 9527,
			username: "octo-linuxdo",
			name: "Octo LinuxDO",
			avatar_url: svgAvatarDataUrl("LD", "#ca8a04"),
			trust_level: 3,
			active: true,
			silenced: false,
		},
		pending_passkey: {
			label: "MacBook Pro Touch ID",
			created_at: "2026-07-08T09:00:00+08:00",
		},
	};
}

function buildAnnouncementDetail(): AnnouncementDetailResponse {
	return {
		repo_full_name: OWNER_REPO_FULL_NAME,
		discussion_number: 42,
		discussion_key: `${OWNER_REPO_FULL_NAME}#42`,
		repo_visual: OWNER_REPO_VISUAL,
		title: "公告：站内 discussion 阅读页已上线",
		body: "## What's changed\n\n- 公告进入站内详情页\n- 原文和润色共享同一阅读 lane",
		html_url: "https://github.com/octo-demo/release-lab/discussions/42",
		occurred_at: "2026-07-08T09:40:00+08:00",
		actor: {
			login: "octo-demo-owner",
			avatar_url: OWNER_REPO_VISUAL.owner_avatar_url,
			html_url: "https://github.com/octo-demo-owner",
		},
		smart: {
			lang: "zh-CN",
			status: "ready",
			title: "公告：站内阅读流已对齐",
			summary:
				"## 润色摘要\n\n- 默认进入润色 lane。\n- GitHub 仍作为外部 escape hatch。",
		},
	};
}

export function buildDemoModel(input: {
	sceneId: DemoSceneId;
	personaId: DemoPersonaId;
	includeOwnReleases: boolean;
	webhookScenario?: DemoWebhookScenario;
	publicationState: DemoPublicationState;
	githubConnectionHealth?: DemoGitHubConnectionHealth;
}): DemoModel {
	const me = buildMe(
		input.personaId,
		input.includeOwnReleases,
		input.sceneId === "paused-account-resume" ? "paused" : "enabled",
	);
	const profile = buildProfile(me, input.includeOwnReleases);
	const adminUsers = buildAdminUsers();
	const adminUserProfiles = buildAdminUserProfiles(adminUsers);
	const adminJobs = buildAdminJobs();

	return {
		me,
		profile,
		githubConnections: buildGitHubConnections(
			input.githubConnectionHealth ?? "healthy",
		),
		linuxdo: buildLinuxDo(),
		passkeys: buildPasskeys(),
		apiKeys: buildApiKeys(),
		reactionToken: buildReactionToken(),
		webhookPush: buildWebhookPushSettings(
			input.includeOwnReleases,
			input.webhookScenario ??
				(input.includeOwnReleases ? "waiting-registration" : "deleted"),
		),
		followingRepos: buildFollowingRepos(),
		personalRepos: buildPersonalRepos(),
		feed: buildFeed(input.includeOwnReleases),
		briefs: buildBriefs(),
		notifications: buildNotifications(),
		publicReleaseDetail: buildPublicReleaseDetail(),
		publicReleaseList: buildPublicReleaseList(),
		publicationStatus: buildPublicationStatus(input.publicationState),
		adminRepoGovernance: buildAdminRepoGovernance(adminJobs),
		bindContext: buildBindContext(),
		announcementDetail: buildAnnouncementDetail(),
		adminUsers,
		adminUserProfiles,
		adminJobs,
		taskStreams: buildTaskStreams(),
		adminJobsStream: buildAdminJobsStream(),
	};
}
