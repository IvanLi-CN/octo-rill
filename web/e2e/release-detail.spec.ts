import {
	type Locator,
	type Page,
	type Route,
	expect,
	test,
} from "@playwright/test";

import { buildMockMeResponse } from "./mockApi";

function svgDataUrl(label: string, background: string, foreground = "#ffffff") {
	return `data:image/svg+xml;utf8,${encodeURIComponent(
		`<svg xmlns="http://www.w3.org/2000/svg" width="240" height="240" viewBox="0 0 240 240"><rect width="240" height="240" rx="36" fill="${background}"/><text x="120" y="132" font-family="Inter,Arial,sans-serif" font-size="44" font-weight="700" text-anchor="middle" fill="${foreground}">${label}</text></svg>`,
	)}`;
}

function socialPreviewDataUrl(title: string, accent: string, body: string) {
	return `data:image/svg+xml;utf8,${encodeURIComponent(
		`<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="640" viewBox="0 0 1280 640"><defs><linearGradient id="g" x1="0" x2="1" y1="0" y2="1"><stop offset="0%" stop-color="${accent}"/><stop offset="100%" stop-color="#0f172a"/></linearGradient></defs><rect width="1280" height="640" rx="48" fill="url(#g)"/><text x="112" y="224" font-family="Inter,Arial,sans-serif" font-size="82" font-weight="800" fill="#ffffff">${title}</text><text x="112" y="328" font-family="Inter,Arial,sans-serif" font-size="40" font-weight="600" fill="rgba(255,255,255,0.82)">${body}</text></svg>`,
	)}`;
}

type ApiOptions = {
	releaseId: string;
	detailTitle: string;
	feedTimestamp: string;
	detailPublishedAt: string;
	briefId: string;
	briefDate: string;
	briefWindowStart: string;
	briefWindowEnd: string;
	briefMarkdown: string;
	briefCreatedAt: string;
	detailBody?: string;
	withReactionFeed?: boolean;
	withReleaseFeed?: boolean;
	withReleaseFeedReactions?: boolean;
	aiDisabledFeed?: boolean;
	releaseFeedCount?: number;
	releaseFeedAppendCursor?: string | null;
	smartInitialReadyIds?: string[];
	smartInitialErrorIds?: string[];
	smartInitialAutoRetryableIds?: string[];
	smartInitialErrorPayloads?: Record<string, ContentErrorPayload>;
	smartResolveStatuses?: Record<string, "ready" | "missing" | "error">;
	smartResolveErrors?: Record<string, ContentErrorPayload>;
	smartResolveDelayMs?: number;
	smartResolveGate?: Promise<void>;
	releaseDetailSmartInitialStatus?:
		| "ready"
		| "missing"
		| "error"
		| "insufficient"
		| "incompatible";
};

type MockApiTracker = {
	resolveRequests: Array<{
		entityIds: string[];
		kinds: string[];
	}>;
};

type PendingGate = {
	wait: Promise<void>;
	release: () => void;
};

function createPendingGate(): PendingGate {
	let release = () => {};
	const wait = new Promise<void>((resolve) => {
		release = resolve;
	});
	return { wait, release };
}

type ContentErrorPayload = {
	error?: string | null;
	error_code?: string | null;
	error_summary?: string | null;
	error_detail?: string | null;
};

function buildCanonicalReleaseHref(
	owner: string,
	repo: string,
	tag: string,
	from = "briefs",
) {
	return `/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/tag/${encodeURIComponent(tag)}?from=${encodeURIComponent(from)}`;
}

function json(route: Route, payload: unknown, status = 200) {
	return route.fulfill({
		status,
		contentType: "application/json",
		body: JSON.stringify(payload),
	});
}

async function expectNoHorizontalOverflow(locator: Locator) {
	const metrics = await locator.evaluate((node) => {
		if (!(node instanceof HTMLElement)) {
			throw new Error("expected HTMLElement");
		}
		const firstLink = node.querySelector("a");
		return {
			clientWidth: node.clientWidth,
			scrollWidth: node.scrollWidth,
			firstLinkOverflowWrap:
				firstLink instanceof HTMLElement
					? window.getComputedStyle(firstLink).overflowWrap
					: null,
		};
	});

	expect(metrics.firstLinkOverflowWrap).toBe("anywhere");
	expect(metrics.scrollWidth - metrics.clientWidth).toBeLessThanOrEqual(1);
}

function makeReleaseFeedId(index: number) {
	return `200${`${index + 1}`.padStart(2, "0")}`;
}

function makeReleaseFeedItems(
	count: number,
	options?: {
		releaseIds?: string[];
		smartInitialReadyIds?: string[];
		smartInitialErrorIds?: string[];
		smartInitialAutoRetryableIds?: string[];
		smartInitialErrorPayloads?: Record<string, ContentErrorPayload>;
		aiDisabled?: boolean;
		withReactions?: boolean;
	},
) {
	const smartInitialReadyIds = new Set(options?.smartInitialReadyIds ?? []);
	const smartInitialErrorIds = new Set(options?.smartInitialErrorIds ?? []);
	const smartInitialAutoRetryableIds = new Set(
		options?.smartInitialAutoRetryableIds ?? [],
	);
	const aiDisabled = options?.aiDisabled === true;
	const withReactions = options?.withReactions === true;
	return Array.from({ length: count }, (_, index) => {
		const releaseId = options?.releaseIds?.[index] ?? makeReleaseFeedId(index);
		const smartReady = smartInitialReadyIds.has(releaseId);
		const smartPayload = makeFeedSmartPayload(releaseId);
		return {
			kind: "release",
			ts: `2026-02-22T${`${(index % 10) + 10}`.padStart(2, "0")}:22:33Z`,
			id: releaseId,
			repo_full_name: "owner/repo",
			repo_visual: {
				owner_avatar_url: svgDataUrl("OR", "#2563eb"),
				open_graph_image_url: socialPreviewDataUrl(
					"Owner Repo",
					"#1d4ed8",
					"feed social preview",
				),
				uses_custom_open_graph_image: true,
			},
			title: `Release ${releaseId}`,
			body: [
				`- lane ${index + 1} keeps current-screen work first`,
				"- next-screen requests should submit in parallel",
				"- secondary prefetch continues within token budget",
			].join("\n"),
			body_truncated: false,
			subtitle: null,
			reason: null,
			subject_type: null,
			html_url: `https://github.com/owner/repo/releases/tag/v${releaseId}`,
			unread: null,
			smart: aiDisabled
				? {
						lang: "zh-CN",
						status: "disabled",
						title: null,
						summary: null,
					}
				: smartReady
					? {
							lang: "zh-CN",
							status: "ready",
							title: smartPayload.title_zh,
							summary: smartPayload.body_md,
							auto_translate: true,
						}
					: smartInitialErrorIds.has(releaseId)
						? {
								lang: "zh-CN",
								status: "error",
								title: null,
								summary: null,
								error_code:
									options?.smartInitialErrorPayloads?.[releaseId]?.error_code ??
									null,
								error_summary:
									options?.smartInitialErrorPayloads?.[releaseId]
										?.error_summary ?? null,
								error_detail:
									options?.smartInitialErrorPayloads?.[releaseId]
										?.error_detail ?? null,
								auto_translate: smartInitialAutoRetryableIds.has(releaseId),
							}
						: {
								lang: "zh-CN",
								status: "missing",
								title: null,
								summary: null,
							},
			reactions: withReactions
				? {
						counts: {
							plus1: 2,
							laugh: 0,
							heart: 0,
							hooray: 0,
							rocket: 0,
							eyes: 0,
						},
						viewer: {
							plus1: false,
							laugh: false,
							heart: false,
							hooray: false,
							rocket: false,
							eyes: false,
						},
						status: "ready",
					}
				: null,
		};
	});
}

