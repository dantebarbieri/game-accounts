import { isTokenResponse, type Account, type Scope, type TokenResponse } from "./protocol.js";
import { readEvents, type ServerEvent } from "./sse.js";
import { AccountsError, accountErrorMessage, fetchJson, notificationOperation } from "./errors.js";
export { AccountsError, accountErrorMessage };
export { readEvents };
export { formatAccountSymbol } from "./symbol.js";
export { registerAccountHeader } from "./header.js";
export type { AccountHeaderElement } from "./header.js";
export type { Account, Scope, TokenResponse, ServerEvent };
import { historyQuery, type ActivityItem, type HistoryDetail, type HistoryFilter, type HistoryFilters, type HistoryItem, type Page } from "./history.js";
export { historyQuery };
export type * from "./history.js";
import type { ManualClaimCheck, ManualClaimLink, ManualClaimResult, ManualGame, ManualSaveResult, ManualSheet } from "./manual.js";
export type * from "./manual.js";

export interface ActiveGame {
  match: string; game: string; url: string; your_turn: boolean;
  deadline?: string | null; opponents?: Account[]; time_control?: unknown;
}
type BackendGame = ActiveGame & { local_ref?: string };
export interface AccountState {
  /** `ready` with no account means signed out. */
  status: "idle" | "connecting" | "ready" | "unavailable";
  account: Account | null;
  games: ActiveGame[];
  matchmaking: unknown;
  error?: string;
}
export interface AccountsOptions {
  /** The game's registry id, such as `skyjo`. It is also the game's path on the site. */
  game: string;
  timeoutMs?: number;
  events?: boolean;
}
/** Everything the accounts service serves is under this path. */
const BASE = "/accounts";
const isSignedOut = (error: unknown) => error instanceof AccountsError && error.code === "signed_out";
/** Spread out, so that pages that failed together do not all retry together. */
const spread = (ms: number) => ms * (0.75 + Math.random() / 2);
const RETRY_FIRST = 2000, RETRY_LONGEST = 60_000;
const delay = (ms: number, signal: AbortSignal) => new Promise<void>(resolve => {
  if (signal.aborted) return resolve();
  const timer = setTimeout(finish, ms);
  function finish() { clearTimeout(timer); signal.removeEventListener("abort", finish); resolve(); }
  signal.addEventListener("abort", finish, { once: true });
});

