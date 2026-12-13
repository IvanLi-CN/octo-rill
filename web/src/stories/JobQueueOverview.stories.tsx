import type { Meta, StoryObj } from "@storybook/react-vite";
import { expect, fn, userEvent, within } from "storybook/test";

import { JobQueueOverview } from "@/admin/JobQueueOverview";
import type { AdminJobsQueueHistorySample, AdminJobsQueueView } from "@/api";

const queues: AdminJobsQueueView[] = [
	{
		key: "star",
		label: "星标与账号采集",
		oldest_wait_seconds: 24,
		failed_24h: 0,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 2,
				running: 1,
				awaiting_session: null,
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
		oldest_wait_seconds: 320,
		failed_24h: 1,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 3,
				running: 2,
				awaiting_session: null,
				blocked: null,
			},
			{
				source: "repo_release_work_items",
				state: "ok",
				awaiting_plan: null,
				queued: 5,
				running: 1,
				awaiting_session: null,
				blocked: 2,
			},
			{
				source: "repo_release_backoff",
				state: "ok",
				awaiting_plan: null,
				queued: 7,
				running: 0,
				awaiting_session: null,
				blocked: null,
			},
		],
	},
	{
		key: "brief",
		label: "日报",
		oldest_wait_seconds: 95,
		failed_24h: 2,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 4,
				running: 1,
				awaiting_session: null,
				blocked: null,
			},
			{
				source: "briefs_backlog",
				state: "ok",
				awaiting_plan: 12,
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
		oldest_wait_seconds: 640,
		failed_24h: 3,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 1,
				running: 2,
				awaiting_session: 2,
				blocked: null,
			},
			{
				source: "content_work_items",
				state: "ok",
				awaiting_plan: null,
				queued: 9,
				running: 3,
				awaiting_session: null,
				blocked: 4,
			},
		],
	},
	{
		key: "ops",
		label: "运维",
		oldest_wait_seconds: 0,
		failed_24h: 0,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 0,
				running: 0,
				awaiting_session: null,
				blocked: null,
			},
		],
	},
];

const awaitingProducerQueues: AdminJobsQueueView[] = [
	{
		key: "polish",
		label: "润色",
		oldest_wait_seconds: null,
		failed_24h: 0,
		sources: [
			{
				source: "job_tasks",
				state: "ok",
				awaiting_plan: null,
				queued: 3,
				running: 1,
				awaiting_session: null,
				blocked: null,
			},
		],
	},
	{
		key: "release",
		label: "Release 同步与仓库刷新",
		oldest_wait_seconds: 30,
		failed_24h: 0,
		sources: [
			{
				source: "repo_release_work_items",
				state: "unavailable",
				awaiting_plan: null,
				queued: 0,
				running: 0,
				awaiting_session: null,
				blocked: null,
			},
		],
	},
];

const HISTORY_KEYS = [
	"total",
	"star",
	"release",
	"brief",
	"polish",
	"ops",
] as const;

/**
 * Twelve minutes of samples, one per consumer group plus the aggregate row.
 *
 * The series move for different reasons on purpose: `brief` keeps a steady
 * awaiting-plan backlog, `polish` grows through the outage window, and `ops`
 * never reports `awaiting_session`, so its line must be absent rather than flat.
 */
const history: AdminJobsQueueHistorySample[] = Array.from(
	{ length: 12 },
	(_, index) =>
		HISTORY_KEYS.map((key, keyIndex): AdminJobsQueueHistorySample => {
			const wave = index + keyIndex;
			const awaitingSession =
				key === "polish"
					? 1 + (index % 3)
					: key === "total"
						? 1 + (index % 3)
						: null;
			return {
				bucket_start: new Date(
					Date.UTC(2026, 2, 1, 8, index * 5),
				).toISOString(),
				consumer_group: key,
				awaiting_plan: key === "brief" ? 12 - (index % 4) : null,
				queued: key === "total" ? 20 + (wave % 7) : 2 + (wave % 5),
				running: key === "total" ? 6 : keyIndex % 3,
				awaiting_session: awaitingSession,
				blocked:
					key === "polish"
						? 4 + (index % 2)
						: key === "total"
							? 4 + (index % 2)
							: null,
				failed_24h: keyIndex,
				oldest_wait_seconds: 60 * (index + 1),
			};
		}),
).flat();

