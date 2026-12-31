// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { copyLink, hideFromSearch, openShareSheet, replayLink, sharedReplays } from "../src/replay-share.js";

const respond = (response: () => Response | Promise<Response>) => {
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => response());
  vi.stubGlobal("fetch", fetch);
  return fetch;
};
afterEach(() => vi.unstubAllGlobals());

describe("replay links", () => {
  it("sends the game token and makes the link absolute", async () => {
    const fetch = respond(() => Response.json({ url: "/shared/abc" }));
    expect(await replayLink({ game: "skyjo", localRef: "a/b", token: "secret", method: "POST" })).toBe(`${window.location.origin}/skyjo/shared/abc`);
    const [url, init] = fetch.mock.calls[0];
    expect(url).toBe("/skyjo/api/replays/a%2Fb/share");
    expect(init).toMatchObject({ method: "POST", headers: { Authorization: "Bearer secret" } });
  });
  it("tells not sharing from not being able to", async () => {
    respond(() => Response.json({ url: null }));
    expect(await replayLink({ game: "skyjo", localRef: "x", token: "t" })).toBeNull();
    respond(() => new Response("Replay not found", { status: 404 }));
    expect(await replayLink({ game: "skyjo", localRef: "x", token: "t" })).toBeUndefined();
  });
  it("lists a player's links once per game, and tells none from no such feature", async () => {
    const fetch = respond(() => Response.json({ shares: { a: "/shared/abc" } }));
    expect(await sharedReplays({ game: "skyjo", token: "secret" })).toEqual(new Map([["a", `${window.location.origin}/skyjo/shared/abc`]]));
    expect(fetch.mock.calls[0][0]).toBe("/skyjo/api/shares");
    expect(fetch.mock.calls[0][1]).toMatchObject({ headers: { Authorization: "Bearer secret" } });
    respond(() => Response.json({ shares: {} }));
    expect(await sharedReplays({ game: "skyjo", token: "t" })).toEqual(new Map());
    respond(() => new Response("", { status: 404 }));
    expect(await sharedReplays({ game: "skyjo", token: "t" })).toBeUndefined();
    respond(() => new Response("<!doctype html>", { headers: { "Content-Type": "text/html" } }));
    expect(await sharedReplays({ game: "skyjo", token: "t" })).toBeUndefined();
    respond(() => new Response("", { status: 503 }));
    await expect(sharedReplays({ game: "skyjo", token: "t" })).rejects.toMatchObject({ status: 503 });
  });
  it("explains failures in plain words", async () => {
    respond(() => new Response("<h1>Bad gateway</h1>", { status: 502 }));
    await expect(replayLink({ game: "skyjo", localRef: "x", token: "t" })).rejects.toThrow("Sharing did not work.");
    respond(() => new Response("", { status: 429 }));
    await expect(replayLink({ game: "skyjo", localRef: "x", token: "t" })).rejects.toThrow("wait a few minutes");
    respond(() => Promise.reject(new TypeError("Load failed")));
    await expect(replayLink({ game: "skyjo", localRef: "x", token: "t" })).rejects.toThrow("cannot be reached");
  });
  it("selects the link when the clipboard is refused", async () => {
    const field = document.createElement("input");
    field.value = "https://game.test/skyjo/shared/abc";
    document.body.append(field);
    vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.reject(new Error("no")) } });
    expect(await copyLink(field.value, field)).toBe(false);
    expect(document.activeElement).toBe(field);
    expect(field.selectionEnd).toBe(field.value.length);
  });
  it("does not call closing the share sheet a failure", async () => {
    const share = (name: string) => ({ share: () => Promise.reject(Object.assign(new Error(), { name })) });
    vi.stubGlobal("navigator", share("AbortError"));
    expect(await openShareSheet("https://game.test", "Game")).toBe(true);
    vi.stubGlobal("navigator", share("NotAllowedError"));
    expect(await openShareSheet("https://game.test", "Game")).toBe(false);
  });
  it("marks a page only while it is open", () => {
    const undo = hideFromSearch();
    expect(document.querySelector<HTMLMetaElement>("meta[name=robots]")?.content).toContain("noindex");
    expect(document.querySelector<HTMLMetaElement>("meta[name=referrer]")?.content).toBe("no-referrer");
    undo();
    expect(document.querySelector("meta[name=robots], meta[name=referrer]")).toBeNull();
  });
});
