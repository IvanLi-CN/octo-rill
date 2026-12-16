import { expect, test, type Page } from "@playwright/test";

import {
	installPasskeyBrowserMock,
	installPasskeyUnsupportedBrowser,
} from "./passkeyHelpers";

const TECH_HINT_PATTERN =
	/(?:dev 环境|Vite|\/api 和 \/auth proxy|proxy 到 Rust 后端)/i;
const LEGACY_COPY_PATTERN =
	/(?:Start here|为 GitHub Release 阅读而生|连接你的账号|连接到 GitHub)/i;

async function installLandingApiMocks(
	page: Page,
	meStatus: 401 | 500,
	message: string,
) {
	await page.route("**/api/**", async (route) => {
		const req = route.request();
		const url = new URL(req.url());

		if (req.method() === "GET" && url.pathname === "/api/me") {
			return route.fulfill({
				status: meStatus,
				contentType: "application/json",
				body: JSON.stringify({
					error: {
						code: meStatus === 401 ? "unauthorized" : "boot_failed",
						message,
					},
				}),
			});
		}

		if (req.method() === "GET" && url.pathname === "/api/health") {
			return route.fulfill({
				status: 200,
				contentType: "application/json",
				body: JSON.stringify({ ok: true, version: "1.2.3" }),
			});
		}

		return route.fulfill({
			status: 404,
			contentType: "application/json",
			body: JSON.stringify({
				error: {
					code: "not_found",
					message: `unhandled ${req.method()} ${url.pathname}`,
				},
			}),
		});
	});
}

async function installPendingAuthRedirect(
	page: Page,
	provider: "github" | "linuxdo",
) {
	let requestCount = 0;
	let releaseNavigation: (() => void) | undefined;
	const navigationReleased = new Promise<void>((resolve) => {
		releaseNavigation = resolve;
	});
	const routePattern = `**/auth/${provider}/login`;

	await page.route(routePattern, async (route) => {
		requestCount += 1;
		await navigationReleased;
		await route.abort();
	});

	return {
		count: () => requestCount,
		release: async () => {
			releaseNavigation?.();
			await page.unroute(routePattern).catch(() => undefined);
		},
	};
}

async function installPendingPasskeyOptions(
	page: Page,
	action: "authenticate" | "register",
) {
	let requestCount = 0;
	let releaseOptions: (() => void) | undefined;
	const optionsReleased = new Promise<void>((resolve) => {
		releaseOptions = resolve;
	});
	const routePattern = `**/api/auth/passkeys/${action}/options`;

	await page.route(routePattern, async (route) => {
		requestCount += 1;
		await optionsReleased;
		await route.abort();
	});

	return {
		count: () => requestCount,
		release: async () => {
			releaseOptions?.();
			await page.unroute(routePattern).catch(() => undefined);
		},
	};
}

test("landing page shows concise login copy for unauthenticated users", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await installLandingApiMocks(page, 401, "unauthorized");

	await page.goto("/");

	const loginButton = page.getByRole("link", { name: "使用 GitHub 登录" });
	const linuxDoButton = page.getByRole("link", { name: "使用 LinuxDO 登录" });
	const passkeyLoginButton = page.getByRole("button", {
		name: "使用 Passkey 登录",
	});
	const passkeyRegisterButton = page.getByRole("button", {
		name: "首次使用？创建 Passkey 并继续绑定 GitHub",
	});
	await expect(loginButton).toBeVisible();
	await expect(linuxDoButton).toBeVisible();
	await expect(passkeyLoginButton).toBeVisible();
	await expect(passkeyRegisterButton).toBeVisible();
	await expect(passkeyLoginButton).toBeEnabled();
	await expect(passkeyRegisterButton).toBeEnabled();
	await expect(
		loginButton.locator('[data-auth-provider-icon="github"]'),
	).toBeVisible();
	await expect(
		linuxDoButton.locator('[data-auth-provider-icon="linuxdo"]'),
	).toBeVisible();
	await expect(
		passkeyLoginButton.locator('[data-auth-provider-icon="passkey"]'),
	).toBeVisible();
	await expect(loginButton).toHaveAttribute("href", "/auth/github/login");
	await expect(linuxDoButton).toHaveAttribute("href", "/auth/linuxdo/login");
	await expect(
		page.getByRole("heading", {
			name: "集中查看与你相关的 GitHub 动态",
		}),
	).toBeVisible();
	await expect(
		page.getByText(
			"登录后可在同一页面查看发布更新、获星与关注动态，并使用日报与通知入口；发布内容支持中文润色与要点整理。",
		),
	).toBeVisible();
	await expect(page.getByText("发布更新", { exact: true })).toBeVisible();
	await expect(page.getByText("社交动态", { exact: true })).toBeVisible();
	await expect(page.getByText("日报通知", { exact: true })).toBeVisible();
	await expect(page.getByText("查看发布润色与要点")).toBeVisible();
	await expect(page.getByText("查看获星与关注变化")).toBeVisible();
	await expect(page.getByText(TECH_HINT_PATTERN)).toHaveCount(0);
	await expect(page.getByText(LEGACY_COPY_PATTERN)).toHaveCount(0);
});

