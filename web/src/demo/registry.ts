import {
	buildDashboardScopeHref,
	type DashboardScope,
} from "@/dashboard/routeState";
import { buildSettingsHref } from "@/settings/routeState";
import type {
	DemoAppShellState,
	DemoAdminJobsDataCase,
	DemoAdminJobsNetworkProfile,
	DemoGitHubConnectionHealth,
	DemoPolishRetryCase,
	DemoLandingAuthAction,
	DemoLandingBootState,
	DemoLandingCase,
	DemoLandingPasskeySupport,
	DemoNetworkMode,
	DemoPersonaId,
	DemoPublicationState,
	DemoScene,
	DemoSceneId,
	DemoShareState,
	DemoWebhookScenario,
} from "@/demo/types";

const repoScope: DashboardScope = {
	kind: "repo",
	owner: "octo-demo",
	repo: "release-lab",
};

export const LANDING_CASE_OPTIONS = [
	{ value: "default", label: "Default" },
	{ value: "custom", label: "Custom" },
	{ value: "github-redirect", label: "GitHub OAuth pending" },
	{ value: "linuxdo-redirect", label: "LinuxDO OAuth pending" },
	{ value: "passkey-authenticate", label: "Passkey sign-in pending" },
	{ value: "passkey-register", label: "Passkey creation pending" },
	{ value: "passkey-unsupported", label: "Passkey unsupported" },
	{ value: "auth-network-unavailable", label: "Auth network unavailable" },
] as const satisfies ReadonlyArray<{
	value: DemoLandingCase;
	label: string;
}>;

export const LANDING_AUTH_ACTION_OPTIONS = [
	{ value: "idle", label: "Idle" },
	{ value: "github", label: "GitHub OAuth pending" },
	{ value: "linuxdo", label: "LinuxDO OAuth pending" },
	{ value: "passkey-authenticate", label: "Passkey sign-in pending" },
	{ value: "passkey-register", label: "Passkey creation pending" },
] as const satisfies ReadonlyArray<{
	value: DemoLandingAuthAction;
	label: string;
}>;

export const LANDING_PASSKEY_SUPPORT_OPTIONS = [
	{ value: "supported", label: "Supported" },
	{ value: "unsupported", label: "Unsupported" },
] as const satisfies ReadonlyArray<{
	value: DemoLandingPasskeySupport;
	label: string;
}>;

export const LANDING_BOOT_STATE_OPTIONS = [
	{ value: "ready", label: "Ready" },
	{ value: "network-unavailable", label: "Network unavailable" },
] as const satisfies ReadonlyArray<{
	value: DemoLandingBootState;
	label: string;
}>;

export const APP_SHELL_STATE_OPTIONS = [
	{ value: "steady", label: "Steady" },
	{ value: "update", label: "Update available" },
	{ value: "resource-update", label: "App resources updated" },
	{ value: "install", label: "Installable" },
	{ value: "update-install", label: "Update and install" },
	{ value: "unknown", label: "Unknown version" },
] as const satisfies ReadonlyArray<{
	value: DemoAppShellState;
	label: string;
}>;

export const ADMIN_JOBS_DATA_CASE_OPTIONS = [
	{ value: "loaded", label: "Loaded" },
	{ value: "empty", label: "Empty" },
	{ value: "many", label: "Many" },
	{ value: "loading", label: "Loading" },
] as const satisfies ReadonlyArray<{
	value: DemoAdminJobsDataCase;
	label: string;
}>;

export const ADMIN_JOBS_NETWORK_PROFILE_OPTIONS = [
	{ value: "normal", label: "Normal" },
	{ value: "slow", label: "Slow" },
	{ value: "faulty", label: "Faulty" },
] as const satisfies ReadonlyArray<{
	value: DemoAdminJobsNetworkProfile;
	label: string;
}>;

export const WEBHOOK_SCENARIO_OPTIONS = [
	{ value: "waiting-registration", label: "等待注册" },
	{ value: "registering", label: "注册中" },
	{ value: "healthy-registered", label: "已注册" },
	{ value: "paused-retained", label: "暂停并保留 Hook" },
	{ value: "permission-paused", label: "权限暂停" },
	{ value: "archived-error", label: "仓库已归档" },
	{ value: "pat-scope-excluded", label: "PAT 权限不覆盖" },
	{ value: "out-of-scope", label: "已移出范围" },
	{ value: "temporary-error", label: "暂时错误" },
	{ value: "delete-pending", label: "删除中" },
	{ value: "deleted", label: "已删除" },
	{ value: "multi-owner", label: "多 Owner 分组" },
	{ value: "non-actionable-mixed", label: "不可操作状态" },
] as const satisfies ReadonlyArray<{
	value: DemoWebhookScenario;
	label: string;
}>;