function makeFeedSmartPayload(
	releaseId: string,
	status: "ready" | "missing" | "error" = "ready",
	options?: {
		errorPayload?: ContentErrorPayload;
	},
) {
	const insufficient = status === "missing";
	const errorPayload = options?.errorPayload;
	return {
		producer_ref: `feed.smart:release:${releaseId}`,
		entity_id: releaseId,
		kind: "release_smart",
		variant: "feed_card",
		status,
		title_zh: status === "ready" ? `润色 ${releaseId}` : null,
		summary_md: null,
		body_md:
			status === "ready"
				? `- 润色 release ${releaseId} 的主要版本变化。\n- 方便快速理解这次发布的重点。`
				: null,
		error:
			status === "error"
				? (errorPayload?.error ?? "smart summary failed")
				: insufficient
					? "no_valuable_version_info"
					: null,
		error_code: status === "error" ? (errorPayload?.error_code ?? null) : null,
		error_summary:
			status === "error" ? (errorPayload?.error_summary ?? null) : null,
		error_detail:
			status === "error" ? (errorPayload?.error_detail ?? null) : null,
		work_item_id: `work-smart-${releaseId}`,
		batch_id: `batch-smart-${releaseId}`,
	};
}

function makeReleaseDetailSmartPayload(
	cfg: ApiOptions,
	status: "ready" | "missing" | "error" | "insufficient" | "incompatible",
) {
	if (status === "ready") {
		return {
			lang: "zh-CN",
			status: "ready" as const,
			title: `润色 ${cfg.releaseId}`,
			summary: `- 润色 release ${cfg.releaseId} 的主要版本变化。`,
			error_code: null,
			error_summary: null,
			error_detail: null,
		};
	}
	return {
		lang: "zh-CN",
		status,
		title: null,
		summary: null,
		error_code: status === "error" ? "smart_error" : null,
		error_summary: status === "error" ? "润色失败" : null,
		error_detail: status === "error" ? "smart summary failed" : null,
		auto_translate: status === "missing" ? undefined : false,
	};
}

