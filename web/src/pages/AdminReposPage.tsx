import type { MeResponse } from "@/api";
import { AdminRepoGovernance } from "@/admin/AdminRepoGovernance";
import { AdminHeader } from "@/layout/AdminHeader";
import { AppMetaFooter } from "@/layout/AppMetaFooter";
import { AppShell } from "@/layout/AppShell";
import { VersionUpdateNotice } from "@/layout/VersionUpdateNotice";

export function AdminReposPage({ me }: { me: MeResponse }) {
	return (
		<AppShell
			header={<AdminHeader user={me.user} activeNav="repos" />}
			notice={<VersionUpdateNotice />}
			footer={<AppMetaFooter />}
			mobileChrome
		>
			<div className="space-y-3 sm:space-y-4">
				<p className="text-muted-foreground text-sm">
					这里只看逐仓同步账本驱动的仓库池、老化分布与逐仓结果；交互刷新与
					webhook 刷新同样写入账本。
				</p>
				<AdminRepoGovernance />
			</div>
		</AppShell>
	);
}
