import { resolveDemoSafeAuthHref } from "@/demo/auth";

export const GITHUB_AUTH_INVALID_NOTICE_MESSAGE =
	"GitHub 授权已失效，通知与 Star 同步已暂停；重新授权后恢复。";
export const GITHUB_REAUTHORIZE_RETRY_MESSAGE =
	"GitHub 授权已失效，请重新授权后重试";
export const GITHUB_REAUTHORIZE_ACTION_LABEL = "重新授权 GitHub";

const CREDENTIAL_REFUSAL_PATTERNS = [
	/\bhttp\s+401\b/i,
	/\b401\s+unauthorized\b/i,
	/\bgithub returned 401\b/i,
	/\bcredentials_invalid\b/i,
	/\bcredentials_forbidden\b/i,
];

export function isGitHubCredentialRefusalMessage(
	message: string | null | undefined,
) {
	if (!message) return false;
	return CREDENTIAL_REFUSAL_PATTERNS.some((pattern) => pattern.test(message));
}

export function isGitHubCredentialRefusalError(error: unknown) {
	if (error instanceof Error) {
		return isGitHubCredentialRefusalMessage(error.message);
	}
	if (typeof error === "string") {
		return isGitHubCredentialRefusalMessage(error);
	}
	return false;
}

export function startGitHubReauthorization() {
	window.location.assign(
		resolveDemoSafeAuthHref("/auth/github/connect", "connect"),
	);
}
