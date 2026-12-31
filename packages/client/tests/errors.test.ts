import { afterEach, describe, expect, it, vi } from "vitest";
import { AccountsClient } from "../src/index.js";
import { AccountsError, accountErrorMessage, fetchJson, notificationOperation, responseJson } from "../src/errors.js";

afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });
const unavailable = "Accounts is temporarily unavailable — try again in a moment.";
const html = (status = 502) => new Response("<!DOCTYPE html><h1>Bad gateway</h1>", { status, headers: { "Content-Type": "text/html" } });

describe("safe accounts responses", () => {
  it.each([502, 503, 504, 200])("does not parse or expose proxy HTML (%s)", async status => {
    await expect(responseJson(html(status))).rejects.toMatchObject({ message: unavailable });
  });
  it("does not expose malformed JSON or arbitrary API message text", async () => {
    await expect(responseJson(new Response("<secret>", { headers: { "Content-Type": "application/json" } }))).rejects.toMatchObject({ message: unavailable });
    await expect(responseJson(Response.json({ error: "new_code", message: "private diagnostic" }, { status: 422 })))
      .rejects.toMatchObject({ code: "new_code", message: "We could not complete that request (new_code). Please try again." });
  });
  it.each([
    ["invalid_name", "3-20"], ["invalid_flag", "None"], ["name_taken", "already in use"],
    ["name_reserved", "temporarily reserved"], ["rename_cooldown", "30 days"],
    ["legacy_claim_denied", "username or password"], ["unauthorized", "Sign in again"],
  ])("maps API code %s to actionable text", async (code, text) => {
    await expect(responseJson(Response.json({ error: code }, { status: 422 }))).rejects.toThrow(text);
  });
  it("maps network failures without exposing their exception text", async () => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("private connection detail")));
    await expect(fetchJson("/v1/me")).rejects.toThrow("Can't reach accounts — check your connection.");
    expect(accountErrorMessage(new Error("private diagnostic"))).not.toContain("private");
  });
  it("retries a transient GET once but never replays mutations", async () => {
    const fetch = vi.fn().mockResolvedValueOnce(html()).mockResolvedValueOnce(Response.json({ ok: true }));
    vi.stubGlobal("fetch", fetch);
    await expect(fetchJson("/v1/me")).resolves.toEqual({ ok: true });
    expect(fetch).toHaveBeenCalledTimes(2);
    fetch.mockReset().mockResolvedValue(html());
    await expect(fetchJson("/v1/auth/claim/skyjo", { method: "POST" })).rejects.toThrow(unavailable);
    expect(fetch).toHaveBeenCalledTimes(1);
  });
  it("uses safe handling for the game client's API and preserves auth refresh", async () => {
    const client = new AccountsClient({ game: "skyjo" });
    const token = vi.spyOn(client, "getToken").mockResolvedValue("test-token");
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json({ error: "unauthorized" }, { status: 401 }))
      .mockResolvedValueOnce(html())
      .mockResolvedValueOnce(html());
    vi.stubGlobal("fetch", fetch);
    await expect(client.api("/v1/me/games")).rejects.toThrow(unavailable);
    expect(token).toHaveBeenLastCalledWith("accounts", true);
    expect(fetch).toHaveBeenCalledTimes(3);
  });
});

describe("notification and passkey failures", () => {
  it("retries transient service worker registration once and never exposes DOM text", async () => {
    const register = vi.fn().mockRejectedValue(new TypeError("Failed to register ServiceWorker: bad HTTP response 502"));
    await expect(notificationOperation(register)).rejects.toThrow(unavailable);
    expect(register).toHaveBeenCalledTimes(2);
  });
  it("recovers from a transient registration failure", async () => {
    const register = vi.fn().mockRejectedValueOnce(new TypeError("502")).mockResolvedValueOnce("registration");
    await expect(notificationOperation(register)).resolves.toBe("registration");
  });
  it("explains denied notification permission without retrying", async () => {
    const subscribe = vi.fn().mockRejectedValue(new DOMException("private permission details", "NotAllowedError"));
    await expect(notificationOperation(subscribe)).rejects.toThrow("Allow notifications for this site in your browser settings");
    expect(subscribe).toHaveBeenCalledTimes(1);
  });
  it.each([
    ["NotAllowedError", "canceled"], ["AbortError", "canceled"],
    ["InvalidStateError", "already registered"], ["NotSupportedError", "another device"],
    ["SecurityError", "secure accounts page"],
  ])("makes %s readable without raw exception text", (name, expected) => {
    expect(accountErrorMessage(new DOMException("private diagnostic", name))).toContain(expected);
  });
  it("rejects unsafe unknown error codes rather than rendering supplied exception text", () => {
    expect(new AccountsError("<!DOCTYPE secret>").message).toContain("(unknown_error)");
  });
  it("preserves the previous public cancellation code as an alias", () => {
    const legacy = new AccountsError("passkey_cancelled");
    expect(legacy.message).toBe(new AccountsError("passkey_canceled").message);
    expect(legacy.code).toBe("passkey_cancelled");
  });
});
