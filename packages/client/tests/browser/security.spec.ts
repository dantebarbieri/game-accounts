import { expect, test } from "@playwright/test";
const accounts = "https://accounts.danteb.test";
const backend = "http://localhost:4310";
test("legacy claim clears passwords and gates fresh OAuth attachment on successful proof", async ({ page }) => {
  let attempts = 0;
  await page.route(`${accounts}/v1/auth/claim/skyjo`, async route => {
    const body = route.request().postDataJSON();
    expect(body).toMatchObject({ username: "LegacyAlice", return_to: accounts });
    expect(route.request().headers().origin).toBe(accounts);
    attempts++;
    await route.fulfill({ status: attempts === 1 ? 401 : 200, json: attempts === 1 ? { error: "legacy_claim_denied" } : { ok: true, expires_in: 600 } });
  });
  await page.route(`${accounts}/v1/auth/flows`, async route => {
    expect(route.request().postDataJSON()).toEqual({ op: "claim", provider: "github", return_to: accounts });
    await route.fulfill({ json: { id: "claim-flow", url: `${accounts}/claim-complete` } });
  });
  await page.route(`${accounts}/claim-complete`, route => route.fulfill({ body: "Credential attachment started" }));
  await page.goto(`${accounts}/claim/skyjo`);
  const provider = page.getByRole("button", { name: "Claim with GitHub", exact: true });
  await expect(page.getByRole("heading", { name: "Claim your Skyjo account" })).toBeVisible();
  await expect(provider).toBeDisabled();
  await page.locator('#claim input[name="username"]').fill("LegacyAlice");
  const password = page.locator('#claim input[name="password"]');
  await password.fill("wrong-password");
  await page.getByRole("button", { name: "Verify old password" }).click();
  await expect(page.getByRole("status")).toHaveText("legacy_claim_denied");
  await expect(password).toHaveValue("");
  await expect(provider).toBeDisabled();
  await password.fill("old-password");
  await page.getByRole("button", { name: "Verify old password" }).click();
  await expect(provider).toBeEnabled();
  await expect(password).toHaveValue("");
  await provider.click();
  await expect(page).toHaveURL(`${accounts}/claim-complete`);
});
test.beforeEach(async ({ context, request }) => {
  await request.get(`${backend}/reset`);
  // Keep real HTTPS sibling origins in the browser while serving all I/O from a local mock.
  await context.route("https://*.danteb.test/**", async route => {
    const url = new URL(route.request().url());
    const port = ({ accounts: 4310, pandemic: 4311, skyjo: 4312, evil: 4313 } as Record<string, number>)[url.hostname.split(".")[0]];
    const headers = await route.request().allHeaders();
    // WebKit's intercepted request omits network-added Cookie headers. Use its
    // actual cookie jar for these same-site requests when forwarding the mock.
    if (!headers.cookie) {
      const cookies = await context.cookies(url.href);
      if (cookies.length) headers.cookie = cookies.map(cookie => `${cookie.name}=${cookie.value}`).join("; ");
    }
    const response = await fetch(`http://localhost:${port}${url.pathname}${url.search}`, {
      method: route.request().method(), headers,
      ...(route.request().postData() ? { body: route.request().postData() } : {})
    });
    if (url.pathname === "/v1/events") {
      await route.fulfill({ status: 200, headers: { "Content-Type": "text/event-stream", "Access-Control-Allow-Origin": "*" }, body: "id: 1\nevent: your_turn\ndata: {\"match\":\"test\"}\n\n" });
      await response.body?.cancel();
    } else await route.fulfill({ status: response.status, headers: Object.fromEntries(response.headers), body: Buffer.from(await response.arrayBuffer()) });
  });
});
async function ask(page: import("@playwright/test").Page, id: string, extra: Record<string, unknown> = {}) {
  await page.evaluate(({ id, extra }) => (window as any).ask(id, "game", extra), { id, extra });
  await expect.poll(() => page.evaluate(id => (window as any).messages.find((m: any) => m.data.id === id)?.data.type, id)).toMatch(/token|error/);
  const first = await page.evaluate(id => (window as any).messages.find((m: any) => m.data.id === id)?.data, id);
  if (first.type === "error" && first.error.includes("first-party")) {
    const popupPromise = page.waitForEvent("popup");
    await page.evaluate(() => { (window as any).sessionPopup = window.open("https://accounts.danteb.test/frame?popup=1", `accounts-${Math.random()}`); });
    const popup = await popupPromise;
    await popup.waitForLoadState();
    await page.evaluate(({ id, extra }) => {
      (window as any).messages = (window as any).messages.filter((message: any) => message.data.id !== id);
      (window as any).sessionPopup.postMessage({ protocol: "danteb.accounts.v1", type: "token", id, scope: "game", ...extra }, "https://accounts.danteb.test");
    }, { id, extra });
  }
  await expect.poll(() => page.evaluate(id => (window as any).messages.find((m: any) => m.data.id === id)?.data, id)).toMatchObject({ type: "token" });
  return page.evaluate(id => (window as any).messages.find((m: any) => m.data.id === id).data.result, id);
}
function claims(token: string) { return JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString()); }
test("disallowed embedder receives nothing", async ({ page }) => {
  await page.goto("https://evil.danteb.test");
  await page.evaluate(() => (window as any).ask("bad"));
  await page.waitForTimeout(300);
  expect(await page.evaluate(() => (window as any).messages)).toEqual([]);
});
test("WebKit iframe fails closed before touching the shared refresh cookie", async ({ page, browserName, request }) => {
  await page.goto("https://pandemic.danteb.test");
  await page.evaluate(() => (window as any).ask("guard"));
  await expect.poll(() => page.evaluate(() => (window as any).messages.find((m: any) => m.data.id === "guard")?.data.type)).toBe(browserName === "webkit" ? "error" : "token");
  const metrics = await (await request.get(`${backend}/metrics`)).json();
  expect(metrics.calls).toBe(browserName === "webkit" ? 0 : 1);
});
test("audience comes from validated origin, not hostile message data", async ({ page }) => {
  await page.goto("https://pandemic.danteb.test");
  const result = await ask(page, "aud", { audience: "skyjo", aud: "skyjo", embedder_origin: "https://skyjo.danteb.test", scope: "skyjo" });
  expect(claims(result.access_token).aud).toBe("pandemic");
  expect(result).not.toHaveProperty("refresh_token");
  expect(result.account).not.toHaveProperty("login_methods");
});
test("simultaneous first visits across games share one guest (WebKit uses first-party fallback)", async ({ context, request }) => {
  const a = await context.newPage(), b = await context.newPage();
  await Promise.all([a.goto("https://pandemic.danteb.test"), b.goto("https://skyjo.danteb.test")]);
  const [first, second] = await Promise.all([ask(a, "first"), ask(b, "second")]);
  const metrics = await (await request.get(`${backend}/metrics`)).json();
  expect(first.account.id, JSON.stringify({ metrics, cookies: await context.cookies() })).toBe(second.account.id);
  expect(claims(first.access_token).aud).toBe("pandemic");
  expect(claims(second.access_token).aud).toBe("skyjo");
  expect(metrics).toMatchObject({ guest: 1, maxActive: 1 });
});
test("fresh tokens are shared only within their audience", async ({ context, request }) => {
  const a = await context.newPage(), b = await context.newPage();
  await Promise.all([a.goto("https://pandemic.danteb.test"), b.goto("https://pandemic.danteb.test")]);
  const first = await ask(a, "a");
  const second = await ask(b, "b");
  expect(first.access_token).toBe(second.access_token);
  expect(await (await request.get(`${backend}/metrics`)).json()).toMatchObject({ calls: 1 });
});
test("stale refresh is retried once without changing identity", async ({ page, request }) => {
  await request.get(`${backend}/reset?stale=1`);
  await page.goto("https://pandemic.danteb.test");
  await ask(page, "retry");
  expect(await (await request.get(`${backend}/metrics`)).json()).toMatchObject({ guest: 1, calls: 2 });
});
test("wrong source cannot initialize an accounts frame", async ({ page }) => {
  await page.goto("https://pandemic.danteb.test");
  const frame = page.frames().find(frame => frame.url().startsWith(accounts))!;
  await frame.evaluate(() => window.dispatchEvent(new MessageEvent("message", { origin: "https://pandemic.danteb.test", source: window, data: { protocol: "danteb.accounts.v1", id: "wrong", type: "token" } })));
  await page.waitForTimeout(150);
  expect(await page.evaluate(() => (window as any).messages.some((m: any) => m.data.id === "wrong"))).toBe(false);
  await ask(page, "real");
});
test("first-party popup binds the retained opener and its game audience", async ({ page }) => {
  await page.goto("https://skyjo.danteb.test");
  const popupPromise = page.waitForEvent("popup");
  await page.evaluate(() => { (window as any).popup = window.open("https://accounts.danteb.test/frame?popup=1", "test-accounts"); });
  const popup = await popupPromise;
  await popup.waitForLoadState();
  await page.evaluate(() => (window as any).popup.postMessage({ protocol: "danteb.accounts.v1", type: "token", id: "popup", scope: "game", aud: "pandemic" }, "https://accounts.danteb.test"));
  await expect.poll(() => page.evaluate(() => (window as any).messages.find((m: any) => m.data.id === "popup")?.data.type)).toBe("token");
  const result = await page.evaluate(() => (window as any).messages.find((m: any) => m.data.id === "popup").data.result);
  expect(claims(result.access_token).aud).toBe("skyjo");
  await popup.close();
});
test("popup with a detached opener sends nothing", async ({ page, request }) => {
  await page.goto("https://pandemic.danteb.test");
  const popupPromise = page.waitForEvent("popup");
  await page.evaluate(() => { (window as any).detached = window.open("https://accounts.danteb.test/frame?popup=1", "detached-accounts"); });
  const popup = await popupPromise;
  await popup.waitForLoadState();
  await popup.evaluate(() => { window.opener = null; });
  await page.evaluate(() => (window as any).detached.postMessage({ protocol: "danteb.accounts.v1", type: "token", id: "detached", scope: "accounts" }, "https://accounts.danteb.test"));
  await page.waitForTimeout(150);
  expect(await page.evaluate(() => (window as any).messages.some((message: any) => message.data.id === "detached"))).toBe(false);
  expect(await (await request.get(`${backend}/metrics`)).json()).toMatchObject({ calls: 0 });
  await popup.close();
});
test("a retried postMessage cannot rotate logout twice", async ({ page, request }) => {
  await page.goto("https://pandemic.danteb.test");
  await ask(page, "initial");
  await page.evaluate(() => {
    const target = (window as any).sessionPopup ?? document.querySelector("iframe")!.contentWindow;
    const message = { protocol: "danteb.accounts.v1", type: "logout", id: "logout-once", scope: "game" };
    target.postMessage(message, "https://accounts.danteb.test");
    target.postMessage(message, "https://accounts.danteb.test");
  });
  await expect.poll(() => page.evaluate(() => (window as any).messages.filter((message: any) => message.data.id === "logout-once").length)).toBe(2);
  expect(await (await request.get(`${backend}/metrics`)).json()).toMatchObject({ guest: 2, calls: 2, maxActive: 1 });
});
test("client ignores same-origin replies from the wrong window and keeps tokens out of storage", async ({ page }) => {
  await page.goto("https://pandemic.danteb.test");
  await page.evaluate(async () => {
    const module = await import("https://accounts.danteb.test/dist/index.js");
    const client = new module.AccountsClient({ origin: "https://accounts.danteb.test", events: false });
    (window as any).client = client;
    if (/AppleWebKit/i.test(navigator.userAgent) && !/(Chrome|Chromium|Edg|OPR|Firefox)\//i.test(navigator.userAgent)) {
      client.openPopup();
      await new Promise(resolve => setTimeout(resolve, 300));
    }
    const start = client.start();
    while (!(client as any).pending.size) await new Promise(resolve => setTimeout(resolve, 5));
    const id = (client as any).pending.keys().next().value;
    window.dispatchEvent(new MessageEvent("message", { origin: "https://accounts.danteb.test", source: window, data: { protocol: module.PROTOCOL, id, type: "token", result: { access_token: "stolen", expires_at: 9999999999, account: { id: "attacker", name: "Attacker", kind: "full" } } } }));
    await start;
  });
  expect(await page.evaluate(() => (window as any).client.getState().account.id)).toBe("guest-1");
  expect(await page.evaluate(() => (window as any).client.getState().games[0])).toMatchObject({ match: "active-1", your_turn: true });
  expect(await page.evaluate(() => ({ local: Object.keys(localStorage), session: Object.keys(sessionStorage) }))).toEqual({ local: [], session: [] });
  await page.evaluate(() => (window as any).client.destroy());
});
test("only one fetch SSE connection per game origin", async ({ context, request }) => {
  const pages = await Promise.all([context.newPage(), context.newPage()]);
  await Promise.all(pages.map(async page => {
    await page.goto("https://pandemic.danteb.test");
    await page.evaluate(async () => {
      const { AccountsClient } = await import("https://accounts.danteb.test/dist/index.js");
      (window as any).client = new AccountsClient({ origin: "https://accounts.danteb.test" });
      if (/AppleWebKit/i.test(navigator.userAgent) && !/(Chrome|Chromium|Edg|OPR|Firefox)\//i.test(navigator.userAgent)) {
        (window as any).client.openPopup();
        await new Promise(resolve => setTimeout(resolve, 300));
      }
      await (window as any).client.start();
    });
  }));
  await expect.poll(async () => (await (await request.get(`${backend}/metrics`)).json()).sseConnections).toBe(1);
  await Promise.all(pages.map(page => page.evaluate(() => (window as any).client.destroy())));
});