async function installApiMocks(
	page: Page,
	options?: Partial<ApiOptions>,
): Promise<MockApiTracker> {
	const cfg: ApiOptions = {
		releaseId: "123",
		detailTitle: "Release 123",
		feedTimestamp: "2026-02-22T11:22:33Z",
		detailPublishedAt: "2026-02-22T11:22:33Z",
		briefId: "brief-2026-02-23",
		briefDate: "2026-02-23",
		briefWindowStart: "2026-02-22T00:00:00Z",
		briefWindowEnd: "2026-02-23T00:00:00Z",
		briefMarkdown: `[repo/v1.2.3](${buildCanonicalReleaseHref("owner", "repo", "v1.2.3")})`,
		briefCreatedAt: "2026-02-23T08:00:00Z",
		releaseFeedCount: 18,
		...options,
	};
	let reactionTokenConfigured = false;
	let reactionTokenMasked: string | null = null;
	let reactionTokenCheckedAt: string | null = null;
	const tracker: MockApiTracker = {
		resolveRequests: [],
	};

	await page.route("**/api/**", async (route) => {
		const req = route.request();
		const url = new URL(req.url());
		const { pathname } = url;

		if (req.method() === "GET" && pathname === "/api/me") {
			return json(
				route,
				buildMockMeResponse({
					id: "2f4k7m9p3x6c8v2a",
					github_user_id: 10,
					login: "octo",
					name: "Octo",
					avatar_url: null,
					email: null,
					is_admin: false,
				}),
			);
		}

		if (req.method() === "GET" && pathname === "/api/feed") {
			const cursor = url.searchParams.get("cursor");
			const items = cfg.withReactionFeed
				? [
						{
							kind: "release",
							ts: cfg.feedTimestamp,
							id: cfg.releaseId,
							repo_full_name: "owner/repo",
							repo_visual: {
								owner_avatar_url: svgDataUrl("OR", "#2563eb"),
								open_graph_image_url: socialPreviewDataUrl(
									"Owner Repo",
									"#1d4ed8",
									"feed social preview",
								),
								uses_custom_open_graph_image: true,
							},
							title: cfg.detailTitle,
							body: "- fix A\n- fix B",
							body_truncated: false,
							subtitle: null,
							reason: null,
							subject_type: null,
							html_url: "https://github.com/owner/repo/releases/tag/v1.2.3",
							unread: null,
							smart: {
								lang: "zh-CN",
								status: "ready",
								title: "润色 123",
								summary:
									"- 这一版主要聚焦 feed 卡片体验与版本阅读效率。\n- 同步补齐反馈按钮与浏览器端交互状态。",
							},
							reactions: {
								counts: {
									plus1: 2,
									laugh: 0,
									heart: 0,
									hooray: 0,
									rocket: 0,
									eyes: 0,
								},
								viewer: {
									plus1: false,
									laugh: false,
									heart: false,
									hooray: false,
									rocket: false,
									eyes: false,
								},
								status: "ready",
							},
						},
					]
				: cfg.withReleaseFeed
					? cursor && cfg.releaseFeedAppendCursor === cursor
						? makeReleaseFeedItems(1, {
								smartInitialErrorIds: cfg.smartInitialErrorIds,
								smartInitialAutoRetryableIds: cfg.smartInitialAutoRetryableIds,
								smartInitialErrorPayloads: cfg.smartInitialErrorPayloads,
								withReactions: cfg.withReleaseFeedReactions,
							})
						: makeReleaseFeedItems(cfg.releaseFeedCount ?? 18, {
								smartInitialReadyIds: cfg.smartInitialReadyIds,
								smartInitialErrorIds: cfg.smartInitialErrorIds,
								smartInitialAutoRetryableIds: cfg.smartInitialAutoRetryableIds,
								smartInitialErrorPayloads: cfg.smartInitialErrorPayloads,
								aiDisabled: cfg.aiDisabledFeed,
								withReactions: cfg.withReleaseFeedReactions,
							})
					: [];
			const nextCursor =
				cfg.withReleaseFeed &&
				!cursor &&
				cfg.releaseFeedAppendCursor &&
				items.length > 0
					? cfg.releaseFeedAppendCursor
					: null;
			return json(route, { items, next_cursor: nextCursor });
		}

		if (req.method() === "GET" && pathname === "/api/notifications") {
			return json(route, []);
		}

		if (req.method() === "GET" && pathname === "/api/briefs") {
			return json(route, [
				{
					id: cfg.briefId,
					date: cfg.briefDate,
					window_start: cfg.briefWindowStart,
					window_end: cfg.briefWindowEnd,
					effective_time_zone: "Asia/Shanghai",
					effective_local_boundary: "08:00",
					release_count: 1,
					release_ids: [cfg.releaseId],
					content_markdown: cfg.briefMarkdown,
					created_at: cfg.briefCreatedAt,
				},
			]);
		}

		if (req.method() === "GET" && pathname === "/api/reaction-token/status") {
			return json(route, {
				configured: reactionTokenConfigured,
				masked_token: reactionTokenMasked,
				check: {
					state: reactionTokenConfigured ? "valid" : "idle",
					message: reactionTokenConfigured ? "token is valid" : null,
					checked_at: reactionTokenCheckedAt,
				},
			});
		}

		if (req.method() === "POST" && pathname === "/api/reaction-token/check") {
			const body = req.postDataJSON() as { token?: string };
			const token = String(body.token ?? "");
			const valid = token.startsWith("ghp_") && token.length >= 12;
			return json(route, {
				state: valid ? "valid" : "invalid",
				message: valid ? "token is valid" : "token is invalid",
			});
		}

		if (req.method() === "PUT" && pathname === "/api/reaction-token") {
			const body = req.postDataJSON() as { token?: string };
			const token = String(body.token ?? "");
			reactionTokenConfigured = true;
			reactionTokenMasked = `${token.slice(0, 4)}****${token.slice(-4)}`;
			reactionTokenCheckedAt = "2026-02-21T16:00:00Z";
			return json(route, {
				configured: true,
				masked_token: reactionTokenMasked,
				check: {
					state: "valid",
					message: "token is valid",
					checked_at: reactionTokenCheckedAt,
				},
			});
		}

		if (
			req.method() === "POST" &&
			pathname === "/api/release/reactions/toggle"
		) {
			if (!reactionTokenConfigured) {
				return json(
					route,
					{
						error: {
							code: "pat_required",
							message: "release reactions require a GitHub PAT",
						},
					},
					400,
				);
			}
			return json(route, {
				reactions: {
					counts: {
						plus1: 3,
						laugh: 0,
						heart: 0,
						hooray: 0,
						rocket: 0,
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
					status: "ready",
				},
			});
		}

		if (
			req.method() === "GET" &&
			pathname === `/api/releases/${cfg.releaseId}/detail`
		) {
			return json(route, {
				release_id: cfg.releaseId,
				repo_full_name: "owner/repo",
				repo_visual: {
					owner_avatar_url: svgDataUrl("OR", "#2563eb"),
					open_graph_image_url: null,
					uses_custom_open_graph_image: false,
				},
				tag_name: "v1.2.3",
				previous_tag_name: "v1.2.2",
				name: cfg.detailTitle,
				body: cfg.detailBody ?? "- fix A\n- fix B",
				body_truncated: false,
				html_url: "https://github.com/owner/repo/releases/tag/v1.2.3",
				published_at: cfg.detailPublishedAt,
				is_prerelease: 0,
				is_draft: 0,
				smart: makeReleaseDetailSmartPayload(
					cfg,
					cfg.releaseDetailSmartInitialStatus ?? "insufficient",
				),
			});
		}

		if (
			req.method() === "GET" &&
			pathname.startsWith("/api/repos/") &&
			pathname.endsWith("/detail")
		) {
			const segments = pathname.split("/").filter(Boolean);
			if (
				segments.length === 8 &&
				segments[0] === "api" &&
				segments[1] === "repos" &&
				segments[4] === "releases" &&
				segments[5] === "tag"
			) {
				const owner = decodeURIComponent(segments[2] ?? "owner");
				const repo = decodeURIComponent(segments[3] ?? "repo");
				const tag = decodeURIComponent(segments[6] ?? "v1.2.3");
				return json(route, {
					release_id: cfg.releaseId,
					repo_full_name: `${owner}/${repo}`,
					repo_visual: {
						owner_avatar_url: svgDataUrl("OR", "#2563eb"),
						open_graph_image_url: null,
						uses_custom_open_graph_image: false,
					},
					tag_name: tag,
					previous_tag_name: "v1.2.2",
					name: cfg.detailTitle,
					body: cfg.detailBody ?? "- fix A\n- fix B",
					body_truncated: false,
					html_url: `https://github.com/${owner}/${repo}/releases/tag/${tag}`,
					published_at: cfg.detailPublishedAt,
					is_prerelease: 0,
					is_draft: 0,
					smart: makeReleaseDetailSmartPayload(
						cfg,
						cfg.releaseDetailSmartInitialStatus ?? "insufficient",
					),
				});
			}
		}

		if (req.method() === "POST" && pathname === "/api/translate/results") {
			const body = req.postDataJSON() as {
				items?: Array<{ entity_id?: string; kind?: string }>;
			};
			const items = body.items ?? [];
			const entityIds = items.map((item) => item.entity_id ?? "");
			const kinds = items.map((item) => item.kind ?? "");
			tracker.resolveRequests.push({ entityIds, kinds });
			if (
				cfg.smartResolveGate &&
				items.some((item) => item.kind === "release_smart")
			) {
				await cfg.smartResolveGate;
			} else if (
				cfg.smartResolveDelayMs &&
				items.some((item) => item.kind === "release_smart")
			) {
				await new Promise((resolve) =>
					setTimeout(resolve, cfg.smartResolveDelayMs),
				);
			}
			return json(route, {
				items: items.map((item) =>
					makeFeedSmartPayload(
						item.entity_id ?? "",
						cfg.smartResolveStatuses?.[item.entity_id ?? ""] ?? "ready",
						{
							errorPayload: cfg.smartResolveErrors?.[item.entity_id ?? ""],
						},
					),
				),
			});
		}

		return json(
			route,
			{ error: { message: `unhandled ${req.method()} ${pathname}` } },
			404,
		);
	});

	return tracker;
}

test("deep link with release id opens briefs tab and loads release detail", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseId: "289513858",
		briefId: "brief-2026-02-23",
		detailTitle: "Release 289513858",
	});

	await page.goto("/?release=289513858");
	await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);

	await expect(page).toHaveURL(
		/\/owner\/repo\/releases\/tag\/v1\.2\.3\?from=briefs$/,
	);
	const detailDialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(detailDialog).toBeVisible();
	await expect(detailDialog.getByText("owner/repo · v1.2.3")).toBeVisible();
	await expect(
		detailDialog.getByText("owner/repo", { exact: true }),
	).toBeVisible();
	await expect(
		detailDialog.getByRole("heading", { name: "Release 289513858" }),
	).toBeVisible();
	await expect(
		detailDialog.locator('[data-repo-visual-kind="owner_avatar"]').first(),
	).toBeVisible();

	await detailDialog.getByRole("button", { name: "关闭" }).click();
	await expect(page).toHaveURL(/\/briefs\?brief=brief-2026-02-23$/);
	await expect(detailDialog).toHaveCount(0);
	await expect(page.getByRole("tab", { name: "日报" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
});

test("release detail opened from a brief deep link restores the same brief on close", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseId: "289513858",
		briefId: "brief-2026-02-23",
	});

	await page.goto("/?tab=briefs&brief=brief-2026-02-23&release=289513858");
	await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);

	await expect(page).toHaveURL(
		/\/owner\/repo\/releases\/tag\/v1\.2\.3\?from=briefs&brief=brief-2026-02-23$/,
	);
	const detailDialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(detailDialog).toBeVisible();

	await detailDialog.getByRole("button", { name: "关闭" }).click();
	await expect(page).toHaveURL(/\/briefs\?brief=brief-2026-02-23$/);
	await expect(page.getByText("repo/v1.2.3")).toBeVisible();
	await expect(
		page.getByRole("button", { name: /#2026-02-23/ }),
	).toHaveAttribute("aria-pressed", "true");
});

