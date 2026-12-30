import { expect, test, type Page } from "@playwright/test";
const accounts = "https://accounts.danteb.test";
const shot = async (page: Page, name: string) => {
  if (!process.env.ACCOUNTS_SCREENSHOT_DIR) return;
  for (const [size, width, height] of [["desktop", 1280, 900], ["phone", 390, 844]] as const) {
    await page.setViewportSize({ width, height });
    await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/${name}-${size}-${test.info().project.name}.png`, fullPage: true });
  }
};
test.beforeEach(async ({ context }) => {
  await context.route(`${accounts}/**`, async route => {
    const url = new URL(route.request().url());
    await route.fulfill({ response: await route.fetch({ url: `http://localhost:4310${url.pathname}${url.search}` }) });
  });
});
// Icons can still be loading when a test ends; don't fail the next one for it.
test.afterEach(({ context }) => context.unrouteAll({ behavior: "ignoreErrors" }));
test("a guest can pick any game, continue one and find sign-in", async ({ page }) => {
  await page.goto(accounts);
  const games = page.locator("#games > li");
  await expect(games).toHaveCount(7);
  await expect(games.nth(4)).toContainText("Rage");
  await expect(page.getByRole("link", { name: "Play Rage" })).toHaveAttribute("href", "https://rage.danteb.test");
  await expect(games.first()).toContainText("Skyjo");
  await expect(page.locator("#games a").first()).toHaveAttribute("href", "https://skyjo.danteb.test");
  await expect(page.locator("#active a")).toHaveAttribute("href", "https://stratego.danteb.test/rooms/ABC");
  await expect(page.locator("#active")).toContainText("It's your turn");
  await expect(page.getByRole("link", { name: "Save my account" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Sign in", exact: true })).toHaveAttribute("href", "/login");
  await expect(page.locator("#recent")).toBeHidden();
  for (const image of await page.locator(".game-tile img").all()) {
    expect(await image.evaluate((node: HTMLImageElement) => node.decode().then(() => node.naturalWidth > 0))).toBe(true);
  }
  await shot(page, "guest");
  // Fonts differ by device, so check a wide one too.
  for (const font of ["", "Verdana, 'DejaVu Sans', sans-serif"]) {
    await page.evaluate(value => { document.body.style.fontFamily = value; }, font);
    for (const width of [320, 390]) {
      await page.setViewportSize({ width, height: 700 });
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    }
  }
});
test("rows of games stay balanced, also without the newest game", async ({ page }) => {
  let without = "";
  await page.route(`${accounts}/v1/config`, async route => {
    const config = await (await route.fetch({ url: "http://localhost:4310/v1/config" })).json();
    config.game_options = config.game_options.filter((game: { id: string }) => game.id !== without);
    return route.fulfill({ json: config });
  });
  for (const [missing, width, rows] of [["", 1280, [4, 3]], ["", 900, [4, 3]], ["", 768, [2, 2, 2, 1]], ["rage", 1280, [3, 3]], ["rage", 768, [2, 2, 2]]] as const) {
    without = missing;
    await page.setViewportSize({ width, height: 900 });
    await page.goto(accounts);
    await expect(page.locator("#games .together:visible")).toHaveCount(missing ? 6 : 7);
    const tiles = await page.locator("#games > li").evaluateAll(all => all.map(tile => {
      const { x, y, width } = tile.getBoundingClientRect();
      return { x, y: Math.round(y), width, fits: tile.scrollWidth <= tile.clientWidth };
    }));
    const lines = [...new Set(tiles.map(tile => tile.y))].map(y => tiles.filter(tile => tile.y === y));
    expect(lines.map(line => line.length)).toEqual(rows);
    for (const line of lines) {
      // Every row is centered on the page.
      expect(Math.abs(line[0].x + line.at(-1)!.x + line[0].width - await page.evaluate(() => document.documentElement.clientWidth))).toBeLessThan(2);
      for (const tile of line) {
        expect(Math.abs(tile.width - tiles[0].width)).toBeLessThan(1);
        expect(tile.fits).toBe(true);
      }
    }
  }
});
test("a saved player sees recent games", async ({ page }) => {
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: { id: "a", name: "Mom", kind: "full", flag: "🌻" } }));
  await page.route(`${accounts}/v1/me/games`, route => route.fulfill({ json: [] }));
  await page.route(`${accounts}/v1/me/history?*`, route => route.fulfill({ json: { next_cursor: null, items: [{
    id: "h1", game: "skyjo", game_name: "Skyjo", ended_at: "2026-12-01T12:00:00Z", result: "win", end: "completed", place: 1,
    score: 37, scores: { total: 37 }, score_order: "asc", rated: false, duration_secs: 1260, variant: "", seat: 0,
    players: [{ seat: 0, kind: "full", name: "Mom" }, { seat: 1, kind: "full", name: "Alex" }],
    replay_url: "https://skyjo.danteb.test/replay/r1", replay: { available: true }
  }] } }));
  await page.goto(accounts);
  await expect(page.locator("#home-name")).toHaveText("Hi, Mom");
  await expect(page.locator("#recent-games")).toContainText("vs Alex");
  await expect(page.locator("#continue")).toBeHidden();
  await expect(page.getByRole("link", { name: "My account" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Save my account" })).toBeHidden();
  await shot(page, "saved");
});
test("games stay available when the account cannot load, including unknown ones", async ({ page }) => {
  await page.route(`${accounts}/v1/session/ensure`, route => route.fulfill({ status: 503, json: { error: "unavailable" } }));
  await page.route(`${accounts}/v1/config`, route => route.fulfill({ json: { games: {}, providers: [], game_options: [
    { id: "constructor", name: "<b>New</b>", origin: "https://new.danteb.test" }, { id: "flip7", name: "Flip 7", origin: "https://flip7.danteb.test" }
  ] } }));
  await page.goto(accounts);
  await expect(page.locator("#games a")).toHaveCount(2);
  await expect(page.locator("#games > li").first()).toContainText("Flip 7");
  await expect(page.locator("#games > li").last()).toContainText("<b>New</b>");
  await expect(page.getByRole("status")).toBeVisible();
});
test("shared links have a preview and every referenced asset exists", async ({ page, request }) => {
  await page.goto(accounts);
  const image = await page.locator('meta[property="og:image"]').getAttribute("content");
  expect(image).toMatch(/^https:\/\//);
  for (const property of ["og:title", "og:description"]) await expect(page.locator(`meta[property="${property}"]`)).toHaveAttribute("content", /.+/);
  const assets = await page.locator('link[rel="icon"], link[rel="apple-touch-icon"], link[rel="manifest"]').evaluateAll(links => links.map(link => link.getAttribute("href")!));
  const manifest = await (await request.get("http://localhost:4310/static/manifest.webmanifest")).json();
  assets.push(...manifest.icons.map((icon: { src: string }) => icon.src));
  for (const path of [new URL(image!).pathname, ...assets]) expect((await request.get(`http://localhost:4310${path}`)).ok(), path).toBe(true);
});

const friends = [
  { id: "00000000-0000-4000-8000-000000000001", name: "Dante", flag: "🦊", status: "accepted", requested_by: "x", presence: { state: "online" } },
  { id: "00000000-0000-4000-8000-000000000002", name: "Alex", flag: null, status: "pending", requested_by: "00000000-0000-4000-8000-000000000002", presence: { state: "offline" } }
];
const party = "https://skyjo.danteb.test/party/00000000-0000-4000-8000-0000000000aa";
const socialRoutes = async (page: Page) => {
  await page.route(`${accounts}/v1/me/games`, route => route.fulfill({ json: [] }));
  await page.route(`${accounts}/v1/friends`, route => route.fulfill({ json: route.request().method() === "GET" ? friends : { ok: true } }));
  await page.route("https://skyjo.danteb.test/**", route => route.fulfill({ contentType: "text/html", body: "game" }));
};
test("friends can be invited and an invite can be joined", async ({ page }) => {
  await socialRoutes(page);
  await page.route(`${accounts}/v1/me/invites`, route => route.fulfill({ json: [{ id: "i1", game: "skyjo", url: party, from: { id: "d", name: "Dante", flag: null } }] }));
  let sent: unknown;
  await page.route(`${accounts}/v1/parties`, route => { sent = route.request().postDataJSON(); return route.fulfill({ json: { id: "p", url: party } }); });
  await page.goto(accounts);
  await expect(page.locator("#invites")).toContainText("Dante invited you");
  await expect(page.getByRole("link", { name: "Join" })).toHaveAttribute("href", `${party}#name=Guest-test`);
  await expect(page.getByRole("button", { name: "Accept Alex" })).toBeVisible();
  await shot(page, "invited");
  await page.getByRole("button", { name: "Play Skyjo with friends" }).click();
  await expect(page.getByRole("button", { name: "Invite and start" })).toBeDisabled();
  await expect(page.locator("#together-list")).not.toContainText("Alex");
  await page.getByRole("checkbox", { name: "Dante" }).check();
  await shot(page, "together");
  await page.setViewportSize({ width: 320, height: 640 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(320);
  await page.getByRole("button", { name: "Invite and start" }).click();
  await expect(page).toHaveURL(`${party}#name=Guest-test`);
  expect(sent).toEqual({ game: "skyjo", to: [friends[0].id] });
});
test("matchmaking waits, accepts and opens the game", async ({ page }) => {
  await socialRoutes(page);
  const states = [{ state: "queued" }, { state: "reserved", request_id: "r1" }, { state: "assigned", url: party }];
  let accepts = 0;
  await page.route(`${accounts}/v1/matchmaking/casual`, route => route.fulfill({ json: { state: "queued" } }));
  await page.route(`${accounts}/v1/matchmaking/state`, route => route.fulfill({ json: states.shift() ?? { state: "none" } }));
  await page.route(`${accounts}/v1/matchmaking/requests/r1/accept`, route => { accepts++; return route.fulfill({ json: { ok: true } }); });
  await page.goto(accounts);
  await page.getByRole("button", { name: "Play Pandemic with friends" }).click();
  await expect(page.getByRole("button", { name: "Find a match" })).toBeHidden();
  await page.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Play Skyjo with friends" }).click();
  await page.getByRole("button", { name: "Find a match" }).click();
  await expect(page.locator("#together-wait")).toContainText("Looking for someone to play Skyjo");
  await expect(page).toHaveURL(`${party}#name=Guest-test`, { timeout: 15_000 });
  expect(accepts).toBe(1);
});
test("a friend link asks before adding", async ({ page }) => {
  await socialRoutes(page);
  const id = "00000000-0000-4000-8000-000000000003";
  let added: unknown;
  await page.route(`${accounts}/v1/friends`, route => {
    if (route.request().method() === "POST") added = route.request().postDataJSON();
    return route.fulfill({ json: route.request().method() === "POST" ? { ok: true } : [] });
  });
  await page.goto(`${accounts}/?friend=${id}`);
  await expect(page.locator("#friend-link-title")).toHaveText("Add Player as a friend?");
  expect(added).toBeUndefined();
  await page.getByRole("button", { name: "Add friend" }).click();
  await expect(page.getByRole("status").first()).toContainText("Friend request sent");
  expect(added).toEqual({ to: id });
  await expect(page).toHaveURL(`${accounts}/`);
});

const pushConfig = (page: Page) => page.route(`${accounts}/v1/config`, async route => {
  const config = await (await route.fetch({ url: "http://localhost:4310/v1/config" })).json();
  return route.fulfill({ json: { ...config, vapid_public_key: "AQID" } });
});
test("invite alerts can be turned on, even after another account used this browser", async ({ page }) => {
  await pushConfig(page);
  await page.addInitScript(() => {
    let current: unknown = null, made = 0;
    const manager = {
      async getSubscription() { return current; },
      async subscribe() { const endpoint = `https://push.test/${++made}`; return current = { toJSON: () => ({ endpoint, keys: { p256dh: "p", auth: "a" } }), async unsubscribe() { current = null; } }; }
    };
    const registration = { pushManager: manager };
    const permission = { permission: "default", async requestPermission() { permission.permission = "granted"; } };
    Object.defineProperty(window, "PushManager", { configurable: true, value: function () {} });
    Object.defineProperty(window, "Notification", { configurable: true, value: permission });
    Object.defineProperty(navigator, "serviceWorker", { configurable: true, value: { register: async () => registration, ready: Promise.resolve(registration), getRegistration: async () => registration } });
  });
  const sent: any[] = [];
  await page.route(`${accounts}/v1/push/subscriptions`, route => {
    sent.push(route.request().postDataJSON());
    return sent.length === 1 ? route.fulfill({ status: 409, json: { error: "subscription_owned" } }) : route.fulfill({ json: { id: "s" } });
  });
  await page.goto(accounts);
  await shot(page, "alerts-offer");
  await page.getByRole("button", { name: "Turn on alerts" }).click();
  await expect(page.locator("#alerts-title")).toHaveText("Invite alerts are on");
  await expect(page.getByRole("button", { name: "Turn on alerts" })).toBeHidden();
  expect(sent.map(value => value.endpoint)).toEqual(["https://push.test/1", "https://push.test/2"]);
  expect(sent[1].invites).toBe(true);
  // Turn reminders chosen in settings stay as they are.
  expect(sent[1]).not.toHaveProperty("games");
});
test("an iPhone browser explains the Home Screen icon", async ({ page }) => {
  await pushConfig(page);
  await page.addInitScript(() => {
    Reflect.deleteProperty(window, "PushManager");
    Object.defineProperty(navigator, "userAgent", { value: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)" });
  });
  await page.goto(accounts);
  await expect(page.locator("#alerts-steps")).toContainText("Add to Home Screen");
  await expect(page.locator("#alerts-steps").getByRole("link", { name: "Save your account" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Turn on alerts" })).toBeHidden();
  await shot(page, "alerts-iphone");
});