export const GITHUB_CONNECTION_HEALTH_OPTIONS = [
	{ value: "healthy", label: "健康" },
	{ value: "auth-invalid", label: "需要重新授权" },
] as const satisfies ReadonlyArray<{
	value: DemoGitHubConnectionHealth;
	label: string;
}>;

type DemoLandingControls = Pick<
	DemoShareState,
	"landingAuthAction" | "landingPasskeySupport" | "landingBootState"
>;

const DEFAULT_LANDING_CONTROLS: DemoLandingControls = {
	landingAuthAction: "idle",
	landingPasskeySupport: "supported",
	landingBootState: "ready",
};

export function getLandingCaseControls(
	landingCase: DemoLandingCase,
): DemoLandingControls {
	switch (landingCase) {
		case "github-redirect":
			return { ...DEFAULT_LANDING_CONTROLS, landingAuthAction: "github" };
		case "linuxdo-redirect":
			return { ...DEFAULT_LANDING_CONTROLS, landingAuthAction: "linuxdo" };
		case "passkey-authenticate":
			return {
				...DEFAULT_LANDING_CONTROLS,
				landingAuthAction: "passkey-authenticate",
			};
		case "passkey-register":
			return {
				...DEFAULT_LANDING_CONTROLS,
				landingAuthAction: "passkey-register",
			};
		case "passkey-unsupported":
			return {
				...DEFAULT_LANDING_CONTROLS,
				landingPasskeySupport: "unsupported",
			};
		case "auth-network-unavailable":
			return {
				...DEFAULT_LANDING_CONTROLS,
				landingBootState: "network-unavailable",
			};
		case "custom":
		case "default":
			return { ...DEFAULT_LANDING_CONTROLS };
	}
}

