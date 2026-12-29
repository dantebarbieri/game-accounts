import { expect, test } from "@playwright/test";
const accounts = "https://accounts.danteb.test";
const backend = "http://localhost:4310";
test("claim proxy HTML errors are readable and stay inline without replaying password proof", async ({ page }) => {
  let attempts = 0;
  await page.route(`${accounts}/v1/auth/claim/skyjo`, route => {
    attempts++;
    if (attempts === 2) return route.fulfill({ json: { ok: true, expires_in: 600 } });
    return route.fulfill({ status: 502, contentType: "text/html", body: "<!DOCTYPE html><h1>Bad gateway</h1>" });
  });
  await page.goto(`${accounts}/claim/skyjo`);
  await page.locator('#claim input[name="username"]').fill("LegacyAlice");
  await page.locator('#claim input[name="password"]').fill("old-password");
  await page.getByRole("button", { name: "Verify old password" }).click();
  await expect(page.getByRole("status")).toHaveText("Accounts is temporarily unavailable — try again in a moment.");
  await expect(page.locator("#claim").locator("..").getByRole("status")).toBeVisible();
  expect(await page.getByRole("status").evaluate(element => getComputedStyle(element).position)).toBe("static");
  await expect(page.locator('#claim input[name="password"]')).toHaveValue("");
  expect(attempts).toBe(1);
  await page.locator('#claim input[name="password"]').fill("old-password");
  await page.getByRole("button", { name: "Verify old password" }).click();
  await expect(page.getByRole("status")).toContainText("Legacy account verified");
  await expect(page.getByRole("status")).toHaveAttribute("data-kind", "success");
});
test("notification registration failure retries once and reports safe inline guidance", async ({ page }) => {
  await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: {
    games: {}, providers: [], game_options: [{ id: "skyjo", name: "Skyjo" }], vapid_public_key: "AQID"
  } }));
  await page.addInitScript(() => {
    (window as any).registrations = 0;
    Object.defineProperty(window, "PushManager", { configurable: true, value: function () {} });
    Object.defineProperty(window, "Notification", { configurable: true, value: { permission: "default" } });
    Object.defineProperty(navigator, "serviceWorker", { configurable: true, value: {
      async register() {
        (window as any).registrations++;
        throw new TypeError("Failed to register a ServiceWorker: bad HTTP response 502 private diagnostic");
      }
    } });
  });
  await page.goto(`${accounts}/settings`);
  await page.getByRole("button", { name: "Enable selected reminders" }).click();
  await expect(page.getByRole("status")).toHaveText("Accounts is temporarily unavailable — try again in a moment.");
  await expect(page.getByRole("button", { name: "Enable selected reminders" }).locator("../..").getByRole("status")).toBeVisible();
  expect(await page.evaluate(() => (window as any).registrations)).toBe(2);
  if (process.env.ACCOUNTS_SCREENSHOT_DIR && test.info().project.name === "chromium") {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("status").scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/accounts-notifications-inline-error.png` });
  }
  await page.evaluate(() => { (window as any).Notification.permission = "denied"; });
  await page.getByRole("button", { name: "Enable selected reminders" }).click();
  await expect(page.getByRole("status")).toContainText("Allow notifications for this site in your browser settings");
  expect(await page.evaluate(() => (window as any).registrations)).toBe(2);
});
test("saved passkeys show editable nicknames and added and last-used dates", async ({ page }) => {
  let label = "Passkey";
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: { id: "guest-1", name: "Player", kind: "full", flag: null } }));
  await page.route(`${accounts}/v1/auth/methods/list`, route => route.fulfill({ json: { methods: [{
    id: "test-key", label, created_at: "2026-12-01T10:00:00Z", last_used_at: "2026-12-10T09:00:00Z"
  }] } }));
  await page.route(`${accounts}/v1/auth/passkeys/test-key`, route => {
    expect(route.request().method()).toBe("PATCH");
    label = route.request().postDataJSON().label;
    return route.fulfill({ status: 204 });
  });
  await page.goto(`${accounts}/settings`);
  const methods = page.locator("#methods");
  await expect(methods.getByLabel("Passkey nickname")).toHaveValue("Passkey");
  await expect(methods).toContainText("Added:");
  await expect(methods).toContainText("Last used:");
  await expect(methods).not.toContainText("date unavailable");
  await methods.getByLabel("Passkey nickname").fill("Home laptop");
  await methods.getByRole("button", { name: "Save nickname" }).click();
  await expect(page.getByRole("status")).toHaveText("Passkey nickname saved.");
  await expect(methods.getByLabel("Passkey nickname")).toHaveValue("Home laptop");
  if (process.env.ACCOUNTS_SCREENSHOT_DIR && test.info().project.name === "chromium") {
    await page.setViewportSize({ width: 1280, height: 1100 });
    await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/accounts-settings-passkey-nicknames.png`, fullPage: true });
  }
});
test("legacy claim clears passwords and gates fresh OAuth attachment on successful proof", async ({ page }) => {
  let attempts = 0;
  await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: { games: {}, providers: ["github"] } }));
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
  await expect(page.getByRole("status")).toContainText("username or password was not accepted");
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
    const connect = document.createElement("button"); connect.textContent = "Connect client";
    connect.onclick = () => client.openPopup(); document.body.append(connect);
  });
  if (test.info().project.name === "webkit") {
    await page.getByRole("button", { name: "Connect client" }).click();
    await expect.poll(() => page.evaluate(() => (window as any).client.getState().status)).toBe("ready");
  }
  await page.evaluate(async () => {
    const { client } = window as any;
    // Use an uncached scope on normal iframe transports. First-party handoff
    // deliberately caches both scopes and is checked separately below.
    if ((client as any).firstPartyRequired) return;
    const start = client.start();
    while (!(client as any).pending.size) await new Promise(resolve => setTimeout(resolve, 5));
    const id = (client as any).pending.keys().next().value;
    window.dispatchEvent(new MessageEvent("message", { origin: "https://accounts.danteb.test", source: window, data: { protocol: "danteb.accounts.v1", id, type: "token", result: { access_token: "stolen", expires_at: 9999999999, account: { id: "attacker", name: "Attacker", kind: "full" } } } }));
    await start;
  });
  expect(await page.evaluate(() => (window as any).client.getState().account.id)).toBe("guest-1");
  await expect.poll(() => page.evaluate(() => (window as any).client.getState().games[0])).toMatchObject({ match: "active-1", your_turn: true });
  expect(await page.evaluate(() => ({ local: Object.keys(localStorage), session: Object.keys(sessionStorage) }))).toEqual({ local: [], session: [] });
  await page.evaluate(() => (window as any).client.destroy());
});
test("event clients reconnect after EOF and restart outages with their last cursor", async ({ page, browserName }) => {
  const cursors: (string | undefined)[] = [];
  await page.route(`${accounts}/v1/events`, route => {
    cursors.push(route.request().headers()["last-event-id"]);
    return cursors.length === 2
      ? route.fulfill({ status: 503, contentType: "text/html", body: "<!DOCTYPE html>Restarting" })
      : route.fulfill({ contentType: "text/event-stream", body: `id: ${cursors.length === 1 ? 41 : 42}\nevent: test\ndata: {}\n\n` });
  });
  await page.goto("https://pandemic.danteb.test");
  await page.evaluate(async () => {
    const { AccountsClient } = await import("https://accounts.danteb.test/dist/index.js");
    const client = new AccountsClient({ origin: "https://accounts.danteb.test" });
    (window as any).client = client;
    (window as any).eventIds = [];
    client.onEvent(event => (window as any).eventIds.push(event.id));
    const button = document.createElement("button"); button.textContent = "Connect client";
    button.onclick = () => client.openPopup(); document.body.append(button);
  });
  if (browserName === "webkit") {
    await page.getByRole("button", { name: "Connect client" }).click();
    await expect.poll(() => page.evaluate(() => (window as any).client.getState().status)).toBe("ready");
  }
  await page.evaluate(() => (window as any).client.start());
  await expect.poll(() => page.evaluate(() => (window as any).eventIds), { timeout: 10_000 }).toContain("42");
  expect(cursors.slice(0, 3)).toEqual([undefined, "41", "41"]);
  expect(await page.evaluate(() => (window as any).client.getState().status)).toBe("ready");
  await page.evaluate(() => (window as any).client.destroy());
});
test("only one fetch SSE connection per game origin", async ({ context }) => {
  // Keep the leader's request open. The shared mock normally completes SSE
  // bodies, so its cumulative reconnect counter is not a concurrency measure.
  const streams: import("@playwright/test").Route[] = [];
  await context.route(`${accounts}/v1/events`, route => { streams.push(route); });
  const pages = await Promise.all([context.newPage(), context.newPage()]);
  await Promise.all(pages.map(async page => {
    await page.goto("https://pandemic.danteb.test");
    await page.evaluate(async () => {
      const { AccountsClient } = await import("https://accounts.danteb.test/dist/index.js");
      (window as any).client = new AccountsClient({ origin: "https://accounts.danteb.test" });
      const connect = document.createElement("button"); connect.textContent = "Connect client";
      connect.onclick = () => (window as any).client.openPopup(); document.body.append(connect);
    });
    if (test.info().project.name === "webkit") {
      await page.getByRole("button", { name: "Connect client" }).click();
      await expect.poll(() => page.evaluate(() => (window as any).client.getState().status)).toBe("ready");
    }
    await page.evaluate(async () => {
      await (window as any).client.start();
    });
  }));
  await expect.poll(() => streams.length).toBe(1);
  const held = await pages[0].evaluate(async () => {
    const locks = await navigator.locks.query();
    return locks.held?.filter(lock => lock.name === "accounts-events:https://accounts.danteb.test").length;
  });
  expect(held).toBe(1);
  expect(streams).toHaveLength(1);
  await streams[0].abort();
  await Promise.all(pages.map(page => page.evaluate(() => (window as any).client.destroy())));
});

