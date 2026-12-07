import type { Meta, StoryObj } from "@storybook/react-vite";
import { expect, fn, userEvent, within } from "storybook/test";

import { JobQueueOverview } from "@/admin/JobQueueOverview";
import type { AdminJobsQueueView } from "@/api";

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
		await expect(canvas.getByText("等待会话 2")).toBeVisible();
		await userEvent.click(
			canvas.getByRole("button", { name: "润色 等待会话 2" }),
		);
		await expect(args.onDrilldown).toHaveBeenCalledWith(
			"polish",
			"awaiting_session",
		);
	},
};

export const AwaitingProducerStates: Story = {
	args: { queues: awaitingProducerQueues },
	tags: ["job-queue-overview"],
	play: async ({ canvasElement }) => {
		const canvas = within(canvasElement);
		// Sources without a producer report null: those states must read as
		// 未接入, never as a zero.
		expect(canvas.queryByRole("button", { name: /待编排/ })).toBeNull();
		expect(canvas.queryByRole("button", { name: /等待会话/ })).toBeNull();
		await expect(canvas.getByText("1 个来源不可用")).toBeVisible();
	},
};

export const Loading: Story = {
	args: { queues: null, loading: true },
};

export const Empty: Story = {
	args: { queues: [], loading: false },
};