test("detail dialog defaults to smart when smart content is ready", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseDetailSmartInitialStatus: "ready",
	});

	await page.goto("/?tab=briefs&release=123");
	const dialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(
		dialog.getByRole("tab", { name: "润色", selected: true }),
	).toBeVisible();
	await expect(dialog.getByRole("heading", { name: "润色 123" })).toBeVisible();
	await expect(
		dialog.getByText("润色 release 123 的主要版本变化。", { exact: true }),
	).toBeVisible();
});

test("detail smart loading replaces content with the polish placeholder", async ({
	page,
}) => {
	const smartResolveGate = createPendingGate();
	await installApiMocks(page, {
		releaseDetailSmartInitialStatus: "missing",
		smartResolveGate: smartResolveGate.wait,
	});

	await page.goto("/?tab=briefs&release=123");
	const dialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(
		dialog.getByRole("tab", { name: "润色中…", selected: true }),
	).toBeVisible();
	await expect(dialog.locator("[data-polish-pending]")).toBeVisible();
	await expect(
		dialog.getByText("正在重新润色，请稍候。", { exact: true }),
	).toBeVisible();
	// The original release notes must not stand in for the polish result.
	await expect(dialog.getByText("fix A", { exact: true })).toHaveCount(0);
	await expect(
		dialog.getByRole("heading", { name: "Release 123" }),
	).toHaveCount(0);
	smartResolveGate.release();
	await expect(dialog.getByRole("heading", { name: "润色 123" })).toBeVisible();
	await expect(
		dialog.getByText("润色 release 123 的主要版本变化。", { exact: true }),
	).toBeVisible();
});

test("detail retry swaps the error panel for the polish placeholder", async ({
	page,
}) => {
	const smartResolveGate = createPendingGate();
	await installApiMocks(page, {
		releaseDetailSmartInitialStatus: "error",
		smartResolveGate: smartResolveGate.wait,
	});

	await page.goto("/?tab=briefs&release=123");
	const dialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(dialog.getByRole("alert")).toBeVisible();
	await dialog.getByRole("button", { name: "重试润色" }).click();

	// While the retry is in flight the error surface must be gone, and the
	// original notes must not stand in for the pending polish result.
	await expect(dialog.locator("[data-polish-pending]")).toBeVisible();
	await expect(
		dialog.getByText("正在重新润色，请稍候。", { exact: true }),
	).toBeVisible();
	await expect(dialog.getByRole("alert")).toHaveCount(0);
	await expect(dialog.getByRole("button", { name: "重试润色" })).toHaveCount(0);
	await expect(dialog.getByText("fix A", { exact: true })).toHaveCount(0);

	// The original lane stays readable while the polish request is in flight.
	await dialog.getByRole("tab", { name: "原文" }).click();
	await expect(
		dialog.getByRole("heading", { name: "Release 123" }),
	).toBeVisible();
	await expect(dialog.locator("[data-polish-pending]")).toHaveCount(0);

	await dialog.getByRole("tab", { name: "润色" }).click();
	smartResolveGate.release();
	await expect(dialog.getByRole("heading", { name: "润色 123" })).toBeVisible();
});

test("detail keeps the format-incompatible panel inside the polish lane", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseDetailSmartInitialStatus: "incompatible",
	});

	await page.goto("/?tab=briefs&release=123");
	const dialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(
		dialog.getByText("润色结果格式不兼容", { exact: true }),
	).toBeVisible();
	// The original notes must never stand in for an unparseable polish result.
	await expect(dialog.getByText("fix A", { exact: true })).toHaveCount(0);
	await expect(dialog.getByRole("button", { name: "重试润色" })).toBeVisible();
});

test("shared markdown compacts raw GitHub links and keeps long links wrapped", async ({
	page,
}) => {
	const rawPrUrl = "https://github.com/CherryHQ/cherry-studio/pull/14247";
	const rawCommitUrl =
		"https://github.com/CherryHQ/cherry-studio/commit/4d8f459e7869d3e0b57fafe1b7a9034cb9b2d999";
	const rawFileLineUrl =
		"https://github.com/CherryHQ/cherry-studio/blob/4d8f459e7869d3e0b57fafe1b7a9034cb9b2d999/src/main.ts?plain=1#L42";
	const rawCompareUrl =
		"https://github.com/CherryHQ/cherry-studio/compare/v2.71.0...v2.71.1#files_bucket";
	const rawEncodedCompareUrl =
		"https://github.com/CherryHQ/cherry-studio/compare/release%2Fv2.71.0...v2.71.1#files_bucket";
	const rawDocsUrl =
		"https://docs.example.com/releases/cherry-studio/2026/04/21/notes/with/a/very/long/path/that/should/wrap/inside/the/dashboard/brief/card?source=dashboard&view=full&lang=zh-CN";
	const rawStatusUrl =
		"https://status.example.com/incidents/cherry-studio/2026/04/21/with/a/very/long/path/that/should/stay/fully-readable/in/the/release/detail/dialog?ref=dashboard&channel=playwright";

	await installApiMocks(page, {
		briefMarkdown: [
			"## 项目更新",
			"",
			"### [CherryHQ/cherry-studio](https://github.com/CherryHQ/cherry-studio)",
			"",
			`- [skills workspace links](${buildCanonicalReleaseHref("CherryHQ", "cherry-studio", "v1.0.0")}) · 2026-04-20T15:18:00Z · [GitHub Release](https://github.com/CherryHQ/cherry-studio/releases/tag/v1.0.0)`,
			`  - 原始 GitHub PR autolink 会被压缩成短标签：${rawPrUrl}`,
			"  - 已有短标签保持不变：[#13840](https://github.com/CherryHQ/cherry-studio/pull/13840)",
			`  - GitHub compare 版本范围保持可读：${rawCompareUrl}`,
			`  - 编码 ref 保持可读：${rawEncodedCompareUrl}`,
			`  - 文件行号锚点保持可读：${rawFileLineUrl}`,
			`  - 长文档链接继续保留原文并允许换行：${rawDocsUrl}`,
		].join("\n"),
		detailBody: [
			`- 原始 commit autolink 会压缩成短 SHA：${rawCommitUrl}`,
			`- 文件行号锚点应保持可读：${rawFileLineUrl}`,
			`- 编码 compare ref 应显示为版本范围：${rawEncodedCompareUrl}`,
			`- 长状态页链接继续保留原文并允许换行：${rawStatusUrl}`,
		].join("\n"),
	});

	await page.goto("/?tab=briefs");
	await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);

	const briefPanel = page.getByRole("tabpanel", { name: "日报" });
	await expect(briefPanel.getByRole("link", { name: "#14247" })).toBeVisible();
	await expect(briefPanel.getByRole("link", { name: "#13840" })).toBeVisible();
	await expect(
		briefPanel.getByRole("link", {
			name: "v2.71.0...v2.71.1",
			exact: true,
		}),
	).toBeVisible();
	await expect(
		briefPanel.getByRole("link", { name: "release/v2.71.0...v2.71.1" }),
	).toBeVisible();
	await expect(
		briefPanel.getByRole("link", { name: "GitHub Release" }),
	).toBeVisible();
	await expect(briefPanel.locator(`a[href="${rawDocsUrl}"]`)).toBeVisible();
	await expect(briefPanel).not.toContainText(rawPrUrl);
	await expectNoHorizontalOverflow(
		briefPanel.locator('[data-markdown-root="true"]').first(),
	);

	await briefPanel
		.getByRole("link", { name: "skills workspace links" })
		.click();
	const detailDialog = page.getByRole("dialog", { name: "Release 详情" });
	await expect(detailDialog).toBeVisible();
	await detailDialog.getByRole("tab", { name: "原文" }).click();
	await expect(
		detailDialog.getByRole("link", { name: "4d8f459" }),
	).toBeVisible();
	await expect(
		detailDialog.getByRole("link", {
			name: "release/v2.71.0...v2.71.1",
		}),
	).toBeVisible();
	await expect(
		detailDialog.getByRole("link", { name: "src/main.ts#L42" }),
	).toBeVisible();
	await expect(detailDialog.locator(`a[href="${rawStatusUrl}"]`)).toBeVisible();
	await expect(detailDialog).not.toContainText(rawCommitUrl);
	await expectNoHorizontalOverflow(
		detailDialog.locator('[data-markdown-root="true"]').first(),
	);
});

