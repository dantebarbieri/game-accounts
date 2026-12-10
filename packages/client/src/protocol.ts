export const PROTOCOL = "danteb.accounts.v1";
export type Scope = "game" | "accounts";
export interface Account {
  id: string;
  name: string;
  kind: "guest" | "full" | "bot" | "legacy_unclaimed";
  flag?: string | null;
}
export interface TokenResponse {
  access_token: string;
  expires_at: number;
  account: Account;
}
export function isTokenResponse(value: unknown): value is TokenResponse {
  if (!value || typeof value !== "object") return false;
  const v = value as TokenResponse;
  return typeof v.access_token === "string" && v.access_token.length > 0 &&
    typeof v.expires_at === "number" && Number.isFinite(v.expires_at) &&
    !!v.account && typeof v.account.id === "string" && typeof v.account.name === "string" &&
    ["guest", "full", "bot", "legacy_unclaimed"].includes(v.account.kind);
}
export function trustedReply(event: Pick<MessageEvent, "origin" | "source">, origin: string, source: Window | null): boolean {
  return source !== null && event.origin === origin && event.source === source;
}