test("landing page keeps boot error visible while dev proxy tip stays hidden", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await installLandingApiMocks(page, 500, "boot exploded");

	await page.goto("/");

	const loginButton = page.getByRole("link", { name: "使用 GitHub 登录" });
	const linuxDoButton = page.getByRole("link", { name: "使用 LinuxDO 登录" });
	await expect(loginButton).toBeVisible();
	await expect(linuxDoButton).toBeVisible();
	await expect(
		loginButton.locator('[data-auth-provider-icon="github"]'),
	).toBeVisible();
	await expect(
		linuxDoButton.locator('[data-auth-provider-icon="linuxdo"]'),
	).toBeVisible();
	await expect(page.getByText("boot exploded")).toBeVisible();
	await expect(page.getByText(TECH_HINT_PATTERN)).toHaveCount(0);
	await expect(page.getByText(LEGACY_COPY_PATTERN)).toHaveCount(0);
});

test("landing page keeps the GitHub CTA above the fold on mobile", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await page.setViewportSize({ width: 375, height: 667 });
	await installLandingApiMocks(page, 401, "unauthorized");

	await page.goto("/");

	const loginButton = page.getByRole("link", { name: "使用 GitHub 登录" });
	const linuxDoButton = page.getByRole("link", { name: "使用 LinuxDO 登录" });
	await expect(loginButton).toBeVisible();
	await expect(linuxDoButton).toBeVisible();
	await expect(
		loginButton.locator('[data-auth-provider-icon="github"]'),
	).toBeVisible();
	await expect(
		linuxDoButton.locator('[data-auth-provider-icon="linuxdo"]'),
	).toBeVisible();

	const viewport = await page.evaluate(() => ({
		scrollY: window.scrollY,
		height: window.innerHeight,
		width: window.innerWidth,
		pageOverflow: document.documentElement.scrollWidth - window.innerWidth,
	}));
	expect(viewport.scrollY).toBe(0);
	expect(viewport.pageOverflow).toBeLessThanOrEqual(1);

	const loginCard = page.locator("[data-landing-login-card]");
	const loginCardRect = await loginCard.boundingBox();
	expect(loginCardRect).not.toBeNull();
	expect(loginCardRect?.width ?? 0).toBeLessThanOrEqual(viewport.width);

	const githubRect = await loginButton.evaluate((element) => {
		const rect = element.getBoundingClientRect();
		return {
			top: rect.top,
			bottom: rect.bottom,
			height: rect.height,
		};
	});
	const linuxDoRect = await linuxDoButton.evaluate((element) => {
		const rect = element.getBoundingClientRect();
		return {
			top: rect.top,
			bottom: rect.bottom,
			height: rect.height,
		};
	});

	expect(githubRect.top).toBeGreaterThanOrEqual(0);
	expect(githubRect.height).toBeGreaterThan(0);
	expect(githubRect.bottom).toBeLessThanOrEqual(viewport.height);
	expect(linuxDoRect.top).toBeGreaterThanOrEqual(0);
	expect(linuxDoRect.height).toBeGreaterThan(0);
	expect(linuxDoRect.bottom).toBeLessThanOrEqual(viewport.height);
});

