import { accounts, claims, expect, install, site, test, type BrowserContext, type Page } from "./site.js";

test.beforeEach(({ context }) => install(context));

const ADA = "ada", BO = "bo";
const signIn = (context: BrowserContext, id: string) =>
  context.addCookies([{ name: "__Host-acct_guest", value: id, url: site, httpOnly: true, secure: true, sameSite: "Lax" }]);
const entry = (game: string, name: string, ref: string, over = {}) => ({
  id: `h-${ref}`, game, game_name: name, local_ref: ref, ended_at: "2026-12-14T19:20:00Z", result: "win", end: "completed", place: 1, score: null, scores: {},
  score_order: null, rated: false, duration_secs: 1200, variant: "", facets: {}, seat: 0,
  players: [{ seat: 0, kind: "full", name: "Ada" }, { seat: 1, kind: "full", name: "Bo" }],
  replay_url: `${site}/${game}/replay/${ref}`, replay: { available: true }, ...over
});
const GAMES = [
  entry("fivecrowns", "Five Crowns", "fc-1"), entry("fivecrowns", "Five Crowns", "fc-2"), entry("fivecrowns", "Five Crowns", "fc-old"),
  entry("fivecrowns", "Five Crowns", "fc-none", { replay_url: null, replay: { available: false } }),
  entry("skyjo", "Skyjo", "sk-1"), entry("rage", "Rage", "ra-1"), entry("stratego", "Stratego", "st-1")
];

/** Five Crowns shares, Skyjo has no such address yet, Rage is down and Stratego answers with its page. */
async function games(page: Page, kind = "full", items = GAMES) {
  const server = { links: new Map<string, string>([["ada fc-2", "/shared/first"]]), lists: [] as string[], made: 0, down: false, tokens: [] as string[] };
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: { id: claims(route.request().headers().authorization).sub, name: "Ada", kind, flag: null, ratings: [] } }));
  await page.route(`${accounts}/v1/me/history/filters`, route => route.fulfill({ json: { games: [], opponents: [], difficulties: [], bot_strategies: [], facets: [], scores: [] } }));
  await page.route(`${accounts}/v1/me/history?*`, route => route.fulfill({ json: { items, next_cursor: null } }));
  await page.route(new RegExp(`^${site}/[a-z0-9]+/api/`), route => {
    const request = route.request(), [, game, , what, ref] = new URL(request.url()).pathname.split("/");
    const { aud, sub } = claims(request.headers().authorization);
    server.tokens.push(aud);
    if (aud !== game) return route.fulfill({ status: 401 });
    if (what === "shares") server.lists.push(game);
    if (game === "skyjo") return route.fulfill({ status: 404, body: "Not found" });
    if (game === "rage" || server.down) return route.abort();
    if (game === "stratego") return route.fallback();
    if (what === "shares") {
      const mine = [...server.links].filter(([key]) => key.startsWith(`${sub} `)).map(([key, path]) => [key.split(" ")[1], path]);
      return route.fulfill({ json: { shares: Object.fromEntries(mine) } });
    }
    if (ref === "fc-old") return route.fulfill({ status: 404, body: "Replay not found" });
    const key = `${sub} ${ref}`;
    if (request.method() === "POST" && !server.links.has(key)) server.links.set(key, `/shared/new${++server.made}`);
    if (request.method() === "DELETE") server.links.delete(key);
    return route.fulfill({ json: { url: server.links.get(key) ?? null } });
  });
  return server;
}
const row = (page: Page, ref: string) => page.locator(`#game-h-${ref}`);
const dialog = (page: Page) => page.getByRole("dialog", { name: "Share replay" });
const field = (page: Page) => page.getByRole("textbox", { name: "Link to this game" });
const press = (page: Page, name: string) => dialog(page).getByRole("button", { name, exact: true }).click();