test("reaction fallback lets users configure PAT inline from the dialog", async ({
	page,
}) => {
	await installApiMocks(page, { withReactionFeed: true });

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect(
		page.locator('[data-repo-visual-kind="owner_avatar"]').first(),
	).toBeVisible();
	await expect(
		page.locator('[data-repo-visual-kind="social_preview"]'),
	).toHaveCount(0);
	const reactionFooter = page.locator('[data-reaction-footer="true"]').first();
	const plusOneButton = reactionFooter.locator(
		'[data-reaction-trigger="plus1"]',
	);
	await expect(plusOneButton).toBeVisible();
	await plusOneButton.click();

	const patDialog = page.getByRole("dialog", {
		name: "配置 GitHub PAT",
	});
	await expect(patDialog).toBeVisible({ timeout: 10_000 });
	await expect(
		patDialog.getByText(/先补齐 GitHub PAT，才能继续使用站内反馈/),
	).toBeVisible();
	const patInput = patDialog.locator("#dashboard-reaction-pat");
	await expect(patInput).toHaveAttribute("type", "password");
	await expect(patInput).toHaveAttribute("autocomplete", "new-password");
	await expect(patInput).toHaveAttribute("data-1p-ignore", "true");
	await expect(patInput).toHaveAttribute("data-form-type", "other");
	await expect(patInput).toHaveAttribute("data-secret-visible", "false");
	await expect(patInput).toHaveAttribute(
		"data-secret-mask-mode",
		"native-password",
	);
	await patDialog.getByRole("button", { name: "显示 GitHub PAT" }).click();
	await expect(patInput).toHaveAttribute("type", "text");
	await expect(patInput).toHaveAttribute("data-secret-visible", "true");
	await expect(patInput).toHaveAttribute("data-secret-mask-mode", "plain-text");
	await expect(page.getByRole("link", { name: "去完整设置" })).toHaveAttribute(
		"href",
		"/settings?section=github-pat",
	);
	await patInput.fill("ghp_valid_token_1234");
	await expect(
		patDialog.getByText("GitHub PAT 可用", { exact: true }),
	).toBeVisible();
	await page.getByRole("button", { name: "保存 GitHub PAT" }).click();
	await expect(patDialog).toHaveCount(0);
});

test("reaction buttons stay circular and render count badges outside the trigger", async ({
	page,
}) => {
	await installApiMocks(page, { withReactionFeed: true });

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);

	const reactionFooter = page.locator('[data-reaction-footer="true"]').first();
	const plusOneButton = reactionFooter.locator(
		'[data-reaction-trigger="plus1"]',
	);
	const plusOneIcon = reactionFooter.locator('[data-reaction-icon="plus1"]');
	const plusOneBadge = reactionFooter.locator(
		'[data-reaction-count-badge="plus1"]',
	);
	const laughButton = reactionFooter.getByRole("button", { name: "笑" });

	await expect(plusOneButton).toBeVisible();
	await expect(plusOneIcon).toBeVisible();
	await expect(plusOneBadge).toHaveText("2");
	await expect(laughButton).toBeVisible();
	await expect(
		reactionFooter.locator('[data-reaction-count-badge="laugh"]'),
	).toHaveCount(0);

	const shape = await reactionFooter.evaluate((element) => {
		const footer = element as HTMLElement;
		const button = footer.querySelector<HTMLButtonElement>(
			'[data-reaction-trigger="plus1"]',
		);
		const badge = footer.querySelector<HTMLElement>(
			'[data-reaction-count-badge="plus1"]',
		);
		const icon = footer.querySelector<HTMLImageElement>(
			'[data-reaction-icon="plus1"]',
		);
		if (!button || !badge || !icon) {
			throw new Error("Expected reaction button, badge, and icon");
		}
		const style = window.getComputedStyle(button);
		const buttonRect = button.getBoundingClientRect();
		const badgeRect = badge.getBoundingClientRect();
		const iconRect = icon.getBoundingClientRect();
		return {
			borderRadius: style.borderRadius,
			buttonHeight: buttonRect.height,
			buttonWidth: buttonRect.width,
			badgeHeight: badgeRect.height,
			badgeWidth: badgeRect.width,
			badgeRight: badgeRect.right,
			badgeTop: badgeRect.top,
			buttonRight: buttonRect.right,
			buttonTop: buttonRect.top,
			iconHeight: iconRect.height,
			iconWidth: iconRect.width,
		};
	});
	expect(shape.buttonWidth).toBeGreaterThanOrEqual(35);
	expect(shape.buttonWidth).toBeLessThanOrEqual(41);
	expect(shape.buttonHeight).toBeGreaterThanOrEqual(35);
	expect(shape.buttonHeight).toBeLessThanOrEqual(41);
	expect(Math.abs(shape.buttonWidth - shape.buttonHeight)).toBeLessThanOrEqual(
		1,
	);
	expect(Number.parseFloat(shape.borderRadius)).toBeGreaterThanOrEqual(999);
	expect(shape.iconWidth).toBeGreaterThanOrEqual(17);
	expect(shape.iconWidth).toBeLessThanOrEqual(19);
	expect(shape.iconHeight).toBeGreaterThanOrEqual(17);
	expect(shape.iconHeight).toBeLessThanOrEqual(19);
	expect(shape.badgeHeight).toBeGreaterThanOrEqual(17);
	expect(shape.badgeHeight).toBeLessThanOrEqual(19.5);
	expect(shape.badgeWidth).toBeLessThanOrEqual(24);
	expect(shape.badgeRight).toBeGreaterThan(shape.buttonRight);
	expect(shape.badgeTop).toBeLessThan(shape.buttonTop + 2);
});

test("deep link with zero-padded release id still resolves detail", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseId: "123",
		detailTitle: "Release 123",
	});

	await page.goto("/?tab=briefs&release=00123");
	await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);

	await expect(page).toHaveURL(
		/\/owner\/repo\/releases\/tag\/v1\.2\.3\?from=briefs$/,
	);
	await expect(
		page.getByRole("heading", { name: "Release 123" }),
	).toBeVisible();
	await expect(page.getByText("owner/repo · v1.2.3")).toBeVisible();
});

