import { accounts, claims, expect, hasSession, install, metrics, shot, site, test, type BrowserContext, type Page } from "./site.js";

test.beforeEach(({ context }) => install(context));

const TOKEN = "claim-token-0123456789abcdefghijklmnopqrstuv";
const signIn = (context: BrowserContext, id: string) =>
  context.addCookies([{ name: "__Host-acct_guest", value: id, url: site, httpOnly: true, secure: true, sameSite: "Lax" }]);
const offer = (reason: string | null = null) => ({
  game: "skyjo", game_name: "Skyjo", kind: "manual", verified: false, ended_at: "2026-12-01T19:00:00Z",
  score_order: "asc", rounds: 7, recorded_by: { name: "Dante" }, seat_id: "s2",
  players: [
    { seat_id: "s1", name: "Dante", total: 87, place: 2, claimed: true },
    { seat_id: "s2", name: "Bo", total: 41, place: 1, claimed: false },
    { seat_id: "s3", name: "<b>Cy</b>", total: 120, place: 3, claimed: false }
  ],
  winners: ["s2"], your_seat: null, can_claim: reason === null, reason
});
const manualItem = {
  id: "h-manual", game: "skyjo", game_name: "Skyjo", local_ref: "m-1", ended_at: "2026-12-01T19:00:00Z", result: "win", end: "completed",
  game_end: "completed", place: 1, score: 41, scores: { total: 41 }, score_order: "asc", rated: false, duration_secs: 3600, variant: "",
  facets: { mode: "manual" }, seat: 1, source: "manual", recorded_by: { id: "dante", name: "Dante" },
  players: [{ seat: 0, kind: "full", name: "Dante" }, { seat: 1, kind: "full", name: "Bo" }, { seat: 2, kind: "anonymous", name: "Cy" }],
  replay_url: null, replay: { available: false }
};

/** A stateful stand-in for the manual-claim API. Every request URL is recorded. */
async function server(page: Page, kind: "full" | "guest") {
  const state = { live: new Set([TOKEN]), claimed: false, urls: [] as string[], bodies: [] as string[] };
  page.on("request", request => { state.urls.push(request.url()); if (request.postData()) state.bodies.push(`${request.url()} ${request.postData()}`); });
  await page.route(`${accounts}/v1/me`, route => route.fulfill({ json: { id: claims(route.request().headers().authorization).sub, name: kind === "full" ? "Bo" : "Guest-test", kind, flag: null, ratings: [] } }));
  await page.route(`${accounts}/v1/me/history/filters`, route => route.fulfill({ json: { games: [], opponents: [], difficulties: [], bot_strategies: [], facets: [], scores: [] } }));
  await page.route(`${accounts}/v1/me/history?*`, route => route.fulfill({ json: { items: state.claimed ? [manualItem] : [], next_cursor: null } }));
  await page.route(`${accounts}/v1/manual-claims/*`, route => {
    const request = route.request(), { token } = request.postDataJSON();
    expect(request.headers().authorization).toMatch(/^Bearer /);
    if (!state.live.has(token)) return route.fulfill({ status: 404, json: { error: "claim_link_invalid" } });
    if (request.url().endsWith("/check")) return route.fulfill({ json: offer(kind === "full" ? null : "full_account_required") });
    if (kind !== "full") return route.fulfill({ status: 403, json: { error: "full_account_required" } });
    state.live.delete(token); state.claimed = true;
    return route.fulfill({ json: { history_id: "h-manual", seat_id: "s2", history_url: "/accounts/history" } });
  });
  return state;
}