const meta = {
	title: "Admin/Job Queue Overview",
	component: JobQueueOverview,
	tags: ["autodocs"],
	parameters: {
		layout: "padded",
		docs: {
			description: {
				component:
					"队列深度视图按消费组统计待办：待编排 / 待派发 / 执行中 / 等待会话 / 阻塞，并区分队列来源。来源标记为 unavailable 时只计数、不按 0 解释；尚未由运行时产生的分段保持缺省而不是显示 0。",
			},
		},
	},
	args: {
		queues,
		history,
		historyWindow: "24h",
		historyLoading: false,
		historyError: null,
		historyGeneratedAt: "2026-03-01T08:55:00Z",
		onWindowChange: fn(),
		onRefresh: fn(),
		loading: false,
		onDrilldown: fn(),
	},
	render: (args) => (
		<div className="mx-auto max-w-3xl">
			<JobQueueOverview {...args} />
		</div>
	),
} satisfies Meta<typeof JobQueueOverview>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
	tags: ["job-queue-overview"],
	play: async ({ canvasElement, args }) => {
		const canvas = within(canvasElement);
		await userEvent.click(
			canvas.getByRole("button", { name: "润色 执行中 5" }),
		);
		await expect(args.onDrilldown).toHaveBeenCalledWith("polish", "running");
		await userEvent.click(canvas.getByRole("button", { name: "润色 阻塞 4" }));
		await expect(args.onDrilldown).toHaveBeenCalledWith("polish", "blocked");
		await userEvent.click(
			canvas.getByRole("button", { name: "润色 等待会话 2" }),
		);
		await expect(args.onDrilldown).toHaveBeenCalledWith(
			"polish",
			"awaiting_session",
		);
		// The window switch re-requests history instead of re-fetching the live
		// overview: they are different sources.
		await userEvent.click(canvas.getByRole("button", { name: "7 天" }));
		await expect(args.onWindowChange).toHaveBeenCalledWith("7d");
	},
};

export const AwaitingProducerStates: Story = {
	args: { queues: awaitingProducerQueues, history: [] },
	tags: ["job-queue-overview"],
	play: async ({ canvasElement }) => {
		// Sources without a producer report null: those states must read as
		// 未接入, never as a zero. The total cell aggregates the same sources, so
		// it reports them too rather than claiming a number it cannot know.
		for (const key of ["total", "polish", "release"]) {
			const cell = canvasElement.querySelector(
				`[data-queue-overview-cell="${key}"]`,
			);
			expect(cell).not.toBeNull();
			const scoped = within(cell as HTMLElement);
			expect(scoped.getByText("待编排 未接入")).toBeVisible();
			expect(scoped.getByText("等待会话 未接入")).toBeVisible();
		}
		// The total reports the release group's failed source; polish has none.
		for (const key of ["total", "release"]) {
			const cell = canvasElement.querySelector(
				`[data-queue-overview-cell="${key}"]`,
			);
			expect(
				within(cell as HTMLElement).getByText("1 个来源不可用"),
			).toBeVisible();
		}
	},
};

export const Loading: Story = {
	args: {
		queues: null,
		history: null,
		historyLoading: true,
		historyGeneratedAt: null,
		loading: true,
	},
};

export const Empty: Story = {
	args: { queues: [], history: [], loading: false },
};

/** The history request failed while the live overview succeeded. */
export const HistoryUnavailable: Story = {
	args: {
		history: null,
		historyError: "历史不可用",
		historyGeneratedAt: null,
	},
};