test("canonical deep link keeps literal percent sequences in repo tag routes", async ({
	page,
}) => {
	await installApiMocks(page, {
		releaseId: "123",
		detailTitle: "Release release%2F2026.04",
	});

	await page.goto("/owner/repo/releases/tag/release%252F2026.04?from=briefs");
	await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);
	await expect(page).toHaveURL(
		/\/owner\/repo\/releases\/tag\/release%252F2026\.04\?from=briefs$/,
	);
	await expect(
		page.getByRole("heading", { name: "Release release%2F2026.04" }),
	).toBeVisible();
	await expect(page.getByText("owner/repo · release%2F2026.04")).toBeVisible();
});

test("feed smart lane auto generates for visible cards by default", async ({
	page,
}) => {
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 12,
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect
		.poll(
			() =>
				tracker.resolveRequests.filter((request) =>
					request.kinds.every((kind) => kind === "release_smart"),
				).length,
		)
		.toBeGreaterThan(0);

	expect(
		tracker.resolveRequests.some(
			(request) =>
				request.kinds.every((kind) => kind === "release_smart") &&
				request.entityIds.includes(makeReleaseFeedId(0)),
		),
	).toBe(true);
	await expect(page.getByRole("heading", { name: "润色 20001" })).toBeVisible();
	await expect(
		page.getByText("润色 release 20001 的主要版本变化。", {
			exact: true,
		}),
	).toBeVisible();
});

test("feed page default selector switches current cards and persists after reload", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialReadyIds: [releaseId],
	});

	await page.goto("/?tab=releases");
	await expect(
		page.getByRole("heading", { name: `润色 ${releaseId}` }),
	).toBeVisible();

	await page.getByRole("button", { name: "原文" }).click();
	await expect(
		page.getByRole("heading", { name: `Release ${releaseId}` }),
	).toBeVisible();

	await page.reload();
	await expect(
		page.getByRole("heading", { name: `Release ${releaseId}` }),
	).toBeVisible();
});

test("feed page default selector shows original when AI lanes are unavailable", async ({
	page,
}) => {
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		aiDisabledFeed: true,
	});

	await page.addInitScript(() => {
		window.localStorage.setItem(
			"octo-rill.dashboard.releaseDefaultLane",
			"smart",
		);
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("button", { name: "原文" })).toHaveAttribute(
		"aria-pressed",
		"true",
	);
	await expect(page.getByRole("button", { name: "润色" })).toHaveAttribute(
		"aria-pressed",
		"false",
	);
	await expect(page.getByText("AI 未配置，将只显示原文")).toBeVisible();
	await expect(
		page.getByRole("heading", { name: "Release 20001" }),
	).toBeVisible();
});

test("feed page default prefetch stays idle outside release tabs", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
	});

	await page.addInitScript(() => {
		window.localStorage.setItem(
			"octo-rill.dashboard.releaseDefaultLane",
			"smart",
		);
	});

	await page.goto("/?tab=inbox");
	await expect(page.getByRole("tab", { name: "收件箱" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await page.waitForTimeout(500);
	expect(
		tracker.resolveRequests.some((request) =>
			request.entityIds.includes(releaseId),
		),
	).toBe(false);
});

test("feed smart loading shows the polish placeholder and keeps the original lane readable", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
	});
	let releaseSmartResults: (() => void) | null = null;
	const releaseSmartResultsReady = new Promise<void>((resolve) => {
		releaseSmartResults = resolve;
	});
	await page.route("**/api/translate/results", async (route) => {
		const body = route.request().postDataJSON() as {
			items?: Array<{ kind?: string }>;
		};
		if (body.items?.some((item) => item.kind === "release_smart")) {
			await releaseSmartResultsReady;
		}
		await route.fallback();
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	const card = page.locator(`[data-feed-item-key="release:${releaseId}"]`);
	const pending = card.locator("[data-polish-pending]");
	await expect(pending).toBeVisible();
	await expect(
		card.getByText("正在重新润色，请稍候。", { exact: true }),
	).toBeVisible();
	// The original notes must not stand in for the pending polish result.
	await expect(
		card.getByText("lane 1 keeps current-screen work first", { exact: false }),
	).toHaveCount(0);
	await expect(
		card.locator('[data-feed-lane-trigger="smart"]'),
	).toHaveAttribute("data-feed-lane-loading", "true");

	// The original lane stays readable while the polish request is in flight.
	await card.locator('[data-feed-lane-trigger="original"]').click();
	await expect(
		card.getByText("lane 1 keeps current-screen work first", { exact: false }),
	).toBeVisible();
	await expect(pending).toHaveCount(0);

	await card.locator('[data-feed-lane-trigger="smart"]').click();
	releaseSmartResults?.();
	await expect(
		page.getByRole("heading", { name: `润色 ${releaseId}` }),
	).toBeVisible();
});

test("mobile release cards hide per-card lane tabs and keep GitHub as a top-right icon link", async ({
	page,
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const releaseId = makeReleaseFeedId(0);
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialReadyIds: [releaseId],
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);

	const releaseCard = page.locator('[data-slot="card"]').first();
	await expect(releaseCard).toBeVisible();
	await expect(
		releaseCard.getByRole("heading", { name: `润色 ${releaseId}` }),
	).toBeVisible();
	await expect(releaseCard.getByRole("button", { name: "GitHub" })).toHaveCount(
		0,
	);

	const mobileGithubLink = releaseCard.locator(
		'[data-feed-mobile-github-link="true"]',
	);
	await expect(mobileGithubLink).toBeVisible();
	const githubBox = await mobileGithubLink.boundingBox();
	expect(githubBox?.width ?? 0).toBeLessThanOrEqual(36);

	await page.locator("[data-dashboard-mobile-lane-menu-trigger]").click();
	await page.getByRole("menuitemradio", { name: "原文" }).click();
	await expect(
		releaseCard.getByRole("heading", { name: `Release ${releaseId}` }),
	).toBeVisible();
});

test("feed smart insufficient result collapses the card to version-only mode", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		withReleaseFeedReactions: true,
		releaseFeedCount: 1,
		smartResolveStatuses: {
			[releaseId]: "missing",
		},
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect
		.poll(() =>
			tracker.resolveRequests.some(
				(request) =>
					request.kinds.every((kind) => kind === "release_smart") &&
					request.entityIds.includes(releaseId),
			),
		)
		.toBe(true);

	await expect(
		page.getByRole("heading", { name: `Release ${releaseId}` }),
	).toBeVisible();
	const releaseCard = page
		.locator('[data-slot="card"]')
		.filter({
			has: page.getByRole("heading", { name: `Release ${releaseId}` }),
		})
		.first();
	await expect(page.getByRole("tab", { name: "润色" })).toHaveCount(0);
	await expect(
		page.getByText("润色 release 20001 的主要版本变化。"),
	).toHaveCount(0);
	await expect(releaseCard.getByRole("link", { name: "GitHub" })).toBeVisible();
	await expect(releaseCard.getByRole("button", { name: /赞/ })).toBeVisible();
});