test("first-party client handoff closes after caching both audiences and never auto-opens", async ({ page, context, request }) => {
      await page.goto("https://skyjo.danteb.test");
      await page.evaluate(async () => {
        const { AccountsClient, registerAccountHeader } = await import("https://accounts.danteb.test/dist/index.js");
        registerAccountHeader();
        const client = new AccountsClient({ origin: "https://accounts.danteb.test", events: false });
        (window as any).client = client;
        const header = document.createElement("accounts-header") as any; header.client = client; document.body.append(header);
        const button = document.createElement("button"); button.textContent = "Connect securely"; button.onclick = () => client.openPopup(); document.body.append(button);
      });
      const initialPages = context.pages().length;
      await page.waitForTimeout(100);
      expect(context.pages().length).toBe(initialPages);
      const popupPromise = page.waitForEvent("popup");
      await page.getByRole("button", { name: "Connect securely" }).click();
      const popup = await popupPromise;
      await expect.poll(() => page.evaluate(() => (window as any).client.getState().status)).toBe("ready");
      await expect.poll(() => popup.isClosed()).toBe(true);
      const before = await (await request.get(`${backend}/metrics`)).json();
      const gameToken = await page.evaluate(() => (window as any).client.getToken("game"));
      const accountsToken = await page.evaluate(() => (window as any).client.getToken("accounts"));
      expect(claims(gameToken).aud).toBe("skyjo");
      expect(claims(accountsToken).aud).toBe("accounts");
      expect((await (await request.get(`${backend}/metrics`)).json()).calls).toBe(before.calls);
      await expect(page.locator("accounts-header").getByRole("link", { name: "Save account" })).toBeVisible();
      await expect(page.locator("accounts-header").getByRole("link", { name: "Account settings" })).toBeVisible();
      const logoutPopup = page.waitForEvent("popup");
      await page.locator("accounts-header").getByRole("button", { name: "Sign out", exact: true }).click();
      const logout = await logoutPopup;
      await expect.poll(() => logout.isClosed()).toBe(true);
      expect(await page.evaluate(() => (window as any).client.getState().account.id)).toBe("guest-2");
      await page.evaluate(() => (window as any).client.destroy());
    });