export const DEMO_SCENES: DemoScene[] = [
	{
		id: "landing-welcome",
		title: "Landing",
		description: "匿名 landing 与登录入口。",
		path: "/",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "app-boot",
		title: "App Boot",
		description: "受控启动界面，固定停留在初始化状态。",
		path: "/",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "app-shell",
		title: "App Shell",
		description: "共享应用壳层的版本更新、安装和未知版本状态。",
		path: buildDashboardScopeHref(repoScope),
		defaultPersona: "member",
		personas: ["member", "admin", "guest"],
	},
	{
		id: "dashboard-overview",
		title: "Dashboard",
		description: "已登录用户的全局 Dashboard，汇总个人、关注与集合动态。",
		path: "/focus/",
		defaultPersona: "member",
		personas: ["member", "admin", "guest"],
	},
	{
		id: "dashboard-repo-publish",
		title: "Dashboard · Repository",
		description: "单仓库 scope 原始信息流、发布控制与 simulated sync。",
		path: buildDashboardScopeHref(repoScope),
		defaultPersona: "member",
		personas: ["member", "admin", "guest"],
	},
	{
		id: "dashboard-polish-retry",
		title: "Dashboard · 润色重试",
		description:
			"润色失败后点击重试，内容区改为润色占位，直到请求结束都不回退原文。",
		path: `${buildDashboardScopeHref(repoScope, "releases")}&d_polish=pending-forever`,
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "dashboard-command-search",
		title: "Command Palette · Search",
		description: "打开命令面板并展示本地搜索结果、lane 命中与仓库结果。",
		path: `${buildDashboardScopeHref(repoScope)}?palette=search`,
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "dashboard-command-building",
		title: "Command Palette · Indexing",
		description: "本地索引渐进建立中，展示可用的部分搜索结果与状态提示。",
		path: `${buildDashboardScopeHref(repoScope)}?palette=search&index_status=building`,
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "dashboard-command-paused",
		title: "Command Palette · Low Disk",
		description: "磁盘空间不足时暂停索引，展示可理解的降级状态。",
		path: `${buildDashboardScopeHref(repoScope)}?palette=search&index_status=paused_low_disk`,
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "dashboard-command-actions",
		title: "Command Palette · Actions",
		description: "打开命令面板的 actions 模式，体验导航、同步与日报确认。",
		path: `${buildDashboardScopeHref(repoScope)}?palette=actions`,
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "dashboard-command-admin",
		title: "Command Palette · Admin",
		description: "管理员命令面板，仅显示进入管理台的受控 action。",
		path: `${buildDashboardScopeHref(repoScope)}?palette=admin`,
		defaultPersona: "admin",
		personas: ["admin"],
	},
	{
		id: "settings-my-releases",
		title: "Settings",
		description: "设置页深链到“我的发布”，带 simulated save。",
		path: buildSettingsHref("my-releases"),
		defaultPersona: "member",
		personas: ["member", "admin", "guest"],
	},
	{
		id: "public-release-ready",
		title: "Public Release",
		description: "公开 Release 详情页，验证匿名可读与 mock-only 数据。",
		path: "/public/octo-demo/release-lab/releases/tag/v2.31.0",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "public-release-highlight-discrete",
		title: "Release Highlights",
		description: "公开 Release 离散高亮、gap 与浮动导航。",
		path: "/octo-demo/release-lab/releases?highlight=tag%3Av2.31.0&highlight=id%3A291058021&highlight=tag%3Av2.17.0&highlight_active=id%3A291058021",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "public-release-highlight-range",
		title: "Release Range",
		description: "公开 Release 长范围、active 居中与双向浏览。",
		path: "/octo-demo/release-lab/releases?highlight_start=tag%3Av2.31.0&highlight_end=id%3A291058010&highlight_active=id%3A291058019",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "admin-panel-users",
		title: "Admin Panel",
		description: "用户治理页，支持 simulated role / disabled / profile save。",
		path: "/admin/users",
		defaultPersona: "admin",
		personas: ["admin", "member", "guest"],
	},
	{
		id: "admin-dashboard-overview",
		title: "Admin Dashboard",
		description: "后台业务与任务汇总仪表盘。",
		path: "/admin/",
		defaultPersona: "admin",
		personas: ["admin"],
	},
	{
		id: "admin-repos-overview",
		title: "Admin Repos",
		description: "后台仓库刷新治理、账号同步覆盖与老化列表。",
		path: "/admin/repos",
		defaultPersona: "admin",
		personas: ["admin"],
	},
	{
		id: "admin-jobs-running",
		title: "Admin Jobs",
		description: "任务中心运行态、设置保存与流式刷新入口。",
		path: "/admin/jobs",
		defaultPersona: "admin",
		personas: ["admin", "member", "guest"],
	},
	{
		id: "bind-github-pending",
		title: "Bind GitHub",
		description: "LinuxDO / Passkey 待绑定 GitHub 的受控状态。",
		path: "/bind/github?linuxdo=connected&passkey=created",
		defaultPersona: "guest",
		personas: ["guest", "member"],
	},
	{
		id: "announcement-detail",
		title: "Announcement Detail",
		description: "公告 discussion 详情与润色 lane。",
		path: "/octo-demo/release-lab/discussions/42?from=feed",
		defaultPersona: "member",
		personas: ["member", "admin"],
	},
	{
		id: "not-found",
		title: "Not Found",
		description: "应用壳层启动后的未知路由 404 页面。",
		path: "/demo-missing-route",
		defaultPersona: "guest",
		personas: ["guest", "member", "admin"],
	},
	{
		id: "paused-account-resume",
		title: "Paused Account",
		description: "账号暂停后的自助恢复与访问同步状态。",
		path: "/account/paused",
		defaultPersona: "member",
		personas: ["member"],
	},
];

const DEMO_SCENE_BY_ID = new Map<string, DemoScene>(
	DEMO_SCENES.map((scene) => [scene.id, scene]),
);

function normalizeBasepath(basepath: string) {
	if (!basepath || basepath === "/") return "";
	return basepath.endsWith("/") ? basepath.slice(0, -1) : basepath;
}

export function getDemoScene(sceneId: DemoSceneId) {
	return (
		DEMO_SCENE_BY_ID.get(sceneId) ?? DEMO_SCENE_BY_ID.get("landing-welcome")!
	);
}

