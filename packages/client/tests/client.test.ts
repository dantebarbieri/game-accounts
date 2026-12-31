// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AccountsClient } from "../src/index.js";
import { readEvents } from "../src/sse.js";

const guest = { id: "guest-1", name: "Player", kind: "guest", flag: null };
let signedIn: boolean, down: Set<string>, calls: string[], hold: Promise<void> | undefined, stream: ReadableStream<Uint8Array>;
let client: AccountsClient, workerListener: ((event: any) => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  signedIn = true; down = new Set(); calls = []; hold = undefined;
  stream = new ReadableStream();
  vi.stubGlobal("BroadcastChannel", undefined);
  Object.defineProperty(navigator, "locks", { configurable: true, value: { request: async (_: string, a: any, b?: any) => (b ?? a)() } });
  Object.defineProperty(navigator, "serviceWorker", { configurable: true, value: {
    addEventListener: (_: string, fn: any) => { workerListener = fn; }, removeEventListener: () => { workerListener = undefined; }
  } });
  vi.stubGlobal("fetch", vi.fn(async (url: string) => {
    const path = url.replace("/accounts/v1/", "");
    calls.push(path);
    await hold;
    if (down.has(path)) return Response.json({ error: "unavailable" }, { status: 500 });
    if (path === "session/guest") signedIn = true;
    if (path.startsWith("session/")) return Response.json(signedIn ? { access_token: "t", expires_at: Date.now() / 1000 + 600, account: guest } : { account: null });
    if (path === "events") return new Response(stream, { headers: { "Content-Type": "text/event-stream" } });
    return Response.json(path === "me/games" ? [] : { state: "none" });
  }));
  client = new AccountsClient({ game: "skyjo" });
});
afterEach(() => { client.destroy(); vi.useRealTimers(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });
const settle = () => vi.advanceTimersByTimeAsync(0);
const count = (path: string) => calls.filter(call => call === path).length;

describe("connecting", () => {
  it("waits for the attempt already under way", async () => {
    let release!: () => void;
    hold = new Promise(resolve => { release = resolve; });
    const first = client.start();
    let known: unknown;
    const second = client.start().then(() => { known = client.getState().account; });
    await settle();
    expect(known).toBeUndefined();
    release();
    await Promise.all([first, second]);
    expect(known).toEqual(guest);
    expect(count("session/ensure")).toBe(1);
  });
  it("starts afresh after being destroyed midway", async () => {
    let release!: () => void;
    hold = new Promise(resolve => { release = resolve; });
    const first = client.start();
    client.destroy();
    const second = client.start();
    release();
    await Promise.all([first, second]);
    expect(client.getState()).toMatchObject({ status: "ready", account: guest });
  });
  it("does not call a new guest a failure when only its games cannot load", async () => {
    signedIn = false;
    await client.start();
    down.add("me/games");
    await expect(client.continueAsGuest()).resolves.toBeUndefined();
    expect(client.getState()).toMatchObject({ status: "unavailable", account: guest });
    down.clear();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(client.getState()).toMatchObject({ status: "ready", account: guest });
    expect(count("session/guest")).toBe(1);
  });
  it("still reports a guest that could not be created", async () => {
    signedIn = false;
    await client.start();
    down.add("session/guest");
    await expect(client.continueAsGuest()).rejects.toThrow();
    expect(client.getState()).toMatchObject({ status: "ready", account: null });
  });
  it("keeps a known account when starting finds its games unavailable", async () => {
    down.add("me/games");
    await expect(client.start()).resolves.toBeUndefined();
    expect(client.getState()).toMatchObject({ status: "unavailable", account: guest });
  });
});

describe("recovering from an outage", () => {
  it("recovers by itself after a failed focus check while events stay open", async () => {
    await client.start();
    await settle();
    expect(count("events")).toBe(1);
    down.add("session/ensure");
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(client.getState().status).toBe("unavailable");
    down.clear();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(client.getState()).toMatchObject({ status: "ready", account: guest, error: undefined });
    expect(count("events")).toBe(1);
    const before = calls.length;
    await vi.advanceTimersByTimeAsync(120_000);
    expect(calls.length).toBe(before);
  });
  it("backs off, however often the page is focused, and never flickers", async () => {
    client = new AccountsClient({ game: "skyjo", events: false });
    await client.start();
    down.add("me/games");
    const seen: string[] = [];
    window.dispatchEvent(new Event("focus"));
    await settle();
    client.subscribe(() => seen.push(client.getState().status));
    const before = count("me/games");
    await vi.advanceTimersByTimeAsync(5 * 60_000);
    const tries = count("me/games") - before;
    expect(tries).toBeGreaterThanOrEqual(5);
    expect(tries).toBeLessThanOrEqual(12);
    expect(new Set(seen)).toEqual(new Set(["unavailable"]));
    // Several failures share one retry.
    for (let i = 0; i < 5; i++) { window.dispatchEvent(new Event("focus")); await settle(); }
    const focused = count("me/games");
    await vi.advanceTimersByTimeAsync(60_000);
    expect(count("me/games") - focused).toBeLessThanOrEqual(2);
  });
  it("stops retrying once destroyed or signed out", async () => {
    client = new AccountsClient({ game: "skyjo", events: false });
    await client.start();
    down.add("session/ensure");
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(client.getState().status).toBe("unavailable");
    await client.logout();
    const before = calls.length;
    await vi.advanceTimersByTimeAsync(120_000);
    expect(calls.length).toBe(before);
    window.dispatchEvent(new Event("focus"));
    await settle();
    client.destroy();
    const after = calls.length;
    await vi.advanceTimersByTimeAsync(120_000);
    expect(calls.length).toBe(after);
  });
});

it("tells the alerts worker which page is showing now", async () => {
  await client.start();
  history.pushState(null, "", "/skyjo/rooms/AB12");
  const reply = vi.fn();
  workerListener?.({ data: { type: "something-else" }, ports: [{ postMessage: reply }] });
  workerListener?.({ data: { type: "accounts:where" }, ports: [] });
  expect(reply).not.toHaveBeenCalled();
  workerListener?.({ data: { type: "accounts:where" }, ports: [{ postMessage: reply }] });
  expect(reply).toHaveBeenCalledWith("/skyjo/rooms/AB12");
  client.destroy();
  expect(workerListener).toBeUndefined();
});

it("handles a stream that is already broken when it is canceled", async () => {
  vi.useRealTimers();
  const rejected = vi.fn();
  process.on("unhandledRejection", rejected);
  try {
    let broken!: ReadableStreamDefaultController<Uint8Array>;
    const abort = new AbortController();
    const events = readEvents(new ReadableStream<Uint8Array>({ start(controller) { broken = controller; } }), abort.signal);
    // What fetch does to its body, before our own listener runs.
    abort.signal.addEventListener("abort", () => broken.error(new DOMException("Aborted", "AbortError")));
    const read = events.next().catch((error: Error) => error.name);
    abort.abort();
    expect(await read).toBe("AbortError");
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(rejected).not.toHaveBeenCalled();
  } finally { process.off("unhandledRejection", rejected); }
});

it("saves, links and claims hand-scored games with the account token", async () => {
  const sent: { url: string; method: string; body: unknown; auth: string | null }[] = [];
  const base = (globalThis.fetch as any).getMockImplementation();
  vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit = {}) => {
    if (!url.includes("manual")) return base(url, init);
    sent.push({ url, method: init.method ?? "GET", body: init.body ? JSON.parse(String(init.body)) : null, auth: new Headers(init.headers).get("Authorization") });
    return Response.json({ ok: true });
  }));
  const sheet = { version: 1 as const, kind: "manual" as const, game: "skyjo", id: "c1", startedAt: null, finishedAt: "2026-12-01T00:00:00Z", players: [{ seatId: "s1", name: "Ada" }], rounds: [{ scores: { s1: 3 } }] };
  await client.saveManualGame(sheet, { recorderSeat: "s1" });
  await client.createClaimLinks("c1");
  await client.revokeClaimLinks("c1", ["s2", "s3"]);
  await client.claimManualSeat("secret");
  await client.deleteManualGame("c1");
  expect(sent.map(s => `${s.method} ${s.url}`)).toEqual([
    "POST /accounts/v1/me/manual-games", "POST /accounts/v1/me/manual-games/c1/claim-links",
    "DELETE /accounts/v1/me/manual-games/c1/claim-links?seat=s2&seat=s3", "POST /accounts/v1/manual-claims/claim",
    "DELETE /accounts/v1/me/manual-games/c1"
  ]);
  expect(sent[0].body).toEqual({ game: sheet, recorder_seat: "s1" });
  expect(sent[1].body).toEqual({});
  expect(sent[3].body).toEqual({ token: "secret" });
  expect(sent.every(s => s.auth === "Bearer t")).toBe(true);
});