test("a guest saves a resident passkey and signs in from a fresh device session", async ({ page, context, browserName }) => {
  test.skip(browserName !== "chromium", "CDP virtual authenticators are Chromium-only; server verifies real UV signatures separately.");
  let saved = false;
  const account = () => ({ id: "guest-1", name: "Guest-test", kind: saved ? "full" : "guest", flag: null });
  await context.route(`${accounts}/v1/me`, route => route.fulfill({ json: account() }));
  await context.route(`${accounts}/v1/auth/passkeys/*/start`, async route => {
    const registration = route.request().url().includes("/register/");
    expect(route.request().postDataJSON().op).toBe(registration ? "upgrade" : "login");
    const publicKey = registration ? {
      challenge: "YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXoxMjM0NTY",
      rp: { id: "accounts.danteb.test", name: "Game accounts" },
      user: { id: "YWJjZGVmZ2hpamtsbW5vcA", name: "Guest-test", displayName: "Guest-test" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
      authenticatorSelection: { residentKey: "required", userVerification: "required" },
    } : {
      challenge: "MTIzNDU2Nzg5MGFiY2RlZmdoaWprbG1ub3BxcnN0dXY",
      rpId: "accounts.danteb.test", userVerification: "required",
    };
    await route.fulfill({ json: { id: "test-ceremony", publicKey } });
  });
  await context.route(`${accounts}/v1/auth/passkeys/*/finish`, async route => {
    const body = route.request().postDataJSON();
    expect(body.credential.response.clientDataJSON).toBeTruthy();
    expect(body.credential.response.attestationObject ?? body.credential.response.signature).toBeTruthy();
    saved = true;
    await route.fulfill({ json: { ok: true, account: account(), return_to: accounts } });
  });
  const session = await context.newCDPSession(page);
  await session.send("WebAuthn.enable");
  const options = { protocol:"ctap2" as const, transport:"internal" as const, hasResidentKey:true, hasUserVerification:true, isUserVerified:true, automaticPresenceSimulation:true };
  const { authenticatorId } = await session.send("WebAuthn.addVirtualAuthenticator", { options });
  await page.goto(`${accounts}/settings`);
  await expect(page.getByRole("heading", { name: "Save your account with a passkey" })).toBeVisible();
  await page.getByRole("button", { name: "Save account with a passkey", exact:true }).click();
  await expect(page.locator("#account-kind")).toHaveText("SAVED ACCOUNT");
  await expect(page.locator("#guest-save")).toBeHidden();
  const { credentials } = await session.send("WebAuthn.getCredentials", { authenticatorId });
  expect(credentials).toHaveLength(1);
  expect(credentials[0].isResidentCredential).toBe(true);
  // Model a synced passkey on a second device with none of the first session's cookies.
  await context.clearCookies(); saved = false;
  const second = await context.newPage();
  const secondSession = await context.newCDPSession(second);
  await secondSession.send("WebAuthn.enable");
  const secondAuthenticator = await secondSession.send("WebAuthn.addVirtualAuthenticator", { options });
  await secondSession.send("WebAuthn.addCredential", { authenticatorId:secondAuthenticator.authenticatorId, credential:credentials[0] });
  await second.goto(`${accounts}/login`);
  await second.getByRole("button", { name:"Sign in with a passkey", exact:true }).click();
  await expect(second).toHaveURL(`${accounts}/`);
  await second.goto(`${accounts}/settings`);
  await expect(second.locator("#account-kind")).toHaveText("SAVED ACCOUNT");
  await second.close();
});

    test("an abandoned helper times out with a clear close action", async ({ page, request }) => {
      await page.goto("https://skyjo.danteb.test");
      const popupPromise = page.waitForEvent("popup");
      await page.evaluate(() => { window.open("https://accounts.danteb.test/frame?popup=1", "abandoned-helper"); });
      const popup = await popupPromise;
      await popup.clock.install();
      await popup.reload();
      await popup.clock.fastForward(26_000);
      await expect(popup.getByRole("status")).toContainText("could not finish connecting");
      await expect(popup.getByRole("button", { name: "Close window" })).toBeVisible();
      expect(await (await request.get(`${backend}/metrics`)).json()).toMatchObject({ calls: 0 });
      await popup.close();
      await page.goto(`${accounts}/frame?popup=1`);
      await expect(page.getByRole("status")).toContainText("needs to be opened by a game");
      await expect(page.getByRole("button", { name: "Close window" })).toBeVisible();
    });

    test("embedded failure recovers by explicit popup and starts events after handoff", async ({ page, request }) => {
      await page.goto("https://skyjo.danteb.test");
      await page.evaluate(async () => {
        const { AccountsClient } = await import("https://accounts.danteb.test/dist/index.js");
        const client = new AccountsClient({ origin: "https://accounts.danteb.test" });
        (window as any).client = client;
        const button = document.createElement("button"); button.textContent = "Reconnect accounts"; button.onclick = () => client.openPopup(); document.body.append(button);
      });
      await page.route(`${accounts}/frame`, route => route.fulfill({ contentType:"text/html", body:"<!doctype html><title>Unavailable iframe</title>" }));
      // Shorten only the deliberately unavailable embedded attempt.
      await page.evaluate(async () => {
        (window as any).client.options.timeoutMs = 100;
        await (window as any).client.start();
        (window as any).client.options.timeoutMs = 20_000;
      });
      expect(await page.evaluate(() => (window as any).client.getState().status)).toBe("unavailable");
      const popupPromise = page.waitForEvent("popup");
      await page.getByRole("button", { name: "Reconnect accounts", exact:true }).click();
      const popup = await popupPromise;
      await expect.poll(() => popup.isClosed()).toBe(true);
      await expect.poll(async () => (await (await request.get(`${backend}/metrics`)).json()).sseConnections).toBe(1);
      await page.evaluate(() => (window as any).client.destroy());
    });

    test("guest settings hide disabled providers, submit changed fields and explain legacy collisions", async ({ page }) => {
      await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: { games: {}, providers: [], game_options: [
        { id: "stratego", name: "Stratego" }, { id: "skyjo", name: "Skyjo" }, { id: "sorry", name: "Sorry!" }, { id: "pandemic", name: "Pandemic" }
      ] } }));
      const edits: unknown[] = [];
      await page.route(`${accounts}/v1/me`, async route => {
        if (route.request().method() === "PATCH") {
          edits.push(route.request().postDataJSON());
          await route.fulfill({ status: 409, json: { error: "name_reserved_skyjo" } }); return;
        }
        await route.fulfill({ json: { id: "guest-1", name: "Guest-test", kind: "guest", flag: null } });
      });
      await page.goto(`${accounts}/settings`);
      await expect(page.getByRole("heading", { name: "Save your account with a passkey" })).toBeVisible();
      await expect(page.locator("[data-provider]:visible")).toHaveCount(0);
      await expect(page.getByRole("checkbox")).toHaveCount(4);
      await expect(page.locator('[data-page="settings"] > a', { hasText: "Sign in" })).toHaveCount(0);
      await page.locator('#profile input[name="name"]').fill("Dante");
      await page.getByRole("button", { name: "Save profile", exact: true }).click();
      expect(edits).toEqual([{ name: "Dante" }]);
      await expect(page.getByRole("status")).toContainText("old Skyjo account");
      await expect(page.locator("#claim-hint")).toBeVisible();
      for (const path of ["/login", "/claim/skyjo"]) {
        await page.goto(`${accounts}${path}`);
        await expect(page.locator("[data-provider]:visible")).toHaveCount(0);
        await expect(page.getByRole("button", { name: /passkey/i }).first()).toBeVisible();
      }
    });

    test("guest settings passkey uses upgrade and login remains discoverable without a selected account", async ({ page }) => {
      const starts: unknown[] = [];
      await page.route(`${accounts}/v1/auth/passkeys/*/start`, async route => {
        starts.push(route.request().postDataJSON());
        await route.fulfill({ status: 422, json: { error: "invalid_passkey" } });
      });
      await page.goto(`${accounts}/settings`);
      await expect(page.getByRole("heading", { name: "Save your account with a passkey" })).toBeVisible();
      await page.getByRole("button", { name: "Save account with a passkey", exact: true }).click();
      await expect.poll(() => starts.length).toBe(1);
      expect(starts[0]).toEqual({ op: "upgrade", return_to: accounts });
      await page.goto(`${accounts}/login`);
      await page.getByRole("button", { name: "Sign in with a passkey", exact: true }).click();
      await expect.poll(() => starts.length).toBe(2);
      expect(starts[1]).toEqual({ op: "login", return_to: accounts });
    });

    test("settings and profile are responsive in light and dark mode", async ({ page }) => {
      const errors: string[] = [];
      page.on("pageerror", error => errors.push(error.message));
      for (const colorScheme of ["light", "dark"] as const) {
        await page.emulateMedia({ colorScheme });
        for (const width of [1280, 390]) {
          await page.setViewportSize({ width, height: 1000 });
          await page.goto(`${accounts}/settings`);
          await expect(page.locator("#identity")).toHaveText("Guest-test");
          await expect(page.getByRole("checkbox")).toHaveCount(6);
          expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
          if (process.env.ACCOUNTS_SCREENSHOT_DIR && test.info().project.name === "chromium") {
            await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/accounts-settings-after-${colorScheme}-${width}.png`, fullPage: true });
          }
        }
      }
      await page.goto(`${accounts}/profiles/player-1`);
      await expect(page.getByRole("heading", { name: /Player$/ })).toBeVisible();
      await expect(page.locator("#public-ratings")).toContainText("1540");
      expect(errors).toEqual([]);
    });

const historyMe = { id: "me-1", name: "Ada", kind: "full", flag: null, ratings: [] };
const historyPlayers = [
  { seat: 0, kind: "full", account_id: "me-1", name: "Ada", bot_strategy: null, bot_difficulty: null, result: "loss", place: null, end: "forfeit", score: 2, scores: {}, side: "Medic" },
  { seat: 1, kind: "bot", account_id: "b-1", name: "Planner-PA", bot_strategy: "Planner", bot_difficulty: "heroic", result: "loss", place: null, end: "forfeit", score: 2, scores: {}, side: "Scientist" }
];
const historyItem = { id: "h-1", game: "pandemic", game_name: "Pandemic", local_ref: "r-1", ended_at: "2026-12-14T19:20:00Z", result: "loss", end: "forfeit",
  game_end: "completed", place: null, score: 2, scores: { cures: 2, outbreaks: 8 }, score_order: "desc", rated: false, duration_secs: 1200,
  variant: "heroic", facets: { difficulty: "heroic" }, seat: 0, players: historyPlayers, replay_url: "https://pandemic.danteb.test/replay/r-1", replay: { available: true } };

test("history page renders, filters on the server and links replays", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  const queries: string[] = [];
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: historyMe }));
  await page.route(`${accounts}/v1/me/history/filters`, route => route.fulfill({ json: {
    games: [{ id: "pandemic", name: "Pandemic", count: 1 }], opponents: [{ id: "b-1", name: "Planner-PA", bot: true, count: 1 }],
    difficulties: ["heroic"], bot_strategies: ["Planner"],
    facets: [{ game: "pandemic", key: "difficulty", values: ["heroic", "standard"] }], scores: [{ game: "pandemic", keys: ["cures", "outbreaks"] }]
  } }));
  await page.route(`${accounts}/v1/me/history?*`, route => {
    queries.push(new URL(route.request().url()).search);
    return route.fulfill({ json: { items: [historyItem], next_cursor: null } });
  });
  await page.goto(`${accounts}/history`);
  const entry = page.locator("#history li");
  await expect(entry).toContainText("Pandemic · Loss");
  await expect(entry).toContainText("vs Planner-PA (heroic)");
  await expect(entry).toContainText("cures 2 · outbreaks 8");
  await expect(entry.getByRole("link", { name: "Watch replay" })).toHaveAttribute("href", "https://pandemic.danteb.test/replay/r-1");
  await page.getByLabel("Game", { exact: true }).selectOption("pandemic");
  await page.getByLabel("Difficulty", { exact: true }).selectOption("heroic");
  await page.getByLabel("Outbreaks at most").fill("3");
  await page.getByLabel("Sort by").selectOption("score:desc");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect.poll(() => queries.length).toBe(2);
  const query = new URLSearchParams(queries[1]);
  expect(query.get("game")).toBe("pandemic");
  expect(query.get("f.difficulty")).toBe("heroic");
  expect(query.get("smax.outbreaks")).toBe("3");
  expect(query.get("sort")).toBe("score");
  await expect(page).toHaveURL(/\/history\?.*game=pandemic/);
  for (const width of [1280, 390]) {
    await page.setViewportSize({ width, height: 900 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
    if (process.env.ACCOUNTS_SCREENSHOT_DIR && test.info().project.name === "chromium") {
      await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/accounts-history-${width}.png`, fullPage: true });
    }
  }
  expect(errors).toEqual([]);
});

test("guests are told history needs a saved account", async ({ page }) => {
  await page.goto(`${accounts}/history`);
  await expect(page.getByRole("heading", { name: "Save your account to keep a history" })).toBeVisible();
});

test("settings shows the private activity feed", async ({ page }) => {
  await page.route(`${accounts}/v1/me/activity?*`, route => route.fulfill({ json: { items: [
    { id: 2, kind: "friend_accepted", other: { id: "x", name: "Bo" }, game: null, game_name: null, history_id: null, payload: { by: "x" }, created_at: "2026-12-14T19:00:00Z" },
    { id: 1, kind: "game_finished", other: null, game: "skyjo", game_name: "Skyjo", history_id: "h", payload: { result: "win", place: 1, seats: 3, end: "completed" }, created_at: "2026-12-14T18:00:00Z" }
  ], next_cursor: null } }));
  await page.goto(`${accounts}/settings`);
  const feed = page.locator("#activity");
  await expect(feed).toContainText("Bo accepted your friend request.");
  await expect(feed).toContainText("You won a game of Skyjo (1st of 3).");
  await expect(feed.getByRole("link", { name: "History" })).toHaveAttribute("href", "/history?game=skyjo");
});