export function resolveDefaultSceneId(
	pathname: string,
	basepath: string,
): DemoSceneId {
	const normalizedBasepath = normalizeBasepath(basepath);
	const normalizedPath =
		normalizedBasepath && pathname.startsWith(normalizedBasepath)
			? pathname.slice(normalizedBasepath.length) || "/"
			: pathname || "/";

	if (normalizedPath === "/admin/" || normalizedPath === "/admin") {
		return "admin-dashboard-overview";
	}
	if (normalizedPath.startsWith("/admin/repos")) return "admin-repos-overview";
	if (normalizedPath.startsWith("/admin/jobs")) return "admin-jobs-running";
	if (normalizedPath.startsWith("/admin")) return "admin-panel-users";
	if (normalizedPath.startsWith("/bind/github")) return "bind-github-pending";
	if (normalizedPath.includes("/discussions/")) return "announcement-detail";
	if (normalizedPath.startsWith("/account/paused"))
		return "paused-account-resume";
	if (normalizedPath.startsWith("/settings")) return "settings-my-releases";
	if (normalizedPath.startsWith("/public/")) return "public-release-ready";
	if (normalizedPath.startsWith("/focus/repo/"))
		return "dashboard-repo-publish";
	if (normalizedPath.startsWith("/focus/")) return "dashboard-overview";
	return "landing-welcome";
}

export function normalizePersonaId(
	value: string | null | undefined,
	fallback: DemoPersonaId,
): DemoPersonaId {
	if (value === "guest" || value === "member" || value === "admin") {
		return value;
	}
	return fallback;
}

export function normalizePolishRetryCase(
	value: string | null | undefined,
): DemoPolishRetryCase {
	return value === "pending-forever" ? "pending-forever" : "off";
}

export function normalizeNetworkMode(
	value: string | null | undefined,
): DemoNetworkMode {
	if (value === "slow" || value === "faulty" || value === "readable-loading") {
		return value;
	}
	return "normal";
}

export function normalizeAdminJobsDataCase(
	value: string | null | undefined,
): DemoAdminJobsDataCase {
	return value === "empty" || value === "many" || value === "loading"
		? value
		: "loaded";
}

export function normalizeAdminJobsNetworkProfile(
	value: string | null | undefined,
): DemoAdminJobsNetworkProfile {
	return value === "slow" || value === "faulty" ? value : "normal";
}

export function normalizeLandingCase(
	value: string | null | undefined,
): DemoLandingCase {
	return LANDING_CASE_OPTIONS.some((option) => option.value === value)
		? (value as DemoLandingCase)
		: "default";
}

function normalizeLandingAuthAction(
	value: string | null | undefined,
	fallback: DemoLandingAuthAction,
): DemoLandingAuthAction {
	return LANDING_AUTH_ACTION_OPTIONS.some((option) => option.value === value)
		? (value as DemoLandingAuthAction)
		: fallback;
}

function normalizeLandingPasskeySupport(
	value: string | null | undefined,
	fallback: DemoLandingPasskeySupport,
): DemoLandingPasskeySupport {
	return LANDING_PASSKEY_SUPPORT_OPTIONS.some(
		(option) => option.value === value,
	)
		? (value as DemoLandingPasskeySupport)
		: fallback;
}

function normalizeLandingBootState(
	value: string | null | undefined,
	fallback: DemoLandingBootState,
): DemoLandingBootState {
	return LANDING_BOOT_STATE_OPTIONS.some((option) => option.value === value)
		? (value as DemoLandingBootState)
		: fallback;
}

export function normalizePublicationState(
	value: string | null | undefined,
): DemoPublicationState {
	return value === "published" ? "published" : "unpublished";
}

export function normalizeWebhookScenario(
	value: string | null | undefined,
	fallback: DemoWebhookScenario,
): DemoWebhookScenario {
	return WEBHOOK_SCENARIO_OPTIONS.some((option) => option.value === value)
		? (value as DemoWebhookScenario)
		: fallback;
}

export function normalizeAppShellState(
	value: string | null | undefined,
): DemoAppShellState {
	return APP_SHELL_STATE_OPTIONS.some((option) => option.value === value)
		? (value as DemoAppShellState)
		: "steady";
}

export function normalizeGitHubConnectionHealth(
	value: string | null | undefined,
): DemoGitHubConnectionHealth {
	return GITHUB_CONNECTION_HEALTH_OPTIONS.some(
		(option) => option.value === value,
	)
		? (value as DemoGitHubConnectionHealth)
		: "healthy";
}

export function demoSceneSupportsGitHubConnectionHealth(
	sceneId: DemoSceneId,
): boolean {
	return sceneId === "settings-my-releases" || sceneId === "dashboard-overview";
}

