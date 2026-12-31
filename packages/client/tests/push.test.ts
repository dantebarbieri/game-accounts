import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
const script = readFileSync(new URL("../../../server/static/sw.js", import.meta.url), "utf8");
function worker(open: any[] = []) {
  const handlers: Record<string, (event: any) => void> = {};
  const shown: any[] = [], opened: string[] = [];
  runInNewContext(script, {
    URL, location: { origin: "https://games.danteb.com" },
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
    expect(shown[0]).toMatchObject({ title: "Your turn", options: { data: { url: "/stratego/?match=a-1" } } });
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
  it("does not navigate to untrusted origins, credentials or paths", () => {
    const { handlers, opened } = worker();
    for (const url of ["https://evil.test/stratego/", "//evil.test/stratego/", "https://games.danteb.com.evil.test/stratego/", "/stratego/evil", "/stratego", "/unknown/", "/accounts/settings", "/", "https://user@games.danteb.com/stratego/", 5]) {
      handlers.notificationclick({ notification: { close() {}, data: { url } }, waitUntil() {} });
    }
    expect(opened).toEqual([]);
    handlers.notificationclick({ notification: { close() {}, data: { url: "/stratego/?match=a" } }, waitUntil() {} });
    expect(opened).toEqual(["https://games.danteb.com/stratego/?match=a"]);
  });
});
