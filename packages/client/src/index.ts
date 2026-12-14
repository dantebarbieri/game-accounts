import { PROTOCOL, isTokenResponse, trustedReply, type Account, type Scope, type TokenResponse } from "./protocol.js";
import { readEvents, type ServerEvent } from "./sse.js";
import { AccountsError, accountErrorMessage, fetchJson, notificationOperation } from "./errors.js";
export { AccountsError, accountErrorMessage };
export { readEvents, PROTOCOL, trustedReply };
export { formatAccountSymbol } from "./symbol.js";
export { registerAccountHeader } from "./header.js";
export type { AccountHeaderElement } from "./header.js";
export type { Account, Scope, TokenResponse, ServerEvent };
import { historyQuery, type ActivityItem, type HistoryDetail, type HistoryFilter, type HistoryFilters, type HistoryItem, type Page } from "./history.js";
export { historyQuery };
export type * from "./history.js";

export interface ActiveGame {
  match: string; game: string; url: string; your_turn: boolean;
  deadline?: string | null; opponents?: Account[]; time_control?: unknown;
}
type BackendGame = ActiveGame & { local_ref?: string };
export interface AccountState {
  status: "idle" | "connecting" | "ready" | "unavailable";
  account: Account | null;
  games: ActiveGame[];
  matchmaking: unknown;
  error?: string;
}
export interface AccountsOptions { origin?: string; timeoutMs?: number; events?: boolean }
type Pending = { resolve: (value: TokenResponse) => void; reject: (error: Error) => void; timer: ReturnType<typeof setTimeout>; source: Window };
const delay = (ms: number, signal: AbortSignal) => new Promise<void>(resolve => {
  if (signal.aborted) return resolve();
  const timer = setTimeout(finish, ms);
  function finish() { clearTimeout(timer); signal.removeEventListener("abort", finish); resolve(); }
  signal.addEventListener("abort", finish, { once: true });
});