test("signed out: offers sign-in, creates no guest and keeps the token out of every request", async ({ page, context }) => {
  const state = await server(page, "full");
  await page.goto(`${accounts}/manual/claim#${TOKEN}`);
  await expect(page.getByRole("heading", { name: "Add this game to your history" })).toBeVisible();
  const login = page.getByRole("link", { name: "Sign in", exact: true }).last();
  await expect(login).toHaveAttribute("href", "/accounts/login?op=login&return_to=%2Faccounts%2Fmanual%2Fclaim");
  await expect(page.getByRole("link", { name: "Create an account" })).toBeVisible();
  await expect(page.getByRole("button", { name: /guest/i })).toHaveCount(0);
  // The fragment is gone from the address bar and waits in this tab only.
  expect(new URL(page.url()).hash).toBe("");
  expect(await page.evaluate(() => sessionStorage.getItem("accounts:manual-claim"))).toBe(TOKEN);
  expect(await page.evaluate(() => localStorage.length)).toBe(0);
  expect((await metrics()).guest).toBe(0);
  expect(await hasSession(context)).toBe(false);
  expect(state.urls.some(url => url.includes(TOKEN))).toBe(false);
  expect(state.bodies.some(body => body.includes(TOKEN))).toBe(false);
  await shot(page, "manual-claim-signed-out");
});

test("signed in: shows the sheet, claims the seat and lists it in history as manual", async ({ page, context }) => {
  await signIn(context, "bo");
  const state = await server(page, "full");
  await page.goto(`${accounts}/manual/claim#${TOKEN}`);
  await expect(page.getByRole("heading", { name: "Were you Bo?" })).toBeVisible();
  await expect(page.locator("#manual-game-title")).toContainText("Skyjo");
  await expect(page.locator("#manual-recorded")).toHaveText("Recorded by Dante · 7 rounds · lower is better");
  const rows = page.locator("#manual-players li");
  await expect(rows).toHaveText(["1. Bo (this link)41", "2. Dante · claimed87", "3. <b>Cy</b>120"]);
  await expect(page.locator("#manual-players b")).toHaveCount(0);
  await shot(page, "manual-claim-offer");
  await page.getByRole("button", { name: "I was Bo: add it to my history" }).click();
  await expect(page.locator("#status")).toContainText("The game is in your history, marked Manual.");
  await expect(page.getByRole("heading", { name: "Added to your history" })).toBeVisible();
  expect(await page.evaluate(() => sessionStorage.getItem("accounts:manual-claim"))).toBeNull();
  expect(state.urls.some(url => url.includes(TOKEN))).toBe(false);

  await page.getByRole("link", { name: "See your history" }).click();
  const row = page.locator("#game-h-manual");
  await expect(row).toContainText("MANUAL");
  await expect(row).toContainText("Recorded by Dante");
  await expect(row).toContainText("Scored by hand · no replay");
  await expect(row.getByRole("button", { name: "Remove from my history" })).toBeVisible();
  await expect(row.getByRole("link")).toHaveCount(0);
  await shot(page, "manual-history-row");

  // The same link again: used up.
  await page.goto(`${accounts}/manual/claim#${TOKEN}`);
  await expect(page.getByRole("heading", { name: "This link cannot be used" })).toBeVisible();
  await expect(page.locator("#status")).toContainText("This link has expired, was already used, or was turned off.");
  await expect(page.getByRole("button", { name: /add it to my history/ })).toBeHidden();
});

test("a revoked link says so", async ({ page, context }) => {
  await signIn(context, "bo");
  const state = await server(page, "full");
  state.live.clear();
  await page.goto(`${accounts}/manual/claim#${TOKEN}`);
  await expect(page.getByRole("heading", { name: "This link cannot be used" })).toBeVisible();
  await expect(page.locator("#status")).toContainText("Ask whoever kept score for a new one.");
  expect(await page.evaluate(() => sessionStorage.getItem("accounts:manual-claim"))).toBeNull();
  await shot(page, "manual-claim-invalid");
});

test("a guest is asked to save the account first", async ({ page, context }) => {
  await signIn(context, "guest-1");
  await server(page, "guest");
  await page.goto(`${accounts}/manual/claim#${TOKEN}`);
  await expect(page.locator("#manual-reason")).toContainText("You are playing as the guest Guest-test. Save it as an account first");
  await expect(page.getByRole("link", { name: "Save your account" })).toHaveAttribute("href", "/accounts/login?op=upgrade&return_to=%2Faccounts%2Fmanual%2Fclaim");
  await expect(page.getByRole("button", { name: /add it to my history/ })).toBeHidden();
  await shot(page, "manual-claim-guest");
});
