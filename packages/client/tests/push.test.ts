import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
const script = readFileSync(new URL("../../../server/static/sw.js", import.meta.url), "utf8");
function worker() {
  const handlers: Record<string, (event: any) => void> = {};
  const shown: any[] = [], opened: string[] = [];
  runInNewContext(script, {
    URL,
    self: {
      addEventListener(type: string, handler: (event: any) => void) { handlers[type] = handler; },
      registration: { showNotification(title: string, options: unknown) { shown.push({ title, options }); return Promise.resolve(); } }
    },
    clients: { openWindow(url: string) { opened.push(url); return Promise.resolve(); } }
  });
  return { handlers, shown, opened };
}
describe("accounts push worker", () => {
  it("uses only a known game origin, minimal text and a bounded match id", () => {
    const { handlers, shown } = worker();
    handlers.push({ data: { json: () => ({ game: "stratego", match: "a-1", kind: "your_turn", url: "https://evil.test", opponent: "private-name" }) }, waitUntil() {} });
    expect(shown).toHaveLength(1);
    expect(shown[0]).toMatchObject({ title: "Your turn", options: { data: { url: "https://stratego.danteb.com/?match=a-1" } } });
    expect(JSON.stringify(shown)).not.toContain("private-name");
    handlers.push({ data: { json: () => ({ game: "__proto__", match: "a", kind: "your_turn" }) }, waitUntil() {} });
    handlers.push({ data: { json: () => ({ game: "stratego", match: "../evil", kind: "your_turn" }) }, waitUntil() {} });
    handlers.push({ data: { json: () => { throw new Error("malformed"); } }, waitUntil() {} });
    expect(shown).toHaveLength(1);
  });
  it("does not navigate to untrusted origins, credentials or paths", () => {
    const { handlers, opened } = worker();
    for (const url of ["https://evil.test", "https://stratego.danteb.com.evil.test/", "https://stratego.danteb.com/evil", "https://user@stratego.danteb.com/"]) {
      handlers.notificationclick({ notification: { close() {}, data: { url } }, waitUntil() {} });
    }
    expect(opened).toEqual([]);
    handlers.notificationclick({ notification: { close() {}, data: { url: "https://stratego.danteb.com/?match=a" } }, waitUntil() {} });
    expect(opened).toEqual(["https://stratego.danteb.com/?match=a"]);
  });
});
