import { type Page, type Route, expect, test } from "@playwright/test";

import { buildMockMeResponse } from "./mockApi";

type Connection = {
	id: string;
	github_user_id: number;
	login: string;
	name: string | null;
	avatar_url: string | null;
	email: string | null;
	scopes: string;
	linked_at: string;
	updated_at: string;
	auth_invalid_at: string | null;
	auth_error: string | null;
};

const healthyConnection: Connection = {
	id: "gh-primary",
	github_user_id: 42,
	login: "octo",
	name: "Octo",
	avatar_url: null,
	email: null,
	scopes: "read:user,notifications,public_repo",
	linked_at: "2026-12-01T08:00:00+08:00",
	updated_at: "2026-12-15T08:00:00+08:00",
	auth_invalid_at: null,
	auth_error: null,
};

const refusedConnection: Connection = {
	...healthyConnection,
	auth_invalid_at: "2026-12-17T06:10:05Z",
	auth_error: "GitHub notifications returned HTTP 401 Unauthorized",
};

function json(route: Route, payload: unknown, status = 200) {
	return route.fulfill({
		status,
		contentType: "application/json",
		body: JSON.stringify(payload),
	});
}

async function installDashboardApi(
	page: Page,
	options: {
		connections: () => Connection[];
		onConnectionsGet?: () => void;
		onSyncAll?: () => void;
	},
) {
	await page.route("**/api/**", async (route) => {
		const req = route.request();
		const { pathname } = new URL(req.url());

		if (req.method() === "GET" && pathname === "/api/me") {
			return json(
				route,
				buildMockMeResponse({
					id: "storybook-user",
					github_user_id: 1,
					login: "octo",
					name: "Octo",
					avatar_url: null,
					email: null,
					is_admin: false,
				}),
			);
		}

		if (req.method() === "GET" && pathname === "/api/me/github-connections") {
			options.onConnectionsGet?.();
			return json(route, { items: options.connections() });
		}

		if (req.method() === "GET" && pathname === "/api/feed") {
			return json(route, {
				items: [
					{
						kind: "release",
						ts: "2026-12-17T08:00:00Z",
						id: "notice-proof",
						repo_full_name: "owner/repo",
						repo_visual: null,
						title: "Release notice-proof",
						body: "dashboard auth notice proof",
						body_truncated: false,
						subtitle: null,
						reason: null,
						subject_type: null,
						html_url: "https://github.com/owner/repo/releases/tag/notice-proof",
						unread: null,
						smart: null,
						reactions: null,
					},
				],
				next_cursor: null,
			});
		}

		if (req.method() === "GET" && pathname === "/api/notifications") {
			return json(route, []);
		}

		if (req.method() === "GET" && pathname === "/api/briefs") {
			return json(route, []);
		}

		if (req.method() === "GET" && pathname === "/api/reaction-token/status") {
			return json(route, {
				configured: false,
				masked_token: null,
				check: { state: "idle", message: null, checked_at: null },
			});
		}

		if (req.method() === "GET" && pathname === "/api/dashboard/updates") {
			return json(route, {
				token: "updates-token",
				lists: {
					feed: { changed: false, new_count: 0, latest_keys: [] },
					briefs: { changed: false, new_count: 0, latest_keys: [] },
					notifications: { changed: false, new_count: 0, latest_keys: [] },
				},
			});
		}

		if (req.method() === "POST" && pathname === "/api/sync/all") {
			options.onSyncAll?.();
			return json(route, { task_id: "task-github-auth-refusal" });
		}

		if (req.method() === "GET" && pathname === "/api/health") {
			return json(route, { ok: true, version: "1.2.3" });
		}

		return json(
			route,
			{
				error: {
					code: "not_found",
					message: `unhandled ${req.method()} ${pathname}`,
				},
			},
			404,
		);
	});
}

async function installSyncFailure(
	page: Page,
	options: { taskId: string; error: string },
) {
	await page.addInitScript(({ taskId, error }) => {
		class MockEventSource {
			readyState = 1;
			onopen: ((this: EventSource, event: Event) => unknown) | null = null;
			onmessage:
				| ((this: EventSource, event: MessageEvent<string>) => unknown)
				| null = null;
			onerror: ((this: EventSource, event: Event) => unknown) | null = null;
			private listeners = new Map<
				string,
				Set<(event: Event | MessageEvent<string>) => unknown>
			>();

			constructor(url: string | URL) {
				if (!String(url).endsWith(`/api/tasks/${taskId}/events`)) return;
				window.setTimeout(() => {
					this.onopen?.call(this as unknown as EventSource, new Event("open"));
					this.dispatch("task.completed", {
						task_id: taskId,
						status: "failed",
						error,
					});
				}, 0);
			}

			addEventListener(
				type: string,
				listener: (event: Event | MessageEvent<string>) => unknown,
			) {
				const current = this.listeners.get(type) ?? new Set();
				current.add(listener);
				this.listeners.set(type, current);
			}

			removeEventListener(
				type: string,
				listener: (event: Event | MessageEvent<string>) => unknown,
			) {
				this.listeners.get(type)?.delete(listener);
			}

			close() {
				this.readyState = 2;
			}

			private dispatch(type: string, payload: unknown) {
				if (this.readyState === 2) return;
				const event = new MessageEvent(type, {
					data: JSON.stringify(payload),
				});
				for (const listener of this.listeners.get(type) ?? []) {
					listener.call(this as unknown as EventSource, event);
				}
				this.onmessage?.call(this as unknown as EventSource, event);
			}
		}

		window.EventSource = MockEventSource as unknown as typeof EventSource;
	}, options);
}