export function readDemoShareState(url: URL, basepath: string): DemoShareState {
	const sceneIdRaw = url.searchParams.get("demo") as DemoSceneId | null;
	const sceneId = DEMO_SCENE_BY_ID.has(sceneIdRaw ?? "")
		? (sceneIdRaw as DemoSceneId)
		: resolveDefaultSceneId(url.pathname, basepath);
	const defaults = buildDefaultDemoShareState(sceneId);
	const landingCase = normalizeLandingCase(url.searchParams.get("d_case"));
	const landingCaseControls = getLandingCaseControls(landingCase);
	const webhookScenario = normalizeWebhookScenario(
		url.searchParams.get("d_webhook"),
		defaults.webhookScenario,
	);

	return {
		sceneId,
		personaId: normalizePersonaId(
			url.searchParams.get("d_persona"),
			defaults.personaId,
		),
		networkMode: normalizeNetworkMode(url.searchParams.get("d_net")),
		includeOwnReleases:
			url.searchParams.get("d_own") === "1" ||
			(sceneId === "settings-my-releases" && webhookScenario !== "deleted"),
		webhookScenario,
		publicationState: normalizePublicationState(url.searchParams.get("d_pub")),
		landingCase,
		landingAuthAction: normalizeLandingAuthAction(
			url.searchParams.get("d_auth"),
			landingCaseControls.landingAuthAction,
		),
		landingPasskeySupport: normalizeLandingPasskeySupport(
			url.searchParams.get("d_passkey"),
			landingCaseControls.landingPasskeySupport,
		),
		landingBootState: normalizeLandingBootState(
			url.searchParams.get("d_auth_boot"),
			landingCaseControls.landingBootState,
		),
		appShellState: normalizeAppShellState(url.searchParams.get("d_shell")),
		controlsHidden: url.searchParams.get("d_controls") === "hidden",
		contentDataCase:
			sceneId === "admin-jobs-running"
				? normalizeAdminJobsDataCase(url.searchParams.get("d_content_case"))
				: "loaded",
		contentNetworkProfile:
			sceneId === "admin-jobs-running"
				? normalizeAdminJobsNetworkProfile(
						url.searchParams.get("d_content_net"),
					)
				: "normal",
		llmDataCase:
			sceneId === "admin-jobs-running"
				? normalizeAdminJobsDataCase(url.searchParams.get("d_llm_case"))
				: "loaded",
		llmNetworkProfile:
			sceneId === "admin-jobs-running"
				? normalizeAdminJobsNetworkProfile(url.searchParams.get("d_llm_net"))
				: "normal",
		polishRetryCase: normalizePolishRetryCase(url.searchParams.get("d_polish")),
		githubConnectionHealth: demoSceneSupportsGitHubConnectionHealth(sceneId)
			? normalizeGitHubConnectionHealth(url.searchParams.get("d_gh_health"))
			: "healthy",
	};
}

export function buildDefaultDemoShareState(
	sceneId: DemoSceneId,
): DemoShareState {
	const scene = getDemoScene(sceneId);
	return {
		sceneId,
		personaId: scene.defaultPersona,
		networkMode: "normal",
		includeOwnReleases: false,
		webhookScenario:
			sceneId === "settings-my-releases" ? "deleted" : "waiting-registration",
		publicationState: "unpublished",
		landingCase: "default",
		...DEFAULT_LANDING_CONTROLS,
		appShellState: "steady",
		controlsHidden: false,
		contentDataCase: "loaded",
		contentNetworkProfile: "normal",
		llmDataCase: "loaded",
		llmNetworkProfile: "normal",
		polishRetryCase: "off",
		githubConnectionHealth: "healthy",
	};
}

