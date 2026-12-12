import { RefreshCcw } from "lucide-react";

import { cn } from "@/lib/utils";

export const POLISH_PENDING_AUTO_DESCRIPTION =
	"刚发现这条结果还没准备好，正在自动重试，请稍候。";
export const POLISH_PENDING_MANUAL_DESCRIPTION = "正在重新润色，请稍候。";

/**
 * Replacement surface for a polish lane while a request is in flight.
 *
 * It carries no reading content on purpose: showing the original text here
 * makes readers mistake it for the polish result.
 */
export function PolishPendingPanel(props: {
	description: string;
	title?: string;
	className?: string;
}) {
	const { description, title = "润色结果准备中", className } = props;
	return (
		<div
			className={cn(
				"flex min-h-[180px] flex-col items-center justify-center rounded-2xl border border-border/55 bg-muted/20 px-6 py-10 text-center",
				className,
			)}
			data-polish-pending="true"
			role="status"
		>
			<div className="mb-4 flex size-11 items-center justify-center rounded-full border border-border/60 bg-background/85 shadow-sm">
				<RefreshCcw className="size-4 animate-spin text-foreground/70" />
			</div>
			<p className="text-sm font-medium text-foreground">{title}</p>
			<p className="mt-2 max-w-[24rem] text-sm leading-6 text-muted-foreground">
				{description}
			</p>
		</div>
	);
}