for (const touch of [false, true]) {
	test(`landing controls keep compact proportions with ${touch ? "touch" : "mouse"} input`, async ({
		browser,
		baseURL,
	}) => {
		const context = await browser.newContext({ hasTouch: touch, baseURL });
		const page = await context.newPage();
		try {
			await installPasskeyBrowserMock(page);
			await installLandingApiMocks(page, 401, "unauthorized");
			await page.goto("/");
			await expect(page.locator("[data-landing-login-cta]")).toBeVisible();
			const widths = touch
				? [320, 390, 768, 911, 1024]
				: [
						320, 375, 390, 414, 639, 640, 757, 767, 768, 853, 911, 1023, 1024,
						1279, 1280, 1440, 1535, 1536, 1600,
					];
			for (const width of widths) {
				await page.setViewportSize({ width, height: width < 640 ? 844 : 900 });
				const geometry = await page.evaluate(() => {
					const card = document.querySelector<HTMLElement>(
						"[data-landing-login-card]",
					)!;
					const content = card.querySelector<HTMLElement>(
						"[data-slot=card-content]",
					)!;
					const title = document.querySelector<HTMLElement>("h1")!;
					const buttons = [
						"[data-landing-login-cta]",
						"[data-landing-linuxdo-cta]",
						"[data-landing-passkey-login-cta]",
					].map((selector) => card.querySelector<HTMLElement>(selector)!);
					const contentRect = content.getBoundingClientRect();
					const contentStyle = getComputedStyle(content);
					const cardStyle = getComputedStyle(card);
					const introduction = document.querySelector<HTMLElement>(
						"[data-landing-introduction]",
					)!;
					const introductionStyle = getComputedStyle(introduction);
					const surface = document.querySelector<HTMLElement>(
						"[data-landing-content]",
					)!;
					return {
						surfaceLeft: surface.getBoundingClientRect().left,
						surfaceRight: surface.getBoundingClientRect().right,
						surfaceBackground: getComputedStyle(surface).backgroundColor,
						introductionBorder: parseFloat(introductionStyle.borderLeftWidth),
						introductionRadius: parseFloat(
							introductionStyle.borderTopLeftRadius,
						),
						introductionShadow: introductionStyle.boxShadow,
						introductionBackground: introductionStyle.backgroundImage,
						highlightBackgrounds: Array.from(
							introduction.querySelectorAll("li"),
							(item) => getComputedStyle(item).backgroundColor,
						),
						cardBorder: parseFloat(cardStyle.borderLeftWidth),
						cardRadius: parseFloat(cardStyle.borderTopLeftRadius),
						cardShadow: cardStyle.boxShadow,
						cardBackground: cardStyle.backgroundColor,
						contentPadding: parseFloat(contentStyle.paddingLeft),
						pageWidth: document.documentElement.clientWidth,
						scrollWidth: document.documentElement.scrollWidth,
						cardWidth: card.getBoundingClientRect().width,
						gridWidth:
							surface.getBoundingClientRect().width -
							parseFloat(getComputedStyle(surface).paddingLeft) -
							parseFloat(getComputedStyle(surface).paddingRight),
						contentWidth:
							contentRect.width -
							parseFloat(contentStyle.paddingLeft) -
							parseFloat(contentStyle.paddingRight),
						contentLeft:
							contentRect.left + parseFloat(contentStyle.paddingLeft),
						titleSize: parseFloat(getComputedStyle(title).fontSize),
						buttons: buttons.map((button) => ({
							width: button.getBoundingClientRect().width,
							height: button.getBoundingClientRect().height,
							left: button.getBoundingClientRect().left,
							top: button.getBoundingClientRect().top,
							fontSize: parseFloat(getComputedStyle(button).fontSize),
							overflow: button.scrollWidth - button.clientWidth,
						})),
					};
				});
				expect(geometry.scrollWidth).toBeLessThanOrEqual(
					geometry.pageWidth + 1,
				);
				if (width < 1024)
					expect(
						Math.abs(geometry.cardWidth - geometry.gridWidth),
					).toBeLessThanOrEqual(1);
				expect(geometry.titleSize).toBeGreaterThanOrEqual(26);
				expect(geometry.titleSize).toBeLessThanOrEqual(40);
				for (const background of geometry.highlightBackgrounds) {
					expect(background).not.toBe("rgba(0, 0, 0, 0)");
				}
				if (width < 640) {
					expect(geometry.surfaceLeft).toBeCloseTo(0, 0);
					expect(geometry.surfaceRight).toBeCloseTo(geometry.pageWidth, 0);
					expect(geometry.surfaceBackground).not.toBe("rgba(0, 0, 0, 0)");
					expect(geometry.cardBackground).toBe("rgba(0, 0, 0, 0)");
					expect(geometry.introductionBackground).toBe("none");
					expect(geometry.introductionBorder).toBe(0);
					expect(geometry.introductionRadius).toBe(0);
					expect(geometry.introductionShadow).toBe("none");
					expect(geometry.cardBorder).toBe(0);
					expect(geometry.cardRadius).toBe(0);
					expect(geometry.cardShadow).toBe("none");
					expect(geometry.contentPadding).toBe(0);
				} else {
					expect(geometry.surfaceBackground).toBe("rgba(0, 0, 0, 0)");
					expect(geometry.introductionBackground).not.toBe("none");
					expect(geometry.introductionBorder).toBe(1);
					expect(geometry.introductionRadius).toBe(32);
					expect(geometry.introductionShadow).not.toBe("none");
					expect(geometry.cardBorder).toBe(1);
					expect(geometry.cardRadius).toBe(28);
					expect(geometry.cardShadow).not.toBe("none");
					expect(geometry.cardBackground).not.toBe("rgba(0, 0, 0, 0)");
					expect(geometry.contentPadding).toBe(24);
				}
				const horizontal = width >= 640 && width < 1024;
				if (horizontal)
					expect(geometry.contentWidth).toBeGreaterThanOrEqual(512);
				const columnWidth = horizontal
					? (geometry.contentWidth - 24) / 3
					: geometry.contentWidth;
				for (const [index, button] of geometry.buttons.entries()) {
					expect(button.width).toBeCloseTo(columnWidth, 0);
					expect(button.height).toBe(touch || width < 640 ? 44 : 40);
					expect(button.fontSize).toBe(14);
					expect(
						Math.abs(
							button.left -
								geometry.contentLeft -
								(horizontal ? index * (columnWidth + 12) : 0),
						),
					).toBeLessThanOrEqual(1);
					if (horizontal)
						expect(button.top).toBeCloseTo(geometry.buttons[0].top, 0);
					else if (index > 0)
						expect(button.top).toBeGreaterThanOrEqual(
							geometry.buttons[index - 1].top +
								geometry.buttons[index - 1].height +
								9,
						);
					expect(button.overflow).toBeLessThanOrEqual(1);
				}
			}
			await page.setViewportSize({ width: 768, height: 1024 });
			await page.evaluate(() => {
				document.documentElement.style.fontSize = "200%";
			});
			const scaled = await page
				.locator("[data-landing-login-actions] > *")
				.evaluateAll((buttons) => ({
					buttons: buttons.map((button) => ({
						height: button.getBoundingClientRect().height,
						fontSize: parseFloat(getComputedStyle(button).fontSize),
						overflow: button.scrollWidth - button.clientWidth,
					})),
					pageOverflow:
						document.documentElement.scrollWidth -
						document.documentElement.clientWidth,
				}));
			for (const button of scaled.buttons) {
				expect(button.fontSize).toBe(28);
				expect(button.height).toBeGreaterThanOrEqual(touch ? 88 : 80);
				expect(button.overflow).toBeLessThanOrEqual(1);
			}
			expect(scaled.pageOverflow).toBeLessThanOrEqual(1);
		} finally {
			await context.close();
		}
	});
}