export function applyDemoShareStateToSearchParams(
	target: URLSearchParams,
	state: DemoShareState,
) {
	target.delete("demo");
	for (const key of Array.from(target.keys())) {
		if (key.startsWith("d_")) {
			target.delete(key);
		}
	}

	target.set("demo", state.sceneId);
	target.set("d_persona", state.personaId);
	if (state.networkMode !== "normal") {
		target.set("d_net", state.networkMode);
	}
	if (state.includeOwnReleases) {
		target.set("d_own", "1");
	}
	if (
		state.sceneId === "settings-my-releases" &&
		state.webhookScenario !== "deleted"
	) {
		target.set("d_webhook", state.webhookScenario);
	}
	if (state.publicationState === "published") {
		target.set("d_pub", "published");
	}
	const landingCaseControls = getLandingCaseControls(state.landingCase);
	if (state.landingCase !== "default") {
		target.set("d_case", state.landingCase);
	}
	if (state.landingAuthAction !== landingCaseControls.landingAuthAction) {
		target.set("d_auth", state.landingAuthAction);
	}
	if (
		state.landingPasskeySupport !== landingCaseControls.landingPasskeySupport
	) {
		target.set("d_passkey", state.landingPasskeySupport);
	}
	if (state.landingBootState !== landingCaseControls.landingBootState) {
		target.set("d_auth_boot", state.landingBootState);
	}
	if (state.appShellState !== "steady") {
		target.set("d_shell", state.appShellState);
	}
	if (state.controlsHidden) {
		target.set("d_controls", "hidden");
	}
	if (state.sceneId === "admin-jobs-running") {
		if (state.contentDataCase !== "loaded") {
			target.set("d_content_case", state.contentDataCase);
		}
		if (state.contentNetworkProfile !== "normal") {
			target.set("d_content_net", state.contentNetworkProfile);
		}
		if (state.llmDataCase !== "loaded") {
			target.set("d_llm_case", state.llmDataCase);
		}
		if (state.llmNetworkProfile !== "normal") {
			target.set("d_llm_net", state.llmNetworkProfile);
		}
	}
	if (
		demoSceneSupportsGitHubConnectionHealth(state.sceneId) &&
		state.githubConnectionHealth !== "healthy"
	) {
		target.set("d_gh_health", state.githubConnectionHealth);
	}
	return target;
}

export function buildDemoHref(state: DemoShareState, basepath: string): string {
	const scene = getDemoScene(state.sceneId);
	const [scenePath, sceneSearch = ""] = scene.path.split("?", 2);
	const params = new URLSearchParams(sceneSearch);
	applyDemoShareStateToSearchParams(params, state);
	const path = `${normalizeBasepath(basepath)}${scenePath}` || "/";
	const query = params.toString();
	return query ? `${path}?${query}` : path;
}

export function copyDemoSearchParams(
	source: URLSearchParams,
	target: URLSearchParams,
) {
	for (const [key, value] of source.entries()) {
		if (key !== "demo" && !key.startsWith("d_")) continue;
		if (target.has(key)) continue;
		target.set(key, value);
	}
	return target;
}

export function readCurrentDemoSearchParams(search?: string) {
	if (typeof search === "string") {
		return new URLSearchParams(
			search.startsWith("?") ? search.slice(1) : search,
		);
	}
	if (typeof window === "undefined") {
		return new URLSearchParams();
	}
	return new URLSearchParams(window.location.search);
}

export function buildCurrentDemoSearchObject(search?: string) {
	const params = readCurrentDemoSearchParams(search);
	const demoOnly = new URLSearchParams();
	copyDemoSearchParams(params, demoOnly);
	const entries = Array.from(demoOnly.entries());
	return entries.length > 0 ? Object.fromEntries(entries) : undefined;
}

function hrefDeclaresDemoState(params: URLSearchParams) {
	if (params.has("demo")) {
		return true;
	}

	return Array.from(params.keys()).some((key) => key.startsWith("d_"));
}

export function preserveCurrentDemoSearchInHref(href: string) {
	const next = new URL(href, window.location.origin);
	if (!hrefDeclaresDemoState(next.searchParams)) {
		copyDemoSearchParams(readCurrentDemoSearchParams(), next.searchParams);
	}
	return `${next.pathname}${next.search}${next.hash}`;
}

function resolveCurrentDemoBasepath() {
	return normalizeBasepath(__OCTO_RILL_ROUTER_BASEPATH__ || "/");
}

export function resolveDemoNativeHref(href: string) {
	if (typeof window === "undefined") {
		return href;
	}

	const next = new URL(href, window.location.origin);
	if (next.origin !== window.location.origin) {
		return href;
	}

	const basepath = resolveCurrentDemoBasepath();
	if (basepath) {
		if (next.pathname === "/") {
			next.pathname = `${basepath}/`;
		} else if (
			next.pathname !== basepath &&
			!next.pathname.startsWith(`${basepath}/`)
		) {
			next.pathname = `${basepath}${next.pathname}`;
		}
	}

	if (!hrefDeclaresDemoState(next.searchParams)) {
		copyDemoSearchParams(readCurrentDemoSearchParams(), next.searchParams);
	}
	return `${next.pathname}${next.search}${next.hash}`;
}

export const DEMO_PANEL_LAYOUT_STORAGE_KEY = "octo-rill.demo.panel-layout.v1";