export class AccountsClient {
  readonly origin: string;
  private options: AccountsOptions;
  private frame?: HTMLIFrameElement;
  private popup: Window | null = null;
  private firstPartyRequired = false;
  private popupCompletion?: Promise<void>;
  private frameLoaded?: Promise<void>;
  private pending = new Map<string, Pending>();
  private tokens = new Map<Scope, TokenResponse>();
  private listeners = new Set<() => void>();
  private eventListeners = new Set<(event: ServerEvent) => void>();
  private controller?: AbortController;
  private eventsStarted = false;
  private channel?: BroadcastChannel;
  private refreshTimers = new Map<Scope, ReturnType<typeof setTimeout>>();
  private inFlight = new Map<Scope, Promise<string>>();
  private generation = 0;
  private snapshot: AccountState = { status: "idle", account: null, games: [], matchmaking: null };
  constructor(options: AccountsOptions = {}) {
    this.options = options;
    const url = new URL(options.origin ?? "https://accounts.danteb.com");
    if (url.protocol !== "https:" && !["localhost", "127.0.0.1"].includes(url.hostname)) throw new Error("Accounts requires HTTPS");
    this.origin = url.origin;
  }
  getState = (): AccountState => this.snapshot;
  subscribe = (listener: () => void): (() => void) => { this.listeners.add(listener); return () => this.listeners.delete(listener); };
  onEvent(listener: (event: ServerEvent) => void): () => void { this.eventListeners.add(listener); return () => this.eventListeners.delete(listener); }
  private update(patch: Partial<AccountState>) { this.snapshot = { ...this.snapshot, ...patch }; this.listeners.forEach(fn => fn()); }
  private invalidateTokens() {
    this.generation++;
    this.tokens.clear();
    this.inFlight.clear();
  }
  private onMessage = (event: MessageEvent) => {
    if (!event.data || event.data.protocol !== PROTOCOL) return;
    if (event.data.type === "session_changed" &&
        (trustedReply(event, this.origin, this.frame?.contentWindow ?? null) || trustedReply(event, this.origin, this.popup))) {
      this.invalidateTokens();
      void this.getToken("accounts").then(() => this.resync()).catch(() => {});
      return;
    }
    if (typeof event.data.id !== "string") return;
    const pending = this.pending.get(event.data.id);
    if (!pending || !trustedReply(event, this.origin, pending.source)) return;
    if (event.data.type !== "token" && event.data.type !== "error") return;
    this.pending.delete(event.data.id); clearTimeout(pending.timer);
    if (event.data.type === "token" && isTokenResponse(event.data.result)) pending.resolve(event.data.result);
    else pending.reject(new AccountsError(typeof event.data.code === "string" ? event.data.code : "unavailable"));
  };
  private onFocus = () => {
    if (!this.controller || !this.snapshot.account) return;
    if (this.popup && !this.popup.closed) return;
    if (this.firstPartyRequired) {
      void this.getToken("accounts").then(() => this.resync()).catch(error => this.update({ status: "unavailable", error: accountErrorMessage(error) }));
      return;
    }
    this.invalidateTokens();
    void this.getToken("accounts", true).then(() => this.resync()).catch(() => {});
  };
  private mount() {
    if (this.frame) return;
    window.addEventListener("message", this.onMessage);
    window.addEventListener("focus", this.onFocus);
    this.frame = document.createElement("iframe");
    this.frame.hidden = true;
    this.frame.title = "Shared accounts session";
    this.frame.src = `${this.origin}/frame`;
    this.frame.referrerPolicy = "no-referrer";
    this.frameLoaded = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new AccountsError("unavailable")), this.options.timeoutMs ?? 20_000);
      this.frame!.addEventListener("load", () => { clearTimeout(timer); resolve(); }, { once: true });
    });
    document.body.append(this.frame);
  }
  async start(): Promise<void> {
    if (this.controller) return;
    this.controller = new AbortController();
    this.update({ status: "connecting", error: undefined });
    try {
      await this.getToken("accounts");
      await this.resync();
      if (this.options.events !== false) this.startEvents(this.controller.signal);
    } catch (error) {
      this.update({ status: "unavailable", error: accountErrorMessage(error) });
    }
  }
  async getToken(scope: Scope = "game", force = false): Promise<string> {
    const cached = this.tokens.get(scope);
    if (!force && cached && cached.expires_at * 1000 > Date.now() + 120_000) return cached.access_token;
    const existing = this.inFlight.get(scope);
    if (existing) return existing;
    const generation = this.generation;
    const request = this.request("token", scope, force).then(result => {
      if (generation !== this.generation) throw new Error("Accounts session changed; retry the request");
      this.acceptToken(scope, result);
      return result.access_token;
    }).finally(() => { if (this.inFlight.get(scope) === request) this.inFlight.delete(scope); });
    this.inFlight.set(scope, request);
    return request;
  }
  private acceptToken(scope: Scope, result: TokenResponse) {
    const previous = this.snapshot.account?.id;
    if (this.snapshot.account && JSON.stringify(this.snapshot.account) !== JSON.stringify(result.account)) this.invalidateTokens();
    this.tokens.set(scope, result);
    this.update({ account: result.account, status: "ready", error: undefined, ...(previous && previous !== result.account.id ? { games: [], matchmaking: null } : {}) });
    clearTimeout(this.refreshTimers.get(scope));
    this.refreshTimers.set(scope, setTimeout(() => { void this.getToken(scope, true).catch(error => this.update({ status: "unavailable", error: accountErrorMessage(error) })); }, Math.max(1000, result.expires_at * 1000 - Date.now() - 120_000)));
  }
  private async request(type: "token" | "logout", scope: Scope, force = false, target?: Window): Promise<TokenResponse> {
    this.mount();
    if (!target && this.firstPartyRequired && (!this.popup || this.popup.closed)) throw new AccountsError("first_party_required", "Reconnect accounts using the account header button; your browser requires a first-party window.");
    if (!target && (!this.popup || this.popup.closed)) await this.frameLoaded;
    const source = target ?? (this.popup && !this.popup.closed ? this.popup : this.frame!.contentWindow);
    if (!source) throw new AccountsError("unavailable");
    const id = crypto.randomUUID();
    return new Promise((resolve, reject) => {
      const message = { protocol: PROTOCOL, id, type, scope, force };
      const retry = setInterval(() => source.postMessage(message, this.origin), 500);
      const cleanup = () => clearInterval(retry);
      const timer = setTimeout(() => { cleanup(); this.pending.delete(id); reject(new AccountsError("unavailable")); }, this.options.timeoutMs ?? 20_000);
      this.pending.set(id, {
        resolve: value => { cleanup(); resolve(value); },
        reject: error => { cleanup(); reject(error); }, timer, source
      });
      source.postMessage(message, this.origin);
    });
  }
  /** Call directly from a click handler; browsers block unsolicited popup windows. */
  openPopup(action: "token" | "logout" = "token"): Window | null {
    if (navigator.userActivation && !navigator.userActivation.isActive) {
      this.update({ status: "unavailable", error: "Select Reconnect accounts to open the secure account window." });
      return null;
    }
    this.mount();
    this.popup = window.open(`${this.origin}/frame?popup=1`, "danteb-accounts-session", "popup,width=460,height=680");
    if (this.popup) {
      const handle = this.popup;
      this.firstPartyRequired = true;
      this.invalidateTokens();
      this.update({ status: "connecting", error: undefined });
      this.popupCompletion = this.request(action, "accounts", true, handle).then(async accounts => {
        const game = await this.request("token", "game", true, handle);
        if (this.popup !== handle || handle.closed) throw new AccountsError("unavailable", "The accounts window closed before connecting. Select Reconnect accounts to try again.");
        if (accounts.account.id !== game.account.id) throw new AccountsError("invalid_session");
        this.acceptToken("accounts", accounts);
        this.acceptToken("game", game);
        await this.resync();
        if (this.controller && this.options.events !== false) this.startEvents(this.controller.signal);
        handle.postMessage({ protocol: PROTOCOL, type: "handoff_complete" }, this.origin);
        // The frame also closes on the acknowledgment. Closing from the
        // retained opener covers browsers that delay the final message.
        setTimeout(() => { handle.close(); if (this.popup === handle) this.popup = null; }, 100);
      }).catch(error => {
        if (this.popup === handle) this.update({ status: "unavailable", error: accountErrorMessage(error) });
        throw error;
      });
      void this.popupCompletion.catch(() => {});
    } else {
      this.update({ status: "unavailable", error: "The account window was blocked. Allow popups for this game, then select Reconnect accounts." });
    }
    return this.popup;
  }
  loginUrl(op: "login" | "upgrade" = "login"): string {
    const url = new URL("/login", this.origin); url.searchParams.set("op", op); url.searchParams.set("return_to", window.location.origin); return url.href;
  }
  settingsUrl(): string { return `${this.origin}/settings`; }
  async logout(): Promise<void> {
    if (this.firstPartyRequired && (!this.popup || this.popup.closed)) {
      if (!this.openPopup("logout")) throw new Error(this.snapshot.error ?? "Select Sign out to open the secure account window.");
      await this.popupCompletion;
      return;
    }
    this.invalidateTokens();
    this.acceptToken("accounts", await this.request("logout", "accounts"));
    await this.resync();
  }
  async api<T>(path: string, init: RequestInit = {}): Promise<T> {
    if (!path.startsWith("/v1/") || path.startsWith("/v1/session/") || path.startsWith("/v1/auth/")) throw new Error("Use accounts pages for cookie APIs");
    for (let attempt = 0; attempt < 2; attempt++) {
      const headers = new Headers(init.headers);
      headers.set("Authorization", `Bearer ${await this.getToken("accounts", attempt > 0)}`);
      if (init.body) headers.set("Content-Type", "application/json");
      try {
        return await fetchJson<T>(new URL(path, this.origin), { ...init, headers, credentials: "omit", redirect: "error" });
      } catch (error) {
        if (error instanceof AccountsError && error.status === 401 && attempt === 0) continue;
        throw error;
      }
    }
    throw new AccountsError("unauthorized");
  }
  /** The signed-in account's private activity feed, newest first. */
  getActivity(options: { cursor?: string; limit?: number; kind?: string[] } = {}): Promise<Page<ActivityItem>> {
    const params = new URLSearchParams();
    if (options.cursor) params.set("cursor", options.cursor);
    if (options.limit) params.set("limit", String(options.limit));
    options.kind?.forEach(kind => params.append("kind", kind));
    return this.api(`/v1/me/activity?${params}`);
  }
  /** The signed-in account's private game history; full accounts only. */
  getHistory(filter: HistoryFilter = {}): Promise<Page<HistoryItem>> { return this.api(`/v1/me/history?${historyQuery(filter)}`); }
  getHistoryEntry(id: string): Promise<HistoryDetail> { return this.api(`/v1/me/history/${encodeURIComponent(id)}`); }
  getHistoryFilters(): Promise<HistoryFilters> { return this.api("/v1/me/history/filters"); }
  async resync(): Promise<void> {
    const generation = this.generation;
    const [games, matchmaking] = await Promise.all([
      this.api<{ games: BackendGame[] } | BackendGame[]>("/v1/me/games"), this.api<unknown>("/v1/matchmaking/state")
    ]);
    const active = (Array.isArray(games) ? games : games.games).map(game => ({ ...game, match: game.match ?? game.local_ref ?? game.url }));
    if (generation === this.generation) this.update({ games: active, matchmaking, status: "ready", error: undefined });
  }
  private startEvents(signal: AbortSignal) {
    if (this.eventsStarted) return;
    this.eventsStarted = true;
    this.channel = typeof BroadcastChannel === "undefined" ? undefined : new BroadcastChannel(`accounts-events:${this.origin}`);
    this.channel?.addEventListener("message", event => {
      if (event.data?.type === "event") this.dispatch(event.data.event, false);
      if (event.data?.type === "resync") void this.resync().catch(() => {});
    });
    const lead = async () => {
      let cursor = "", wait = 1000;
      while (!signal.aborted) {
        try {
          const headers: Record<string, string> = { Authorization: `Bearer ${await this.getToken("accounts")}`, Accept: "text/event-stream" };
          if (cursor) headers["Last-Event-ID"] = cursor;
          const token = this.tokens.get("accounts")!;
          const expiry = setTimeout(() => stream.abort(), Math.max(1000, token.expires_at * 1000 - Date.now() - 30_000));
          const stream = new AbortController();
          const abort = () => stream.abort();
          signal.addEventListener("abort", abort, { once: true });
          try {
            const response = await fetch(`${this.origin}/v1/events`, { headers, credentials: "omit", signal: stream.signal, redirect: "error" })
              .catch(() => { throw new AccountsError("network"); });
            if (response.status === 401) { this.tokens.delete("accounts"); throw new Error("Token expired"); }
            if (!response.ok || !response.headers.get("content-type")?.toLowerCase().startsWith("text/event-stream") || !response.body) throw new AccountsError("unavailable");
            await this.resync();
            this.channel?.postMessage({ type: "resync" });
            wait = 1000;
            for await (const event of readEvents(response.body, stream.signal)) {
              if (event.id !== undefined) cursor = event.id;
              this.dispatch(event, true);
            }
          } finally { clearTimeout(expiry); signal.removeEventListener("abort", abort); stream.abort(); }
        } catch (error) { if (!signal.aborted) this.update({ status: "unavailable", error: accountErrorMessage(error) }); }
        await delay(wait, signal); wait = Math.min(wait * 2, 30_000);
      }
    };
    if (navigator.locks) void navigator.locks.request(`accounts-events:${this.origin}`, { signal }, lead).catch(() => {});
    else void lead();
  }
  private dispatch(event: ServerEvent, broadcast: boolean) {
    if (!event || typeof event.type !== "string") return;
    if (broadcast) this.channel?.postMessage({ type: "event", event });
    this.eventListeners.forEach(fn => fn(event));
    const kind = event.type.toLowerCase().replaceAll("_", "");
    if (["yourturn", "timerunningout", "matchfound", "matchproposed", "snapshot"].includes(kind)) void this.resync().catch(() => {});
    if (["revoked", "sessionchanged", "profilechanged"].includes(kind)) { this.invalidateTokens(); void this.getToken("accounts", true).then(() => this.resync()).catch(() => {}); }
  }
  destroy(): void {
    this.controller?.abort(); this.controller = undefined;
    this.eventsStarted = false;
    for (const timer of this.refreshTimers.values()) clearTimeout(timer);
    this.refreshTimers.clear(); this.channel?.close();
    window.removeEventListener("message", this.onMessage);
    window.removeEventListener("focus", this.onFocus);
    for (const pending of this.pending.values()) { clearTimeout(pending.timer); pending.reject(new Error("Accounts client destroyed")); }
    this.pending.clear(); this.invalidateTokens(); this.frame?.remove(); this.frame = undefined;
    this.popup?.close(); this.popup = null;
    this.update({ status: "idle", account: null, games: [], matchmaking: null });
  }
}

export async function enablePush(client: AccountsClient, vapidPublicKey: string, games: string[] = []): Promise<PushSubscription> {
  if (window.location.origin !== "https://accounts.danteb.com" && window.location.hostname !== "localhost") throw new Error("Enable notifications on the accounts page");
  const registration = await notificationOperation(() => navigator.serviceWorker.register("/sw.js", { scope: "/" }));
  await navigator.serviceWorker.ready;
  const key = Uint8Array.from(atob(vapidPublicKey.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
  const subscription = await notificationOperation(() => registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key }));
  const json = subscription.toJSON();
  try { await client.api("/v1/push/subscriptions", { method: "POST", body: JSON.stringify({ endpoint: json.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth, games }) }); }
  catch (error) { await subscription.unsubscribe(); throw error; }
  return subscription;
}