test("landing page disables passkey actions when browser support is unavailable", async ({
	page,
}) => {
	await installPasskeyUnsupportedBrowser(page);
	await installLandingApiMocks(page, 401, "unauthorized");

	await page.goto("/");

	const passkeyLoginButton = page.getByRole("button", {
		name: "使用 Passkey 登录",
	});
	const passkeyRegisterButton = page.getByRole("button", {
		name: "首次使用？创建 Passkey 并继续绑定 GitHub",
	});

	await expect(passkeyLoginButton).toBeDisabled();
	await expect(passkeyRegisterButton).toBeDisabled();
	await expect(
		page.getByText(
			"当前浏览器不支持 Passkey；你仍然可以继续使用 GitHub / LinuxDO 登录。",
		),
	).toBeVisible();
});

test("landing page preserves native modified and middle-click OAuth semantics", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await installLandingApiMocks(page, 401, "unauthorized");
	await page
		.context()
		.route("**/auth/github/login", (route) => route.fulfill({ status: 204 }));

	await page.goto("/");
	await expect(page.locator("[data-landing-login-cta]")).toBeVisible({
		timeout: 15_000,
	});

	const interaction = await page.evaluate(() => {
		const link = document.querySelector<HTMLAnchorElement>(
			"[data-landing-login-cta]",
		);
		if (!link) throw new Error("GitHub login link not found");

		const modifiedClick = new MouseEvent("click", {
			bubbles: true,
			cancelable: true,
			button: 0,
			ctrlKey: true,
		});
		link.dispatchEvent(modifiedClick);

		const middleClick = new MouseEvent("click", {
			bubbles: true,
			cancelable: true,
			button: 1,
		});
		link.dispatchEvent(middleClick);

		return {
			href: link.getAttribute("href"),
			modifiedDefaultPrevented: modifiedClick.defaultPrevented,
			middleDefaultPrevented: middleClick.defaultPrevented,
			ariaDisabled: link.getAttribute("aria-disabled"),
		};
	});

	expect(interaction).toEqual({
		href: "/auth/github/login",
		modifiedDefaultPrevented: false,
		middleDefaultPrevented: false,
		ariaDisabled: null,
	});
});

