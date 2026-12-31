import { accounts, asGuest, backend, claims, expect, hasSession, install, metrics, openGame, site, state, test, token } from "./site.js";
test.beforeEach(({ context }) => install(context));
test.afterEach(({ context }) => context.unrouteAll({ behavior: "ignoreErrors" }));

test("opening a game signed out creates nothing and never prompts", async ({ page, context }) => {
  await openGame(page, "skyjo");
  expect(await state(page)).toMatchObject({ status: "ready", account: null, games: [] });
  for (const scope of ["game", "accounts"]) expect(await token(page, scope)).toEqual({ code: "signed_out" });
  expect(await page.evaluate(() => (window as any).client.api("/v1/friends").catch((error: any) => error.code))).toBe("signed_out");
  expect(context.pages()).toHaveLength(1);
  expect(await hasSession(context)).toBe(false);
  expect((await metrics()).guest).toBe(0);
});
test("the header offers sign-in first, comes back to the same page, and makes a guest only when asked", async ({ page, context }) => {
  await openGame(page, "skyjo", {}, "rooms/ABC?watch=1#seat");
  const header = page.locator("accounts-header");
  const choices = header.locator("a:visible, button:visible");
  await expect(choices).toHaveText(["Sign in", "Continue as guest"]);
  const login = new URL((await choices.first().getAttribute("href"))!);
  expect(login.origin + login.pathname).toBe(`${accounts}/login`);
  expect(Object.fromEntries(login.searchParams)).toEqual({ op: "login", return_to: "/skyjo/rooms/ABC?watch=1" });
  await header.getByRole("button", { name: "Continue as guest" }).click();
  await expect(header).toContainText("Guest account");
  await expect(header.getByRole("link", { name: "Save account" })).toBeVisible();
  await expect(header.getByRole("button", { name: "Continue as guest" })).toBeHidden();
  expect((await metrics()).guest).toBe(1);
  await header.getByRole("button", { name: "Sign out" }).click();
  await expect(header).toContainText("Not signed in");
  expect(await hasSession(context)).toBe(false);
  await page.reload();
  await openGame(page, "skyjo");
  expect((await state(page)).account).toBeNull();
  expect((await metrics()).guest).toBe(1);
});
test("each game gets tokens for itself and accounts, kept in memory", async ({ page, context }) => {
  await asGuest(context);
  for (const game of ["skyjo", "pandemic"]) {
    await openGame(page, game, { events: false });
    expect(claims((await token(page, "game")).token).aud).toBe(game);
    expect(claims((await token(page, "accounts")).token).aud).toBe("accounts");
    expect((await state(page)).games[0]).toMatchObject({ match: "active-1", your_turn: true });
  }
  expect(await page.evaluate(() => [Object.keys(localStorage), Object.keys(sessionStorage)])).toEqual([[], []]);
});
test("session requests from two games take turns, and two taps make one guest", async ({ context }) => {
  const pages = [await context.newPage(), await context.newPage()];
  await Promise.all([openGame(pages[0], "skyjo", { events: false }), openGame(pages[1], "rage", { events: false })]);
  await Promise.all(pages.map(page => page.evaluate(() => (window as any).client.continueAsGuest())));
  await Promise.all(pages.map(page => page.evaluate(() => Promise.all([(window as any).client.getToken("game", true), (window as any).client.getToken("accounts", true)]))));
  for (const page of pages) await expect.poll(async () => (await state(page)).account?.id).toBe("guest-1");
  expect(await metrics()).toMatchObject({ guest: 1, maxActive: 1 });
});
test("signing in or out in one tab updates the others", async ({ context }) => {
  const a = await context.newPage(), b = await context.newPage();
  await openGame(a, "skyjo"); await openGame(b, "rage");
  await a.evaluate(() => (window as any).client.continueAsGuest());
  await expect.poll(async () => (await state(b)).account?.id).toBe("guest-1");
  await b.evaluate(() => (window as any).client.logout());
  await expect.poll(async () => (await state(a)).account).toBeNull();
  // A sign-in through another service page changes the cookie without telling anyone.
  await asGuest(context);
  await a.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect.poll(async () => (await state(a)).account?.id).toBe("guest-1");
  await a.evaluate(() => (window as any).client.logout());
  await asGuest(context);
  await a.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await expect.poll(async () => (await state(a)).account?.id).toBe("guest-1");
});
test("a token requested while the session changes is for the new session", async ({ page, context }) => {
  await asGuest(context);
  await openGame(page, "skyjo", { events: false });
  const result = await page.evaluate(async () => {
    const client = (window as any).client;
    const waiting = client.getToken("game", true).then(() => "token", (error: any) => error.code);
    await client.logout();
    return waiting;
  });
  expect(result).toBe("signed_out");
});
test("a stale refresh is retried once", async ({ page, context }) => {
  await asGuest(context);
  await fetch(`${backend}/reset?stale=1`);
  await openGame(page, "skyjo", { events: false });
  expect((await state(page)).account.id).toBe("guest-1");
  expect(await metrics()).toMatchObject({ guest: 0, calls: 2 });
});
test("an outage is reported and can be retried", async ({ page, context }) => {
  await asGuest(context);
  let down = true;
  await page.route(`${accounts}/v1/session/ensure`, route => down ? route.fulfill({ status: 503, json: { error: "unavailable" } }) : route.fallback());
  await openGame(page, "skyjo", { events: false });
  expect((await state(page)).status).toBe("unavailable");
  const header = page.locator("accounts-header");
  await expect(header.getByRole("button", { name: "Continue as guest" })).toBeHidden();
  down = false;
  await header.getByRole("button", { name: "Try again" }).click();
  await expect(header).toContainText("Guest-test");
});
test("event clients reconnect after EOF and restart outages with their last cursor", async ({ page, context }) => {
  await asGuest(context);
  const cursors: (string | undefined)[] = [];
  await page.route(`${accounts}/v1/events`, route => {
    cursors.push(route.request().headers()["last-event-id"]);
    return cursors.length === 2
      ? route.fulfill({ status: 503, contentType: "text/html", body: "<!DOCTYPE html>Restarting" })
      : route.fulfill({ contentType: "text/event-stream", body: `id: ${cursors.length === 1 ? 41 : 42}\nevent: test\ndata: {}\n\n` });
  });
  await openGame(page, "skyjo");
  await expect.poll(() => cursors.length, { timeout: 10_000 }).toBeGreaterThanOrEqual(3);
  expect(cursors.slice(0, 3)).toEqual([undefined, "41", "41"]);
  await expect.poll(async () => (await state(page)).status).toBe("ready");
  await page.evaluate(() => (window as any).client.destroy());
});
test("one event stream serves every open game, and waits for a sign-in", async ({ context }) => {
  // Keep the leader's request open.
  const streams: import("@playwright/test").Route[] = [];
  await context.route(`${accounts}/v1/events`, route => { streams.push(route); });
  const pages = [await context.newPage(), await context.newPage()];
  await openGame(pages[0], "skyjo"); await openGame(pages[1], "rage");
  await pages[0].waitForTimeout(300);
  expect(streams).toHaveLength(0);
  await pages[1].evaluate(() => (window as any).client.continueAsGuest());
  await expect.poll(() => streams.length).toBe(1);
  await pages[0].waitForTimeout(300);
  expect(streams).toHaveLength(1);
  await streams[0].abort();
  await Promise.all(pages.map(page => page.evaluate(() => (window as any).client.destroy())));
});
test("a page that hides its address from referrers still has a session", async ({ page, context }) => {
  await asGuest(context);
  await page.route(`${site}/skyjo/shared/abc`, route => route.fulfill({ contentType: "text/html", headers: { "Referrer-Policy": "no-referrer" }, body: "<!doctype html><body></body>" }));
  await openGame(page, "skyjo", { events: false }, "shared/abc");
  expect((await state(page)).account?.id).toBe("guest-1");
});
test("ending a real event stream leaves no unhandled error", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  // The mock itself, because an intercepted response cannot stay open.
  await page.goto(`${backend}/skyjo/`);
  const first = await page.evaluate(async () => {
    const { readEvents } = await import(`${location.origin}/accounts/dist/sse.js`);
    window.addEventListener("unhandledrejection", event => { (window as any).unhandled = String(event.reason); });
    const abort = new AbortController();
    const response = await fetch("/accounts/v1/events", { headers: { Authorization: "Bearer test" }, signal: abort.signal });
    const events = readEvents(response.body, abort.signal);
    const first = await events.next();
    const waiting = events.next().catch(() => {});
    await new Promise(resolve => setTimeout(resolve, 50));
    abort.abort();
    await waiting;
    await new Promise(resolve => setTimeout(resolve, 200));
    return { type: first.value.type, unhandled: (window as any).unhandled };
  });
  expect(first).toEqual({ type: "your_turn" });
  expect(errors).toEqual([]);
});
test("sign-in links follow client-side navigation, also when opened in a new tab", async ({ page, context, browserName }) => {
  await openGame(page, "skyjo", { events: false });
  const link = page.locator("accounts-header").getByRole("link", { name: "Sign in" });
  await page.evaluate(() => history.pushState(null, "", "/skyjo/rooms/NEW"));
  const opened = context.waitForEvent("page");
  await link.click({ modifiers: ["ControlOrMeta"] });
  const tab = await opened;
  // Playwright does not reliably report where a new WebKit tab goes, so there only the link is checked.
  if (browserName !== "webkit") await tab.waitForURL(/return_to/);
  const address = browserName === "webkit" ? await link.evaluate((node: HTMLAnchorElement) => node.href) : tab.url();
  expect(new URL(address).searchParams.get("return_to")).toBe("/skyjo/rooms/NEW");
});
test("sign-in links follow client-side navigation from the keyboard", async ({ page }) => {
  await openGame(page, "skyjo", { events: false });
  const link = page.locator("accounts-header").getByRole("link", { name: "Sign in" });
  await page.evaluate(() => history.pushState(null, "", "/skyjo/rooms/KEYS"));
  await link.focus();
  expect(await link.evaluate((node: HTMLAnchorElement) => new URL(node.href).searchParams.get("return_to"))).toBe("/skyjo/rooms/KEYS");
  await page.evaluate(() => history.pushState(null, "", "/skyjo/rooms/LAST"));
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(`${accounts}/login?op=login&return_to=${encodeURIComponent("/skyjo/rooms/LAST")}`);
});
test("the alerts worker learns which room a game page is showing now", async ({ context }) => {
  // The mock itself, because a worker's own requests are not intercepted.
  const game = await context.newPage(), portal = await context.newPage();
  await game.goto(`${backend}/skyjo/rooms/OLD`);
  await game.evaluate(async () => {
    const { AccountsClient } = await import(`${location.origin}/accounts/dist/index.js`);
    await new AccountsClient({ game: "skyjo", events: false }).start();
    history.pushState(null, "", "/skyjo/rooms/NEW");
  });
  await portal.goto(`${backend}/stratego/`);
  const paths = await portal.evaluate(async () => {
    const registration = await navigator.serviceWorker.register("/test-sw.js");
    await navigator.serviceWorker.ready;
    const { port1, port2 } = new MessageChannel();
    const answer = new Promise<unknown[]>(resolve => { port1.onmessage = event => resolve(event.data); });
    registration.active!.postMessage("where", [port2]);
    return answer;
  });
  expect(paths).toHaveLength(2);
  expect(paths).toContain("/skyjo/rooms/NEW");
});
