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
  const games = page.locator("#games a");
  await expect(games).toHaveCount(6);
  await expect(games.first()).toContainText("Skyjo");
  await expect(games.first()).toHaveAttribute("href", "https://skyjo.danteb.test");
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
  await expect(page.locator("#games a").first()).toContainText("Flip 7");
  await expect(page.locator("#games a").last()).toContainText("<b>New</b>");
  await expect(page.getByRole("status")).toBeVisible();
});
test("shared links have a preview and every referenced asset exists", async ({ page, request }) => {
  await page.goto(accounts);
  const image = await page.locator('meta[property="og:image"]').getAttribute("content");
  expect(image).toMatch(/^https:\/\//);
  for (const property of ["og:title", "og:description"]) await expect(page.locator(`meta[property="${property}"]`)).toHaveAttribute("content", /.+/);
  const assets = await page.locator('link[rel="icon"], link[rel="apple-touch-icon"]').evaluateAll(links => links.map(link => link.getAttribute("href")!));
  for (const path of [new URL(image!).pathname, ...assets]) expect((await request.get(`http://localhost:4310${path}`)).ok(), path).toBe(true);
});