test("landing page locks every login action while GitHub OAuth is starting", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await installLandingApiMocks(page, 401, "unauthorized");
	const pendingAuth = await installPendingAuthRedirect(page, "github");

	try {
		await page.goto("/");
		await expect(page.locator("[data-landing-login-cta]")).toBeVisible({
			timeout: 15_000,
		});

		const pendingState = await page.evaluate(
			() =>
				new Promise((resolve) => {
					const link = document.querySelector<HTMLAnchorElement>(
						"[data-landing-login-cta]",
					);
					if (!link) throw new Error("GitHub login link not found");
					for (let index = 0; index < 2; index += 1) {
						link.dispatchEvent(
							new MouseEvent("click", {
								bubbles: true,
								cancelable: true,
								button: 0,
							}),
						);
					}
					requestAnimationFrame(() => {
						resolve({
							githubName: link.textContent?.trim(),
							githubDisabled: link.getAttribute("aria-disabled"),
							githubDataDisabled: link.getAttribute("data-disabled"),
							githubSpinner: Boolean(link.querySelector("svg.animate-spin")),
							linuxdoDisabled: document
								.querySelector("[data-landing-linuxdo-cta]")
								?.getAttribute("aria-disabled"),
							linuxdoDataDisabled: document
								.querySelector("[data-landing-linuxdo-cta]")
								?.getAttribute("data-disabled"),
							passkeyLoginDisabled: document.querySelector<HTMLButtonElement>(
								"[data-landing-passkey-login-cta]",
							)?.disabled,
							passkeyRegisterDisabled:
								document.querySelector<HTMLButtonElement>(
									"[data-landing-passkey-register-cta]",
								)?.disabled,
							cardBusy: document
								.querySelector("[data-landing-login-card]")
								?.getAttribute("aria-busy"),
						});
					});
				}),
		);
		expect(pendingState).toEqual({
			githubName: "正在跳转到 GitHub…",
			githubDisabled: "true",
			githubDataDisabled: "true",
			githubSpinner: true,
			linuxdoDisabled: "true",
			linuxdoDataDisabled: "true",
			passkeyLoginDisabled: true,
			passkeyRegisterDisabled: true,
			cardBusy: "true",
		});
		await expect.poll(() => pendingAuth.count()).toBe(1);
	} finally {
		await pendingAuth.release();
	}
});