test("history marks shared games and shares, stops and shares again", async ({ page, context }) => {
  await signIn(context, ADA);
  const server = await games(page);
  await page.goto(`${accounts}/history`);
  await expect(row(page, "fc-2")).toContainText("SHARED");
  await expect(row(page, "fc-1").getByRole("button", { name: /^Share for Five Crowns, / })).toBeVisible();
  await expect(row(page, "fc-1")).not.toContainText("SHARED");
  await expect.poll(() => server.lists.length).toBe(4);
  // Once per game, with a token for that game only.
  expect([...server.lists].sort()).toEqual(["fivecrowns", "rage", "skyjo", "stratego"]);
  expect([...server.tokens].sort()).toEqual(["fivecrowns", "rage", "skyjo", "stratego"]);

  // One that is shared already has the same link here.
  await row(page, "fc-2").getByRole("button", { name: /^See link/ }).click();
  await expect(field(page)).toHaveValue(`${site}/fivecrowns/shared/first`);
  await page.keyboard.press("Escape");
  await expect(row(page, "fc-2").getByRole("button")).toBeFocused();

  await row(page, "fc-1").getByRole("button").click();
  await expect(dialog(page)).toContainText("Anyone with the link can watch this whole game and see every hand, with your name but nobody else’s.");
  await expect(field(page)).toBeHidden();
  // A <header> in here would count as a second banner of the page.
  await expect(page.locator("dialog[open] header")).toHaveCount(0);
  await press(page, "Make a link");
  await expect(field(page)).toHaveValue(`${site}/fivecrowns/shared/new1`);
  await expect(dialog(page).getByRole("status")).toHaveText("The link is ready.");
  await expect(dialog(page).getByRole("button", { name: "Copy link" })).toBeFocused();
  await expect(row(page, "fc-1")).toContainText("SHARED");
  await press(page, "Close");
  await page.reload();
  await row(page, "fc-1").getByRole("button", { name: /^See link/ }).click();
  await expect(field(page)).toHaveValue(`${site}/fivecrowns/shared/new1`);

  await press(page, "Stop sharing");
  await expect(dialog(page).getByRole("status")).toHaveText("Sharing is off. The old link no longer works.");
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeFocused();
  await expect(row(page, "fc-1")).not.toContainText("SHARED");
  await press(page, "Make a link");
  await expect(field(page)).toHaveValue(`${site}/fivecrowns/shared/new2`);
});

test("games that cannot share have no button, and the others still do", async ({ page, context }) => {
  await signIn(context, ADA);
  const server = await games(page);
  await page.goto(`${accounts}/history`);
  await expect(row(page, "fc-1").getByRole("button")).toBeVisible();
  await expect.poll(() => server.lists.length).toBe(4);
  for (const ref of ["sk-1", "ra-1", "st-1"]) {
    await expect(row(page, ref).getByRole("link", { name: "Watch replay" })).toBeVisible();
    await expect(row(page, ref).getByRole("button")).toHaveCount(0);
  }
  await expect(row(page, "fc-none").getByRole("button")).toHaveCount(0);
  await expect(page.locator("#status")).toBeHidden();
  // Down when the list was asked for is not down forever. A game without the address is not asked again.
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect.poll(() => server.lists.filter(game => game === "rage").length).toBe(2);
  expect(server.lists.filter(game => game === "skyjo").length).toBe(1);
  await expect(row(page, "fc-2")).toContainText("SHARED");
});

