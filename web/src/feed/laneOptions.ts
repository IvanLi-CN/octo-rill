import { FileText, type LucideIcon, Sparkles } from "lucide-react";

import {
	isLaneCapableFeedItem,
	type FeedItem,
	type FeedLane,
} from "@/feed/types";

export const PAGE_DEFAULT_LANE_STORAGE_KEY =
	"octo-rill.dashboard.releaseDefaultLane";

export const DEFAULT_PAGE_LANE: FeedLane = "smart";

export const FEED_LANE_OPTIONS: Array<{
	lane: FeedLane;
	label: string;
	icon: LucideIcon;
}> = [
	{ lane: "original", label: "原文", icon: FileText },
	{ lane: "smart", label: "润色", icon: Sparkles },
];

export function isFeedLane(value: unknown): value is FeedLane {
	return value === "original" || value === "smart";
}

export function resolvePreferredLaneForItem(
	item: FeedItem,
	preferredLane: FeedLane,
): FeedLane {
	if (!isLaneCapableFeedItem(item)) {
		return "original";
	}
	const lane = preferredLane === "translated" ? "smart" : preferredLane;
	if (item.smart?.status === "insufficient") {
		return "smart";
	}
	if (lane === "smart" && item.smart?.status === "disabled") {
		return "original";
	}
	return lane;
}

export function resolveDisplayLaneForFeed(
	items: FeedItem[],
	preferredLane: FeedLane,
): FeedLane {
	const lane = preferredLane === "translated" ? "smart" : preferredLane;
	if (lane === "original" || items.length === 0) {
		return lane;
	}
	return items.some((item) => resolvePreferredLaneForItem(item, lane) === lane)
		? lane
		: "original";
}