test("landing page shows the LinuxDO redirect state without a second OAuth request", async ({
	page,
}) => {
	await installPasskeyBrowserMock(page);
	await installLandingApiMocks(page, 401, "unauthorized");
	const pendingAuth = await installPendingAuthRedirect(page, "linuxdo");

	try {
		await page.goto("/");
		await expect(page.locator("[data-landing-linuxdo-cta]")).toBeVisible({
			timeout: 15_000,
		});

		const pendingState = await page.evaluate(
			() =>
				new Promise((resolve) => {
					const link = document.querySelector<HTMLAnchorElement>(
						"[data-landing-linuxdo-cta]",
					);
					if (!link) throw new Error("LinuxDO login link not found");
					for (let index = 0; index < 2; index += 1) {
						link.dispatchEvent(
							new MouseEvent("click", {
								bubbles: true,
								cancelable: true,
								button: 0,
							}),
						);
					}
					requestAnimationFrame(() => {
						resolve({
							linuxdoName: link.textContent?.trim(),
							githubDisabled: document
								.querySelector("[data-landing-login-cta]")
								?.getAttribute("aria-disabled"),
							githubDataDisabled: document
								.querySelector("[data-landing-login-cta]")
								?.getAttribute("data-disabled"),
							linuxdoDisabled: link.getAttribute("aria-disabled"),
							linuxdoDataDisabled: link.getAttribute("data-disabled"),
							linuxdoSpinner: Boolean(link.querySelector("svg.animate-spin")),
							passkeyLoginDisabled: document.querySelector<HTMLButtonElement>(
								"[data-landing-passkey-login-cta]",
							)?.disabled,
							passkeyRegisterDisabled:
								document.querySelector<HTMLButtonElement>(
									"[data-landing-passkey-register-cta]",
								)?.disabled,
							cardBusy: document
								.querySelector("[data-landing-login-card]")
								?.getAttribute("aria-busy"),
						});
					});
				}),
		);
		expect(pendingState).toEqual({
			linuxdoName: "正在跳转到 LinuxDO…",
			githubDisabled: "true",
			githubDataDisabled: "true",
			linuxdoDisabled: "true",
			linuxdoDataDisabled: "true",
			linuxdoSpinner: true,
			passkeyLoginDisabled: true,
			passkeyRegisterDisabled: true,
			cardBusy: "true",
		});
		await expect.poll(() => pendingAuth.count()).toBe(1);
	} finally {
		await pendingAuth.release();
	}
});

for (const pendingPasskey of [
	{
		action: "authenticate" as const,
		ctaSelector: "[data-landing-passkey-login-cta]",
		pendingCopy: "正在验证 Passkey…",
	},
	{
		action: "register" as const,
		ctaSelector: "[data-landing-passkey-register-cta]",
		pendingCopy: "正在创建 Passkey…",
	},
]) {
	test(`landing page locks every login action while Passkey ${pendingPasskey.action} is starting`, async ({
		page,
	}) => {
		await installPasskeyBrowserMock(page);
		await installLandingApiMocks(page, 401, "unauthorized");
		const pendingOptions = await installPendingPasskeyOptions(
			page,
			pendingPasskey.action,
		);

		try {
			await page.goto("/");
			const activePasskeyButton = page.locator(pendingPasskey.ctaSelector);
			await expect(activePasskeyButton).toBeVisible({ timeout: 15_000 });
			await page.evaluate((selector) => {
				const button = document.querySelector<HTMLButtonElement>(selector);
				if (!button) throw new Error("Passkey login button not found");
				for (let index = 0; index < 2; index += 1) {
					button.dispatchEvent(
						new MouseEvent("click", {
							bubbles: true,
							cancelable: true,
							button: 0,
						}),
					);
				}
			}, pendingPasskey.ctaSelector);
			await expect.poll(() => pendingOptions.count()).toBe(1);

			await expect(activePasskeyButton).toHaveText(pendingPasskey.pendingCopy);
			await expect(activePasskeyButton).toBeDisabled();
			await expect(page.locator("[data-landing-login-cta]")).toHaveAttribute(
				"aria-disabled",
				"true",
			);
			await expect(page.locator("[data-landing-linuxdo-cta]")).toHaveAttribute(
				"aria-disabled",
				"true",
			);
			await expect(
				page.locator("[data-landing-passkey-login-cta]"),
			).toBeDisabled();
			await expect(
				page.locator("[data-landing-passkey-register-cta]"),
			).toBeDisabled();
			await expect(page.locator("[data-landing-login-card]")).toHaveAttribute(
				"aria-busy",
				"true",
			);

			const disabledOAuthClick = await page.evaluate(() => {
				const link = document.querySelector<HTMLAnchorElement>(
					"[data-landing-login-cta]",
				);
				if (!link) throw new Error("GitHub login link not found");
				const click = new MouseEvent("click", {
					bubbles: true,
					cancelable: true,
					button: 0,
				});
				link.dispatchEvent(click);
				return click.defaultPrevented;
			});
			expect(disabledOAuthClick).toBe(true);
			expect(pendingOptions.count()).toBe(1);
		} finally {
			await pendingOptions.release();
		}
	});
}