test("dashboard shows a refused GitHub connection notice and keeps healthy accounts clean", async ({
	page,
}) => {
	let connections: Connection[] = [healthyConnection];
	let connectionCalls = 0;
	await installDashboardApi(page, {
		connections: () => connections,
		onConnectionsGet: () => {
			connectionCalls += 1;
		},
	});

	await page.setViewportSize({ width: 1280, height: 900 });
	await page.goto("/");
	await expect(page.getByText("Release notice-proof")).toBeVisible({
		timeout: 15_000,
	});
	await expect(
		page.locator('[data-dashboard-github-auth-notice="true"]'),
	).toHaveCount(0);
	await expect.poll(() => connectionCalls).toBeGreaterThanOrEqual(1);
	const callsAfterHealthyLoad = connectionCalls;

	connections = [refusedConnection];
	await page.setViewportSize({ width: 390, height: 844 });
	await page.reload();

	const notice = page.locator('[data-dashboard-github-auth-notice="true"]');
	await expect(notice).toBeVisible({ timeout: 15_000 });
	await expect(notice).toContainText(
		"GitHub 授权已失效，通知与 Star 同步已暂停；重新授权后恢复。",
	);
	await expect(
		notice.getByRole("button", { name: "重新授权 GitHub" }),
	).toBeVisible();
	await expect(
		notice.getByRole("link", { name: "设置 → GitHub 账号" }),
	).toHaveAttribute("href", "/settings?section=github-accounts");
	await expect(
		notice.getByText("GitHub notifications returned HTTP 401 Unauthorized"),
	).toHaveCount(0);
	expect(connectionCalls).toBe(callsAfterHealthyLoad + 1);

	const layout = await notice.evaluate((element) => {
		const rect = element.getBoundingClientRect();
		return {
			right: rect.right,
			viewportWidth: window.innerWidth,
			scrollWidth: element.scrollWidth,
			clientWidth: element.clientWidth,
		};
	});
	expect(layout.right).toBeLessThanOrEqual(layout.viewportWidth + 1);
	expect(layout.scrollWidth).toBeLessThanOrEqual(layout.clientWidth + 1);
});

test("dashboard maps a refused credential on manual sync to re-authorization", async ({
	page,
}) => {
	const taskId = "task-github-auth-refusal";
	const rawError = "GitHub starred repositories returned HTTP 401 Unauthorized";
	let connections: Connection[] = [healthyConnection];
	let connectionCalls = 0;

	await installSyncFailure(page, { taskId, error: rawError });
	await installDashboardApi(page, {
		connections: () => connections,
		onConnectionsGet: () => {
			connectionCalls += 1;
		},
		onSyncAll: () => {
			connections = [refusedConnection];
		},
	});

	await page.goto("/");
	await expect(page.getByText("Release notice-proof")).toBeVisible({
		timeout: 15_000,
	});
	const callsBeforeSync = connectionCalls;

	await page.getByRole("banner").getByRole("button", { name: "同步" }).click();

	const toast = page
		.locator('[data-slot="toast"]')
		.filter({ hasText: "GitHub 授权已失效，请重新授权后重试" });
	await expect(toast).toBeVisible({ timeout: 10_000 });
	await expect(
		toast.getByRole("button", { name: "重新授权 GitHub" }),
	).toBeVisible();
	await expect(toast.getByText(rawError)).toBeHidden();
	await toast.getByText("查看详情").click();
	await expect(toast.getByText(rawError)).toBeVisible();

	await expect(
		page.locator('[data-dashboard-github-auth-notice="true"]'),
	).toBeVisible({ timeout: 10_000 });
	await expect.poll(() => connectionCalls).toBeGreaterThan(callsBeforeSync);
});

test("dashboard keeps a non-credential sync failure readable", async ({
	page,
}) => {
	const rawError =
		"GitHub starred repositories returned HTTP 500 Internal Server Error";

	await installSyncFailure(page, {
		taskId: "task-github-auth-refusal",
		error: rawError,
	});
	await installDashboardApi(page, {
		connections: () => [healthyConnection],
	});

	await page.goto("/");
	await expect(page.getByText("Release notice-proof")).toBeVisible({
		timeout: 15_000,
	});
	await page.getByRole("banner").getByRole("button", { name: "同步" }).click();

	await expect(
		page.locator('[data-slot="toast"]').filter({ hasText: rawError }).first(),
	).toBeVisible({ timeout: 10_000 });
	await expect(
		page.getByText("GitHub 授权已失效，请重新授权后重试"),
	).toHaveCount(0);
	await expect(
		page.getByRole("button", { name: "重新授权 GitHub" }),
	).toHaveCount(0);
});