test("feed smart localized retryable error shows neutral auto-retry waiting state instead of terminal error", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const smartResolveGate = createPendingGate();
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "runtime_lease_expired",
				error_summary: "运行时租约失效",
				error_detail: "runtime_lease_expired",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "error",
		},
		smartResolveErrors: {
			[releaseId]: {
				error_code: "runtime_lease_expired",
				error_summary: "运行时租约失效",
				error_detail: "runtime_lease_expired",
			},
		},
		smartResolveGate: smartResolveGate.wait,
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
		{ timeout: 15_000 },
	);
	const card = page.locator(`[data-feed-item-key="release:${releaseId}"]`);
	await expect(card).toBeVisible({ timeout: 15_000 });
	await expect
		.poll(() =>
			tracker.resolveRequests.some(
				(request) =>
					request.kinds.every((kind) => kind === "release_smart") &&
					request.entityIds.includes(releaseId),
			),
		)
		.toBe(true);

	// The auto remediation is held open, so the neutral waiting surface is stable.
	await expect(card.getByText("润色结果准备中", { exact: true })).toBeVisible();
	await expect(
		card.getByText("刚发现这条结果还没准备好，正在自动重试，请稍候。", {
			exact: true,
		}),
	).toBeVisible();
	await expect(page.getByText("润色失败", { exact: true })).toHaveCount(0);
	await expect(card.getByRole("button", { name: "重试润色" })).toHaveCount(0);

	// Once the rescue fails, the localized terminal error comes back.
	smartResolveGate.release();
	await expect(card.getByText("润色失败", { exact: true })).toBeVisible({
		timeout: 15_000,
	});
	await expect(card.getByText("运行时租约失效", { exact: true })).toBeVisible();
	await expect(card.locator("[data-polish-pending]")).toHaveCount(0);
});

test("feed smart upstream rejected error auto retries on page load", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "upstream_rejected",
				error_summary: "上游模型拒绝请求",
				error_detail: "AI returned 403 Forbidden: Chat upstream returned 403",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "ready",
		},
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect
		.poll(() =>
			tracker.resolveRequests.some(
				(request) =>
					request.kinds.every((kind) => kind === "release_smart") &&
					request.entityIds.includes(releaseId),
			),
		)
		.toBe(true);
	await expect(
		page.getByText(`润色 release ${releaseId} 的主要版本变化。`),
	).toBeVisible();
});

test("feed smart response body decode error auto retries on page load", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "response_body_decode",
				error_summary: "润色失败",
				error_detail: "error decoding response body",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "ready",
		},
		smartResolveDelayMs: 3000,
	});

	await page.goto("/?tab=releases");
	await expect
		.poll(() =>
			tracker.resolveRequests.some(
				(request) =>
					request.kinds.every((kind) => kind === "release_smart") &&
					request.entityIds.includes(releaseId),
			),
		)
		.toBe(true);
	await expect(page.getByText("润色结果准备中", { exact: true })).toBeVisible();
	await expect(
		page.getByText("刚发现这条结果还没准备好，正在自动重试，请稍候。", {
			exact: true,
		}),
	).toBeVisible();
	await expect(page.getByText("润色失败", { exact: true })).toHaveCount(0);
	await expect(page.getByRole("button", { name: "重试润色" })).toHaveCount(0);
});

test("feed smart non-retryable upstream error stays on the error panel", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "upstream_not_found",
				error_summary: "上游模型不可用",
				error_detail: "AI returned 404 Not Found",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "ready",
		},
	});

	await page.goto("/?tab=releases");
	await expect(page.getByText("润色失败", { exact: true })).toBeVisible();
	await expect(page.getByRole("button", { name: "重试润色" })).toBeVisible();
	await expect(page.getByText("润色结果准备中", { exact: true })).toHaveCount(
		0,
	);
	await page.waitForTimeout(750);
	expect(
		tracker.resolveRequests.some(
			(request) =>
				request.kinds.every((kind) => kind === "release_smart") &&
				request.entityIds.includes(releaseId),
		),
	).toBe(false);
});

test("feed auto retry falls back to the existing error panel after one failed automatic rescue", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const smartResolveGate = createPendingGate();
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "upstream_rejected",
				error_summary: "上游模型拒绝请求",
				error_detail: "AI returned 403 Forbidden: Chat upstream returned 403",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "error",
		},
		smartResolveErrors: {
			[releaseId]: {
				error_code: "upstream_rejected",
				error_summary: "上游模型拒绝请求",
				error_detail: "AI returned 403 Forbidden: Chat upstream returned 403",
			},
		},
		smartResolveGate: smartResolveGate.wait,
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
		{ timeout: 15_000 },
	);
	const card = page.locator(`[data-feed-item-key="release:${releaseId}"]`);
	await expect(card).toBeVisible({ timeout: 15_000 });

	// Hold the single automatic rescue open so the pending panel is observable.
	await expect(card.locator("[data-polish-pending]")).toBeVisible();
	await expect(
		card.getByText("刚发现这条结果还没准备好，正在自动重试，请稍候。", {
			exact: true,
		}),
	).toBeVisible();
	await expect(card.getByText("润色失败", { exact: true })).toHaveCount(0);

	// Once the rescue fails, it settles back onto the terminal panel.
	smartResolveGate.release();
	await expect(card.getByText("润色失败", { exact: true })).toBeVisible({
		timeout: 15_000,
	});
	await expect(card.getByRole("button", { name: "重试润色" })).toBeVisible();
	await expect(card.locator("[data-polish-pending]")).toHaveCount(0);
});

test("feed smart trigger failures coalesce and locate the card", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialAutoRetryableIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "upstream_rejected",
				error_summary: "上游模型拒绝请求",
				error_detail: "AI returned 403 Forbidden: Chat upstream returned 403",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "error",
		},
		smartResolveErrors: {
			[releaseId]: {
				error_code: "upstream_rejected",
				error_summary: "上游模型拒绝请求",
				error_detail: "AI returned 403 Forbidden: Chat upstream returned 403",
			},
		},
		smartResolveDelayMs: 500,
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
		{ timeout: 15_000 },
	);
	const releaseCard = page.locator(
		`[data-feed-item-key="release:${releaseId}"]`,
	);
	await expect(releaseCard).toBeVisible();
	await releaseCard.locator('[data-feed-lane-trigger="smart"]').click();
	await expect(page.getByText("润色失败", { exact: true })).toBeVisible();
	await expect
		.poll(
			() =>
				tracker.resolveRequests.filter((request) =>
					request.kinds.every((kind) => kind === "release_smart"),
				).length,
		)
		.toBeGreaterThanOrEqual(1);
	await releaseCard.getByRole("button", { name: "重试润色" }).click();
	await expect
		.poll(
			() =>
				tracker.resolveRequests.filter((request) =>
					request.kinds.every((kind) => kind === "release_smart"),
				).length,
		)
		.toBeGreaterThanOrEqual(2);

	await expect(page.getByText("润色触发失败", { exact: true })).toHaveCount(1);
	await expect(page.getByRole("button", { name: "定位到卡片" })).toHaveCount(1);
	await expect(page.getByRole("button", { name: "重试润色" })).toHaveCount(2);
	await page
		.locator('[data-slot="toast"]')
		.getByRole("button", { name: "重试润色" })
		.click();
	await expect
		.poll(
			() =>
				tracker.resolveRequests.filter((request) =>
					request.kinds.every((kind) => kind === "release_smart"),
				).length,
		)
		.toBeGreaterThanOrEqual(3);

	await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
	await page.getByRole("button", { name: "定位到卡片" }).click();
	await expect
		.poll(() =>
			page.evaluate(() =>
				document.activeElement?.getAttribute("data-feed-item-key"),
			),
		)
		.toBe(`release:${releaseId}`);
});