test("one replay that cannot be shared, and a game that stops answering, are explained", async ({ page, context }) => {
  await signIn(context, ADA);
  const server = await games(page);
  await page.goto(`${accounts}/history`);
  await row(page, "fc-old").getByRole("button").click();
  await expect(dialog(page).getByRole("alert")).toHaveText("This game cannot be shared.");
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeHidden();
  await press(page, "Close");

  server.down = true;
  await row(page, "fc-1").getByRole("button").click();
  await expect(dialog(page).getByRole("alert")).toHaveText("The server cannot be reached. Check your connection and try again.");
  server.down = false;
  await press(page, "Try again");
  await press(page, "Make a link");
  await expect(field(page)).toHaveValue(/new1$/);
  // Signed out in another tab: say so instead of blaming the game.
  await page.keyboard.press("Escape");
  await context.clearCookies();
  await page.unroute(new RegExp(`^${site}/[a-z0-9]+/api/`));
  await page.route(/\/api\//, route => route.fulfill({ status: 404 }));
  await row(page, "fc-1").getByRole("button").click();
  await expect(dialog(page).getByRole("alert")).toHaveText("You are not signed in anymore. Sign in again to share this game.");
});

test("each account sees only its own links", async ({ page, context }) => {
  await signIn(context, BO);
  await games(page);
  await page.goto(`${accounts}/history`);
  await row(page, "fc-2").getByRole("button", { name: /^Share/ }).click();
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeVisible();
  await expect(page.locator("body")).not.toContainText("SHARED");
});

test("a page about one account never asks a game as another", async ({ page, context }) => {
  await signIn(context, ADA);
  const server = await games(page);
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: { id: BO, name: "Bo", kind: "full", flag: null, ratings: [] } }));
  const refused = page.waitForResponse(response => response.url().endsWith("/session/ensure") && response.request().postDataJSON().scope === "game");
  await page.goto(`${accounts}/history`);
  await refused;
  await expect(row(page, "fc-1")).toBeVisible();
  await page.waitForTimeout(500);
  expect(server.tokens).toEqual([]);
  await expect(row(page, "fc-1").getByRole("button")).toHaveCount(0);
});

for (const who of ["guest", "nobody"]) {
  test(`${who} has no history, so no game is asked`, async ({ page, context }) => {
    if (who === "guest") await signIn(context, ADA);
    const server = await games(page, "guest");
    await page.goto(`${accounts}/history`);
    await expect(page.getByRole("heading", { name: who === "guest" ? "Save your account to keep a history" : "Sign in to see your history" })).toBeVisible();
    expect(server.lists).toEqual([]);
  });
}

test("recent games on the front page can be shared too", async ({ page, context }) => {
  await signIn(context, ADA);
  await games(page, "full", GAMES.slice(0, 3));
  await page.goto(site);
  await row(page, "fc-1").getByRole("button", { name: /^Share/ }).click();
  await press(page, "Make a link");
  await expect(field(page)).toHaveValue(/new1$/);
  // Coming back from another app draws the list again.
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.waitForTimeout(300);
  await page.keyboard.press("Escape");
  await expect(row(page, "fc-1").getByRole("button", { name: /^See link/ })).toBeFocused();
});

test("copying and the share sheet run within the tap", async ({ page, context }) => {
  await signIn(context, ADA);
  await page.addInitScript(() => {
    const done = (window as any).done = [] as unknown[];
    const active = () => navigator.userActivation?.isActive ?? true;
    const matches = window.matchMedia.bind(window);
    window.matchMedia = query => query === "(pointer: coarse)" ? { matches: true } as MediaQueryList : matches(query);
    navigator.share = async data => { done.push(["share", data!.url, data!.title, active()]); };
    Object.defineProperty(navigator, "clipboard", { value: { writeText: async (text: string) => { done.push(["copy", text, active()]); } } });
  });
  await games(page);
  await page.goto(`${accounts}/history`);
  await row(page, "fc-2").getByRole("button").click();
  await press(page, "Send link");
  await press(page, "Copy link");
  await expect(dialog(page).getByRole("status")).toHaveText("Link copied.");
  const url = `${site}/fivecrowns/shared/first`;
  expect(await page.evaluate(() => (window as any).done)).toEqual([["share", url, "Five Crowns replay", true], ["copy", url, true]]);
});