export class AccountsClient {
  readonly game: string;
  private options: AccountsOptions;
  private tokens = new Map<Scope, TokenResponse>();
  private listeners = new Set<() => void>();
  private eventListeners = new Set<(event: ServerEvent) => void>();
  private controller?: AbortController;
  private stream?: AbortController;
  private channel?: BroadcastChannel;
  private sessionChannel?: BroadcastChannel;
  private refreshTimers = new Map<Scope, ReturnType<typeof setTimeout>>();
  private inFlight = new Map<Scope, Promise<string>>();
  private generation = 0;
  private attempt?: Promise<void>;
  private retryTimer?: ReturnType<typeof setTimeout>;
  private retryWait = RETRY_FIRST;
  private snapshot: AccountState = { status: "idle", account: null, games: [], matchmaking: null };
  constructor(options: AccountsOptions) {
    if (!options?.game) throw new Error("AccountsClient needs the game's id");
    this.options = options;
    this.game = options.game;
  }
  /** Accounts and every game share one address. */
  get origin(): string { return window.location.origin; }
  getState = (): AccountState => this.snapshot;
  subscribe = (listener: () => void): (() => void) => { this.listeners.add(listener); return () => this.listeners.delete(listener); };
  onEvent(listener: (event: ServerEvent) => void): () => void { this.eventListeners.add(listener); return () => this.eventListeners.delete(listener); }
  private update(patch: Partial<AccountState>) { this.snapshot = { ...this.snapshot, ...patch }; this.listeners.forEach(fn => fn()); }
  private invalidateTokens() {
    this.generation++;
    this.tokens.clear();
    this.inFlight.clear();
  }
  private stopRetrying() {
    clearTimeout(this.retryTimer);
    this.retryTimer = undefined;
    this.retryWait = RETRY_FIRST;
  }
  /** However many requests fail, at most one retry is waiting. */
  private retryLater() {
    if (this.retryTimer !== undefined) return;
    const timer = this.retryTimer = setTimeout(async () => {
      await this.connect(true);
      if (timer !== this.retryTimer) return;
      this.retryTimer = undefined;
      if (this.snapshot.status === "unavailable") this.retryLater();
    }, spread(this.retryWait));
    this.retryWait = Math.min(this.retryWait * 2, RETRY_LONGEST);
  }
  private fail = (error: unknown, retry = true) => {
    if (!this.controller) return;
    // Both are handled where the account changed, and neither is an outage.
    if (error instanceof AccountsError && ["signed_out", "session_changed"].includes(error.code)) return;
    this.update({ status: "unavailable", error: accountErrorMessage(error) });
    if (retry) this.retryLater();
  };
  private async connect(force = false) {
    const controller = this.controller;
    try {
      await this.getToken("accounts", force);
      await this.resync();
    } catch (error) { if (controller === this.controller) this.fail(error); }
  }
  private reconnect = () => {
    if (!this.controller) return;
    this.invalidateTokens();
    void this.connect(true);
  };
  /** Someone may have signed in with another tab's sign-in page. */
  private onFocus = () => { void this.connect(true); };
  /** The back button can restore a page from before a sign-in. */
  private onPageShow = (event: PageTransitionEvent) => { if (event.persisted) this.reconnect(); };
  /** A worker only knows the address a page was loaded with, so the alerts worker asks for the current one. */
  private onWorkerMessage = (event: MessageEvent) => {
    if (event.data?.type === "accounts:where") event.ports[0]?.postMessage(window.location.pathname);
  };
  /** Finds out who is signed in. It never creates an account. Call it again to retry after `unavailable`. */
  start(): Promise<void> {
    if (this.attempt) return this.attempt;
    if (this.controller && this.snapshot.status !== "unavailable") return Promise.resolve();
    const attempt = this.attempt = (this.controller ? this.connect(true) : this.begin())
      .finally(() => { if (this.attempt === attempt) this.attempt = undefined; });
    this.update({ status: "connecting", error: undefined });
    return attempt;
  }
  private async begin() {
    const controller = this.controller = new AbortController();
    window.addEventListener("focus", this.onFocus);
    window.addEventListener("pageshow", this.onPageShow);
    navigator.serviceWorker?.addEventListener("message", this.onWorkerMessage);
    if (typeof BroadcastChannel !== "undefined") {
      this.sessionChannel = new BroadcastChannel("accounts-session-invalidated");
      this.sessionChannel.addEventListener("message", this.reconnect);
    }
    await this.connect();
    if (!controller.signal.aborted && this.options.events !== false) this.startEvents(controller.signal);
  }
  /** Rejects with code `signed_out` when nobody is signed in. It never prompts or creates an account. */
  async getToken(scope: Scope = "game", force = false): Promise<string> {
    const cached = this.tokens.get(scope);
    if (!force && cached && cached.expires_at * 1000 > Date.now() + 120_000) return cached.access_token;
    const existing = this.inFlight.get(scope);
    if (existing) return existing;
    const generation = this.generation;
    const request = this.session("ensure", scope).then(result => {
      if (generation !== this.generation) {
        if (this.controller) return this.getToken(scope);
        throw new AccountsError("session_changed");
      }
      if (!result) { this.setSignedOut(); throw new AccountsError("signed_out"); }
      this.acceptToken(scope, result);
      return result.access_token;
    }).finally(() => { if (this.inFlight.get(scope) === request) this.inFlight.delete(scope); });
    this.inFlight.set(scope, request);
    return request;
  }
  /** Every tab and game shares one session cookie, so only one request may change it at a time. */
  private async session(action: "ensure" | "guest" | "logout", scope: Scope): Promise<TokenResponse | null> {
    if (!navigator.locks) throw new AccountsError("locks_required");
    return navigator.locks.request("acct-session", async () => {
      for (let attempt = 0; ; attempt++) {
        try {
          const result = await fetchJson<unknown>(`${BASE}/v1/session/${action}`, {
            method: "POST", credentials: "same-origin", redirect: "error", signal: AbortSignal.timeout(this.options.timeoutMs ?? 20_000),
            headers: { "Content-Type": "application/json" }, body: JSON.stringify({ game: this.game, scope })
          });
          if (isTokenResponse(result)) return result;
          if (result && typeof result === "object" && "account" in result && result.account === null) return null;
          throw new AccountsError("invalid_session");
        } catch (error) {
          if (error instanceof AccountsError && error.status === 409 && attempt === 0) continue;
          throw error;
        }
      }
    });
  }
  private clearTimers() {
    for (const timer of this.refreshTimers.values()) clearTimeout(timer);
    this.refreshTimers.clear();
  }
  private setSignedOut() {
    this.invalidateTokens();
    this.clearTimers();
    this.stream?.abort();
    this.stopRetrying();
    this.update({ status: "ready", account: null, games: [], matchmaking: null, error: undefined });
  }
  private acceptToken(scope: Scope, result: TokenResponse) {
    const previous = this.snapshot.account;
    if (previous && JSON.stringify(previous) !== JSON.stringify(result.account)) this.invalidateTokens();
    this.tokens.set(scope, result);
    const switched = previous && previous.id !== result.account.id;
    if (switched) this.stream?.abort();
    // An outage is over only once the games load too; see `resync`.
    const working = this.snapshot.status === "unavailable" ? {} : { status: "ready" as const, error: undefined };
    this.update({ account: result.account, ...working, ...(switched ? { games: [], matchmaking: null } : {}) });
    clearTimeout(this.refreshTimers.get(scope));
    this.refreshTimers.set(scope, setTimeout(() => { void this.getToken(scope, true).catch(this.fail); }, Math.max(1000, result.expires_at * 1000 - Date.now() - 120_000)));
  }
  /** Creates a guest account. Call it only from a button that says so. A live session is kept instead. */
  async continueAsGuest(): Promise<void> {
    this.invalidateTokens();
    const result = await this.session("guest", "accounts");
    if (!result) throw new AccountsError("invalid_session");
    this.acceptToken("accounts", result);
    this.sessionChannel?.postMessage({ type: "clear" });
    // The guest exists now, so a failure from here on is an outage, not a failed request.
    await this.resync().catch(this.fail);
  }
  /** Comes back to the current page afterward. */
  loginUrl(op: "login" | "signup" | "upgrade" = "login"): string {
    const url = new URL(`${BASE}/login`, this.origin);
    const here = window.location.pathname + window.location.search;
    url.searchParams.set("op", op);
    url.searchParams.set("return_to", here.startsWith(`/${this.game}/`) && here.length <= 2048 ? here : `/${this.game}/`);
    return url.href;
  }
  settingsUrl(): string { return `${this.origin}${BASE}/settings`; }
  /** Leaves the visitor signed out. */
  async logout(): Promise<void> {
    this.invalidateTokens();
    await this.session("logout", "accounts");
    this.setSignedOut();
    this.sessionChannel?.postMessage({ type: "clear" });
  }
  async api<T>(path: string, init: RequestInit = {}): Promise<T> {
    if (!path.startsWith("/v1/") || path.startsWith("/v1/session/") || path.startsWith("/v1/auth/")) throw new Error("Use accounts pages for cookie APIs");
    for (let attempt = 0; attempt < 2; attempt++) {
      const headers = new Headers(init.headers);
      headers.set("Authorization", `Bearer ${await this.getToken("accounts", attempt > 0)}`);
      if (init.body) headers.set("Content-Type", "application/json");
      try {
        return await fetchJson<T>(BASE + path, { ...init, headers, credentials: "omit", redirect: "error" });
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
  /**
   * Saves a finished hand-scored game to the signed-in saved account, or updates it:
   * the sheet's `id` identifies it. `recorderSeat` is the recorder's own seat, if they played.
   * Guests get `full_account_required` (403). See docs/manual-games.md.
   */
  saveManualGame(sheet: ManualSheet, options: { recorderSeat?: string | null } = {}): Promise<ManualSaveResult> {
    return this.api("/v1/me/manual-games", { method: "POST", body: JSON.stringify({ game: sheet, recorder_seat: options.recorderSeat ?? null }) });
  }
  /** Removes it from every player's history. Resolves `{deleted:false}` when it was not saved. */
  deleteManualGame(clientId: string): Promise<{ deleted: boolean }> {
    return this.api(`/v1/me/manual-games/${encodeURIComponent(clientId)}`, { method: "DELETE" });
  }
  getManualGame(clientId: string): Promise<ManualGame> { return this.api(`/v1/me/manual-games/${encodeURIComponent(clientId)}`); }
  /** Games this account recorded, most recently saved first. */
  listManualGames(options: { game?: string; limit?: number; cursor?: string } = {}): Promise<Page<ManualGame>> {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(options)) if (value !== undefined) params.set(key, String(value));
    return this.api(`/v1/me/manual-games?${params}`);
  }
  /** New single-use links, by default for every open seat but the recorder's. Each replaces that seat's earlier link. */
  createClaimLinks(clientId: string, seats?: string[]): Promise<{ links: ManualClaimLink[] }> {
    return this.api(`/v1/me/manual-games/${encodeURIComponent(clientId)}/claim-links`, { method: "POST", body: JSON.stringify(seats ? { seats } : {}) });
  }
  /** Revokes pending links; all of them without `seats`. */
  revokeClaimLinks(clientId: string, seats: string[] = []): Promise<{ revoked: number }> {
    const params = new URLSearchParams();
    seats.forEach(seat => params.append("seat", seat));
    return this.api(`/v1/me/manual-games/${encodeURIComponent(clientId)}/claim-links?${params}`, { method: "DELETE" });
  }
  /** The recorder undoes someone's claim. */
  releaseManualSeat(clientId: string, seatId: string): Promise<{ released: boolean }> {
    return this.api(`/v1/me/manual-games/${encodeURIComponent(clientId)}/seats/${encodeURIComponent(seatId)}`, { method: "DELETE" });
  }
  /** What a claim link offers, without using it. */
  checkManualClaim(token: string): Promise<ManualClaimCheck> {
    return this.api("/v1/manual-claims/check", { method: "POST", body: JSON.stringify({ token }) });
  }
  /** `seat` is the one the player picked, for a link to the whole game. */
  claimManualSeat(token: string, seat?: string): Promise<ManualClaimResult> {
    return this.api("/v1/manual-claims/claim", { method: "POST", body: JSON.stringify(seat ? { token, seat } : { token }) });
  }
  /** A player who claimed a seat takes the game out of their own history. */
  leaveManualGame(historyId: string): Promise<{ ok: true }> {
    return this.api(`/v1/me/history/${encodeURIComponent(historyId)}`, { method: "DELETE" });
  }
  async resync(): Promise<void> {
    const generation = this.generation;
    const [games, matchmaking] = await Promise.all([
      this.api<{ games: BackendGame[] } | BackendGame[]>("/v1/me/games"), this.api<unknown>("/v1/matchmaking/state")
    ]);
    const active = (Array.isArray(games) ? games : games.games).map(game => ({ ...game, match: game.match ?? game.local_ref ?? game.url }));
    if (generation !== this.generation) return;
    this.stopRetrying();
    this.update({ games: active, matchmaking, status: "ready", error: undefined });
  }
  /** Resolves when someone signs in, or on abort. */
  private signedIn(signal: AbortSignal) {
    return new Promise<void>(resolve => {
      const check = () => {
        if (!this.snapshot.account && !signal.aborted) return;
        unsubscribe(); signal.removeEventListener("abort", check); resolve();
      };
      const unsubscribe = this.subscribe(check);
      signal.addEventListener("abort", check);
      check();
    });
  }
  private startEvents(signal: AbortSignal) {
    this.channel = typeof BroadcastChannel === "undefined" ? undefined : new BroadcastChannel("accounts-events");
    this.channel?.addEventListener("message", event => {
      if (event.data?.type === "event") this.dispatch(event.data.event, false);
      if (event.data?.type === "resync") void this.resync().catch(() => {});
    });
    const lead = async () => {
      let cursor = "", wait = 1000, account: string | undefined;
      while (!signal.aborted) {
        const stream = new AbortController();
        try {
          const headers: Record<string, string> = { Authorization: `Bearer ${await this.getToken("accounts")}`, Accept: "text/event-stream" };
          if (account !== this.snapshot.account?.id) cursor = "";
          account = this.snapshot.account?.id;
          if (cursor) headers["Last-Event-ID"] = cursor;
          const token = this.tokens.get("accounts")!;
          const expiry = setTimeout(() => stream.abort(), Math.max(1000, token.expires_at * 1000 - Date.now() - 30_000));
          this.stream = stream;
          const abort = () => stream.abort();
          signal.addEventListener("abort", abort, { once: true });
          try {
            const response = await fetch(`${BASE}/v1/events`, { headers, credentials: "omit", signal: stream.signal, redirect: "error" })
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
        } catch (error) {
          if (isSignedOut(error)) { await this.signedIn(signal); wait = 1000; continue; }
          if (!signal.aborted && !stream.signal.aborted) this.fail(error, false); // This loop is the retry.
        }
        await delay(spread(wait), signal); wait = Math.min(wait * 2, 30_000);
      }
    };
    if (navigator.locks) void navigator.locks.request("accounts-events", { signal }, lead).catch(() => {});
    else void lead();
  }
  private dispatch(event: ServerEvent, broadcast: boolean) {
    if (!event || typeof event.type !== "string") return;
    if (broadcast) this.channel?.postMessage({ type: "event", event });
    this.eventListeners.forEach(fn => fn(event));
    const kind = event.type.toLowerCase().replaceAll("_", "");
    if (["yourturn", "timerunningout", "matchfound", "matchproposed", "snapshot"].includes(kind)) void this.resync().catch(() => {});
    if (["revoked", "sessionchanged", "profilechanged"].includes(kind)) this.reconnect();
  }
  destroy(): void {
    this.controller?.abort(); this.controller = undefined;
    this.attempt = undefined;
    this.stopRetrying();
    this.clearTimers();
    this.channel?.close(); this.sessionChannel?.close();
    window.removeEventListener("focus", this.onFocus);
    window.removeEventListener("pageshow", this.onPageShow);
    navigator.serviceWorker?.removeEventListener("message", this.onWorkerMessage);
    this.invalidateTokens();
    this.update({ status: "idle", account: null, games: [], matchmaking: null });
  }
}

export async function enablePush(client: AccountsClient, vapidPublicKey: string, games: string[] = []): Promise<PushSubscription> {
  if (window.location.pathname !== "/" && !window.location.pathname.startsWith(`${BASE}/`)) throw new Error("Enable notifications on the accounts page");
  const registration = await notificationOperation(() => navigator.serviceWorker.register("/sw.js", { scope: "/" }));
  await navigator.serviceWorker.ready;
  const key = Uint8Array.from(atob(vapidPublicKey.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
  const subscription = await notificationOperation(() => registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key }));
  const json = subscription.toJSON();
  try { await client.api("/v1/push/subscriptions", { method: "POST", body: JSON.stringify({ endpoint: json.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth, games }) }); }
  catch (error) { await subscription.unsubscribe(); throw error; }
  return subscription;
}
