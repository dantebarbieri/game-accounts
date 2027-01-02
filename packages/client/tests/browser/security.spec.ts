import { accounts, asGuest, expect, install, site, test } from "./site.js";
test.beforeEach(async ({ context }) => { await install(context); await asGuest(context); });
test.afterEach(({ context }) => context.unrouteAll({ behavior: "ignoreErrors" }));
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
    providers: [], game_options: [{ id: "skyjo", name: "Skyjo" }], vapid_public_key: "AQID"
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
  await page.getByRole("button", { name: "Turn on selected alerts" }).click();
  await expect(page.getByRole("status")).toHaveText("Accounts is temporarily unavailable — try again in a moment.");
  await expect(page.getByRole("button", { name: "Turn on selected alerts" }).locator("../..").getByRole("status")).toBeVisible();
  expect(await page.evaluate(() => (window as any).registrations)).toBe(2);
  if (process.env.ACCOUNTS_SCREENSHOT_DIR && test.info().project.name === "chromium") {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("status").scrollIntoViewIfNeeded();
    await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/accounts-notifications-inline-error.png` });
  }
  await page.evaluate(() => { (window as any).Notification.permission = "denied"; });
  await page.getByRole("button", { name: "Turn on selected alerts" }).click();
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
  await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: { providers: ["github"] } }));
  await page.route(`${accounts}/v1/auth/claim/skyjo`, async route => {
    const body = route.request().postDataJSON();
    expect(body).toMatchObject({ username: "LegacyAlice", return_to: "/accounts/settings" });
    expect(route.request().headers().origin).toBe(site);
    attempts++;
    await route.fulfill({ status: attempts === 1 ? 401 : 200, json: attempts === 1 ? { error: "legacy_claim_denied" } : { ok: true, expires_in: 600 } });
  });
  await page.route(`${accounts}/v1/auth/flows`, async route => {
    expect(route.request().postDataJSON()).toEqual({ op: "claim", provider: "github", return_to: "/accounts/settings" });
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
      rp: { id: "games.danteb.test", name: "Game accounts" },
      user: { id: "YWJjZGVmZ2hpamtsbW5vcA", name: "Guest-test", displayName: "Guest-test" },
      pubKeyCredParams: [{ type: "public-key", alg: -7 }],
      authenticatorSelection: { residentKey: "required", userVerification: "required" },
    } : {
      challenge: "MTIzNDU2Nzg5MGFiY2RlZmdoaWprbG1ub3BxcnN0dXY",
      rpId: "games.danteb.test", userVerification: "required",
    };
    await route.fulfill({ json: { id: "test-ceremony", publicKey } });
  });
  await context.route(`${accounts}/v1/auth/passkeys/*/finish`, async route => {
    const body = route.request().postDataJSON();
    expect(body.credential.response.clientDataJSON).toBeTruthy();
    expect(body.credential.response.attestationObject ?? body.credential.response.signature).toBeTruthy();
    saved = true;
    await asGuest(context);
    await route.fulfill({ json: { ok: true, account: account(), return_to: "/accounts/settings" } });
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
  await expect(second).toHaveURL(`${site}/`);
  await second.goto(`${accounts}/settings`);
  await expect(second.locator("#account-kind")).toHaveText("SAVED ACCOUNT");
  await second.close();
});

    test("guest settings hide disabled providers, submit changed fields and explain legacy collisions", async ({ page }) => {
      await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: { providers: [], game_options: [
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
      await expect(page.getByRole("checkbox")).toHaveCount(5);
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
      expect(starts[0]).toEqual({ op: "upgrade", return_to: "/accounts/settings" });
      await page.goto(`${accounts}/login`);
      await page.getByRole("button", { name: "Sign in with a passkey", exact: true }).click();
      await expect.poll(() => starts.length).toBe(2);
      expect(starts[1]).toEqual({ op: "login", return_to: "/" });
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
          await expect(page.getByRole("checkbox")).toHaveCount(8);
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
  variant: "heroic", facets: { difficulty: "heroic" }, seat: 0, players: historyPlayers, replay_url: `${site}/pandemic/replay/r-1`, replay: { available: true } };

test("history page renders, filters on the server and links replays", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  const queries: string[] = [];
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: historyMe }));
  await page.route(`${accounts}/v1/me/history/filters`, route => route.fulfill({ json: {
    games: [{ id: "pandemic", name: "Pandemic", count: 1 }], opponents: [{ id: "b-1", name: "Planner-PA", bot: true, count: 1 }],
    trends: [{ game: "pandemic", version: "team-v1", ratings: [1510], points: [{
      ...historyItem, opponents: ["Planner-PA"], rating: 1510, lower: 1310, upper: 1710, decisions: 21
    }] }],
    difficulties: ["heroic"], bot_strategies: ["Planner"],
    facets: [{ game: "pandemic", key: "difficulty", values: ["heroic", "standard"] }], scores: [{ game: "pandemic", keys: ["cures", "outbreaks"] }]
  } }));
  await page.route(`${accounts}/v1/me/history?*`, route => {
    queries.push(new URL(route.request().url()).search);
    const review = { seat: 0, version: "team-v1", decisions: 21, rating: 1510, lower: 1310, upper: 1710 };
    return route.fulfill({ json: { items: [{ ...historyItem, review }], next_cursor: null } });
  });
  await page.goto(`${accounts}/history`);
  const entry = page.locator("#history li");
  await expect(entry).toContainText("Pandemic · Loss");
  await expect(entry).toContainText("Team performance: ~1510 Elo (1310–1710) · 21 decisions");
  await page.getByText("Private performance trends").click();
  await expect(page.getByText("Pandemic (team): ~1510 Elo")).toBeVisible();
  await page.getByText("Pandemic (team): ~1510 Elo").click();
  await expect(page.locator(".trend-plot svg")).toBeVisible();
  await expect(page.locator(".trend-plot time")).toHaveAttribute("datetime", historyItem.ended_at);
  await expect(page.locator(".trend-selected a")).toHaveAttribute("href", historyItem.replay_url);
  await expect(page.locator(".trend-plot")).toContainText("One reviewed game");
  await expect(entry).toContainText("vs Planner-PA (heroic)");
  await expect(entry).toContainText("cures 2 · outbreaks 8");
  await expect(entry.getByRole("link", { name: "Watch replay" })).toHaveAttribute("href", `${site}/pandemic/replay/r-1`);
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
  await expect(feed.getByRole("link", { name: "History" })).toHaveAttribute("href", "/accounts/history?game=skyjo");
});
