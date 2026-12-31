import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
const script = readFileSync(new URL("../../../server/static/sw.js", import.meta.url), "utf8");
function worker(open: any[] = []) {
  const handlers: Record<string, (event: any) => void> = {};
  const shown: any[] = [], opened: string[] = [];
  runInNewContext(script, {
    URL, MessageChannel, setTimeout, location: { origin: "https://games.danteb.com" },
    self: {
      skipWaiting() {},
      addEventListener(type: string, handler: (event: any) => void) { handlers[type] = handler; },
      registration: { showNotification(title: string, options: unknown) { shown.push({ title, options }); return Promise.resolve(); } }
    },
    clients: { matchAll: () => Promise.resolve(open), openWindow(url: string) { opened.push(url); return Promise.resolve(); } }
  });
  return { handlers, shown, opened };
}
describe("accounts push worker", () => {
  it("uses only a known game origin, minimal text and a bounded match id", () => {
    const { handlers, shown } = worker();
    handlers.push({ data: { json: () => ({ game: "stratego", match: "a-1", kind: "your_turn", url: "https://evil.test", opponent: "private-name" }) }, waitUntil() {} });
    expect(shown).toHaveLength(1);
    expect(shown[0]).toMatchObject({ title: "Your turn", options: { data: { game: "stratego" } } });
    expect(JSON.stringify(shown)).not.toContain("private-name");
    handlers.push({ data: { json: () => ({ game: "__proto__", match: "a", kind: "your_turn" }) }, waitUntil() {} });
    handlers.push({ data: { json: () => ({ game: "stratego", match: "../evil", kind: "your_turn" }) }, waitUntil() {} });
    handlers.push({ data: { json: () => { throw new Error("malformed"); } }, waitUntil() {} });
    expect(shown).toHaveLength(1);
  });
  it("says who sent an invite and opens the games page", async () => {
    const { handlers, shown, opened } = worker();
    const push = (extra: object) => handlers.push({ data: { json: () => ({ game: "sorry", match: "i-1", kind: "invite", from: "Dante", ...extra }) }, waitUntil() {} });
    push({});
    expect(shown).toMatchObject([{ title: "Dante invited you to Sorry!", options: { body: "Tap to join.", data: { invite: true } } }]);
    push({ from: "Win a prize at evil.test" }); push({ from: undefined });
    expect(shown).toHaveLength(1);
    let done: Promise<unknown> = Promise.resolve();
    const click = (target: typeof handlers) => { target.notificationclick({ notification: { close() {}, data: shown[0].options.data }, waitUntil(value: Promise<unknown>) { done = value; } }); return done; };
    await click(handlers);
    expect(opened).toEqual(["/"]);
    let focused = 0;
    const second = worker([{ url: "https://games.danteb.com/accounts/settings" }, { url: "https://games.danteb.com/", focus() { focused++; } }]);
    await click(second.handlers);
    expect([focused, second.opened.length]).toEqual([1, 0]);
  });
  const turn = (target: ReturnType<typeof worker>, extra: object) =>
    target.handlers.push({ data: { json: () => ({ game: "stratego", match: "a-1", kind: "your_turn", ...extra }) }, waitUntil() {} });
  const click = async (target: ReturnType<typeof worker>, data: unknown) => {
    let done: Promise<unknown> = Promise.resolve();
    target.handlers.notificationclick({ notification: { close() {}, data }, waitUntil(value: Promise<unknown>) { done = value; } });
    await done;
  };
  /** A page created at `url` whose client says it now shows `showing`; without one it never answers. */
  const page = (url: string, showing?: string) => {
    const value = { focused: 0, url: `https://games.danteb.com${url}`, async focus() { value.focused++; },
      postMessage(message: any, ports: MessagePort[]) { if (showing && message.type === "accounts:where") ports[0].postMessage(showing); } };
    return value;
  };
  it("opens the game that is waiting", async () => {
    const target = worker();
    turn(target, { room: "AB-12cd" });
    await click(target, target.shown[0].options.data);
    expect(target.opened).toEqual(["/stratego/rooms/AB-12cd"]);
  });
  it("opens the games page when an older server sends no room, or the room is not usable", async () => {
    for (const room of [undefined, null, "", 5, ["AB"], "../evil", "a/b", "AB?x", "AB#x", "%2e%2e", "AB CD", "AB\n", "é", "A".repeat(33)]) {
      const target = worker();
      turn(target, { room });
      expect(target.shown, String(room)).toHaveLength(1);
      await click(target, target.shown[0].options.data);
      expect(target.opened, String(room)).toEqual(["/"]);
    }
  });
  it("never leaves a known game's path, whatever a notification holds", async () => {
    for (const data of [undefined, null, {}, { url: "https://evil.test/stratego/" }, { url: "/stratego/?match=a" }, { game: "accounts", room: "admin" },
      { game: "__proto__", room: "AB" }, { game: "/evil.test", room: "AB" }, { game: "stratego", room: "../../accounts/admin" }]) {
      const target = worker();
      await click(target, data);
      expect(target.opened).toEqual(["/"]);
    }
  });
  it("focuses an open page only when it is showing that room now", async () => {
    const data = { game: "stratego", room: "AB" };
    const elsewhere = page("/stratego/rooms/AB", "/stratego/"), other = page("/skyjo/rooms/AB", "/stratego/rooms/AB"), showing = page("/stratego/", "/stratego/rooms/AB");
    const target = worker([elsewhere, other, showing]);
    await click(target, data);
    expect([elsewhere.focused, other.focused, showing.focused, target.opened.length]).toEqual([0, 0, 1, 0]);
    for (const open of [[elsewhere], [page("/stratego/rooms/AB")], [page("/stratego/", "/stratego/rooms/ABC")]]) {
      const target = worker(open);
      await click(target, data);
      expect(target.opened).toEqual(["/stratego/rooms/AB"]);
      expect(open[0].focused).toBe(0);
    }
  });
  it("opens the room if an open page refuses focus", async () => {
    const stuck = page("/stratego/", "/stratego/rooms/AB");
    stuck.focus = () => Promise.reject(new Error("no"));
    const target = worker([stuck]);
    await click(target, { game: "stratego", room: "AB" });
    expect(target.opened).toEqual(["/stratego/rooms/AB"]);
  });
});