test("sharing fits the smallest phone, light and dark", async ({ page, context }) => {
  await signIn(context, ADA);
  await games(page);
  await page.goto(`${accounts}/history`);
  const fits = async (name: string) => {
    for (const colorScheme of ["light", "dark"] as const) {
      for (const [width, height] of [[320, 568], [390, 844]]) {
        await page.emulateMedia({ colorScheme });
        await page.setViewportSize({ width, height });
        await row(page, "fc-1").evaluate(node => node.scrollIntoView());
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        const small = await page.locator(".replay-actions button, dialog[open] button:visible, dialog[open] input:visible").evaluateAll(controls =>
          controls.map(control => control.getBoundingClientRect()).filter(box => box.height < 43.5 || box.left < 0 || box.right > innerWidth).length);
        expect(small).toBe(0);
        if (process.env.ACCOUNTS_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/${name}-${width}-${colorScheme}-${test.info().project.name}.png` });
      }
    }
  };
  await expect(row(page, "fc-2")).toContainText("SHARED");
  await fits("share-list");
  await row(page, "fc-1").getByRole("button").click();
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeVisible();
  await fits("share-before");
  await press(page, "Make a link");
  await expect(field(page)).toBeVisible();
  await fits("share-link");
});

test("the dialog does not scroll sideways with text twice the size", async ({ page, context }) => {
  await signIn(context, ADA);
  await games(page);
  await page.setViewportSize({ width: 320, height: 568 });
  await page.goto(`${accounts}/history`);
  await page.addStyleTag({ content: "html { font-size: 200% !important; }" });
  const fits = async (name: string) => {
    const [content, box] = await page.locator("dialog[open]").evaluate(node => [node.scrollWidth, node.clientWidth]);
    expect(content).toBeLessThanOrEqual(box);
    const close = (await dialog(page).getByRole("button", { name: "Close" }).boundingBox())!;
    expect(close.width).toBeGreaterThanOrEqual(43.5);
    expect(close.x + close.width).toBeLessThanOrEqual(320);
    if (process.env.ACCOUNTS_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/${name}-${test.info().project.name}.png` });
  };
  await row(page, "fc-1").getByRole("button").click();
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeVisible();
  await fits("large-before");
  await press(page, "Make a link");
  await expect(field(page)).toBeVisible();
  await fits("large-link");
});

test("the page's shortcuts do not see keys pressed in the dialog", async ({ page, context }) => {
  await signIn(context, ADA);
  await games(page);
  await page.goto(`${accounts}/history`);
  await page.evaluate(() => {
    const seen = (window as any).seen = [] as string[];
    for (const type of ["keydown", "keyup"]) {
      window.addEventListener(type, event => seen.push((event as KeyboardEvent).key));
      document.addEventListener(type, event => seen.push((event as KeyboardEvent).key), true);
    }
  });
  const seen = () => page.evaluate(() => (window as any).seen.splice(0));
  await row(page, "fc-2").getByRole("button").click();
  await field(page).focus();
  for (const key of ["ArrowLeft", "ArrowRight", "Home", "Space"]) await page.keyboard.press(key);
  // Plain text takes no focus, so these keys go to the page.
  await dialog(page).getByText("Anyone with the link").click();
  await page.keyboard.press("ArrowRight");
  expect(await seen()).toEqual([]);

  // Safari leaves buttons out of the Tab order unless the person turns that on.
  if (test.info().project.name !== "webkit") {
    await field(page).focus();
    await page.keyboard.press("Tab");
    await expect(dialog(page).getByRole("button", { name: "Copy link" })).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await expect(field(page)).toBeFocused();
  }
  await dialog(page).getByRole("button", { name: "Stop sharing" }).focus();
  await page.keyboard.press("Enter");
  await expect(dialog(page).getByRole("button", { name: "Make a link" })).toBeFocused();
  expect(await seen()).toEqual([]);
  await page.keyboard.press("Escape");
  await expect(dialog(page)).toHaveCount(0);
  await seen();
  await page.keyboard.press("ArrowRight");
  expect(await seen()).toContain("ArrowRight");
});

test("the dialog says what each game reveals", async ({ page, context }) => {
  await signIn(context, ADA);
  await games(page, "full", [entry("pandemic", "Pandemic", "pa-1"), entry("flip7", "Flip 7", "f7-1")]);
  await page.goto(`${accounts}/history`);
  await row(page, "pa-1").getByRole("button").click();
  await expect(dialog(page)).toContainText("Anyone with the link can watch this whole game and see every card, with your name but nobody else’s.");
  await page.keyboard.press("Escape");
  await row(page, "f7-1").getByRole("button").click();
  await expect(dialog(page)).toContainText("Anyone with the link can watch this whole game, with your name but nobody else’s. It also gives away the order of the deck.");
});