test("feed smart retry treats insufficient result as a successful collapse", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartResolveStatuses: {
			[releaseId]: "missing",
		},
	});

	await page.goto("/?tab=releases");
	await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
		"aria-selected",
		"true",
	);
	await expect(page.getByText("润色失败", { exact: true })).toBeVisible();

	await page.getByRole("button", { name: "重试润色" }).click();

	await expect(page.getByText("no_valuable_version_info")).toHaveCount(0);
	await expect(page.getByText("润色失败", { exact: true })).toHaveCount(0);
	await expect(
		page.getByRole("heading", { name: `Release ${releaseId}` }),
	).toBeVisible();
	await expect(page.getByRole("tab", { name: "润色" })).toHaveCount(0);
});

test("feed smart retry shows the polish placeholder instead of the original", async ({
	page,
}) => {
	const releaseId = makeReleaseFeedId(0);
	const smartResolveGate = createPendingGate();
	const tracker = await installApiMocks(page, {
		withReleaseFeed: true,
		releaseFeedCount: 1,
		smartInitialErrorIds: [releaseId],
		smartInitialErrorPayloads: {
			[releaseId]: {
				error_code: "markdown_structure_mismatch",
				error_summary: "Markdown 结构校验失败",
				error_detail:
					"release smart summary failed to preserve markdown structure",
			},
		},
		smartResolveStatuses: {
			[releaseId]: "ready",
		},
		smartResolveGate: smartResolveGate.wait,
	});

	await page.goto("/?tab=releases");
	const card = page.locator(`[data-feed-item-key="release:${releaseId}"]`);
	await expect(card.getByRole("button", { name: "重试润色" })).toBeVisible();

	await card.getByRole("button", { name: "重试润色" }).dblclick();

	await expect
		.poll(
			() =>
				tracker.resolveRequests.filter(
					(request) =>
						request.kinds.includes("release_smart") &&
						request.entityIds.includes(releaseId),
				).length,
		)
		.toBe(1);

	// The retry must not stand the original notes in for the pending result.
	const pending = card.locator("[data-polish-pending]");
	await expect(pending).toBeVisible();
	await expect(
		card.getByText("正在重新润色，请稍候。", { exact: true }),
	).toBeVisible();
	await expect(card.getByText("润色失败", { exact: true })).toHaveCount(0);
	await expect(
		card.getByText("- lane 1 keeps current-screen work first", {
			exact: true,
		}),
	).toHaveCount(0);

	smartResolveGate.release();
	await expect(
		card.getByText(`润色 release ${releaseId} 的主要版本变化。`),
	).toBeVisible();
	await expect(pending).toHaveCount(0);
});

test.describe("localized timestamps", () => {
	test.describe("non-DST browser timezone", () => {
		test.use({ timezoneId: "Asia/Shanghai" });

		test("release feed cards render timestamps in the browser timezone", async ({
			page,
		}) => {
			await installApiMocks(page, { withReactionFeed: true });

			await page.goto("/?tab=releases");
			await expect(page.getByRole("tab", { name: "发布" })).toHaveAttribute(
				"aria-selected",
				"true",
			);
			await expect(
				page.getByText("2026-02-22 19:22:33", { exact: true }),
			).toBeVisible();
		});

		test("release detail cards render published_at in the browser timezone", async ({
			page,
		}) => {
			await installApiMocks(page);

			await page.goto("/?tab=briefs&release=123");
			await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);
			await expect(
				page.getByText("owner/repo · v1.2.3 · 2026-02-22 19:22:33", {
					exact: true,
				}),
			).toBeVisible();
		});

		test("brief windows and markdown timestamps stay correct in a non-DST timezone", async ({
			page,
		}) => {
			await installApiMocks(page, {
				briefDate: "2026-07-23",
				briefWindowStart: "2026-07-22T00:00:00Z",
				briefWindowEnd: "2026-07-23T00:00:00Z",
				briefMarkdown:
					"## 项目更新\n\n### [owner/repo](https://github.com/owner/repo)\n\n- [repo/v1.2.3](/?tab=briefs&release=123) · 2026-07-22T11:22:33Z · [GitHub Release](https://github.com/owner/repo/releases/tag/v1.2.3)\n  - 校验浏览器时区下的 brief 时间戳展示。\n\n## 获星与关注\n\n### 获星\n\n- [owner/repo](https://github.com/owner/repo)：[@alice](https://github.com/alice)\n\n### 关注\n\n- [@bob](https://github.com/bob)",
				briefCreatedAt: "2026-07-23T08:00:00Z",
			});

			await page.goto("/?tab=briefs&release=123");
			await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);
			const briefPanel = page.getByRole("tabpanel", { name: "日报" });
			await expect(
				page.getByText(
					"#2026-07-23 · 2026-07-22 08:00:00 → 2026-07-23 08:00:00 · 08:00 · Asia/Shanghai",
					{
						exact: true,
					},
				),
			).toBeVisible();
			await page.getByRole("button", { name: "关闭" }).click();
			await expect(briefPanel).toContainText("2026-07-22 19:22:33");
			await expect(briefPanel).not.toContainText("2026-07-22T11:22:33Z");
		});
	});

	test.describe("DST browser timezone", () => {
		test.use({ timezoneId: "America/New_York" });

		test("brief windows and markdown timestamps use the browser DST offset", async ({
			page,
		}) => {
			await installApiMocks(page, {
				briefDate: "2026-07-23",
				briefWindowStart: "2026-07-22T00:00:00Z",
				briefWindowEnd: "2026-07-23T00:00:00Z",
				briefMarkdown:
					"## 项目更新\n\n### [owner/repo](https://github.com/owner/repo)\n\n- [repo/v1.2.3](/?tab=briefs&release=123) · 2026-07-22T11:22:33Z · [GitHub Release](https://github.com/owner/repo/releases/tag/v1.2.3)\n  - 校验浏览器时区下的 brief 时间戳展示。\n\n## 获星与关注\n\n### 获星\n\n- [owner/repo](https://github.com/owner/repo)：[@alice](https://github.com/alice)\n\n### 关注\n\n- [@bob](https://github.com/bob)",
				briefCreatedAt: "2026-07-23T08:00:00Z",
			});

			await page.goto("/?tab=briefs&release=123");
			await expect(page.getByText(/Cannot read properties/i)).toHaveCount(0);
			const briefPanel = page.getByRole("tabpanel", { name: "日报" });
			await expect(
				page.getByText(
					"#2026-07-23 · 2026-07-22 08:00:00 → 2026-07-23 08:00:00 · 08:00 · Asia/Shanghai",
					{
						exact: true,
					},
				),
			).toBeVisible();
			await page.getByRole("button", { name: "关闭" }).click();
			await expect(briefPanel).toContainText("2026-07-22 07:22:33");
			await expect(briefPanel).not.toContainText("2026-07-22T11:22:33Z");
		});
	});
});
