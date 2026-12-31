import { accounts, asGuest, expect, hasSession, install, metrics, shot, site, test } from "./site.js";
test.beforeEach(({ context }) => install(context));
test.afterEach(({ context }) => context.unrouteAll({ behavior: "ignoreErrors" }));

test("no page creates an account, and each puts signing in first", async ({ page, context }) => {
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  for (const [path, name] of [["/", "home"], ["/accounts/settings", "settings"], ["/accounts/history", "history"]]) {
    await page.goto(site + path);
    const card = page.locator("[data-signed-out]:visible");
    await expect(card.locator("a, button")).toHaveText(["Sign in", "Continue as guest", "Create a new account"]);
    await expect(card.getByRole("link", { name: "Sign in" })).toHaveClass(/primary/);
    await expect(page.locator("#nav-account")).toHaveText("Sign in");
    await expect(page.locator("[data-signed-in]:visible, #home-player:visible")).toHaveCount(0);
    await expect(page.getByRole("status")).toHaveCount(0);
    await shot(page, `signed-out-${name}`);
    await page.setViewportSize({ width: 320, height: 700 });
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(320);
  }
  await page.goto(`${accounts}/profiles/00000000-0000-4000-8000-000000000003`);
  await expect(page.locator("#public-ratings")).toContainText("1540");
  await page.goto(`${accounts}/login`);
  await expect(page.locator("#login-as-guest")).toBeVisible();
  await page.goto(`${accounts}/claim/skyjo`);
  await expect(page.locator("#claim")).toBeVisible();
  expect(errors).toEqual([]);
  expect((await metrics()).guest).toBe(0);
  expect(await hasSession(context)).toBe(false);
});
test("the sign-in page separates signing in, a new account and a guest", async ({ page }) => {
  const starts: unknown[] = [];
  await page.route(`${accounts}/v1/config`, async route => route.fulfill({ json: { providers: ["github"], game_options: [{ id: "skyjo", name: "Skyjo", url: `${site}/skyjo` }] } }));
  await page.route(/\/accounts\/v1\/auth\/(passkeys\/\w+\/start|flows)$/, route => {
    starts.push(route.request().postDataJSON());
    return route.fulfill({ status: 400, json: { error: "invalid_passkey" } });
  });
  await page.goto(`${accounts}/login?return_to=${encodeURIComponent("/skyjo/rooms/ABC?watch=1")}`);
  const cards = page.locator(".login-choices > .card:visible");
  await expect(cards.locator("h2")).toHaveText(["I already have an account", "I'm new here", "Just playing for now?"]);
  await expect(page.locator(".login-choices .primary:visible")).toHaveText(["Sign in with a passkey"]);
  await expect(page.locator("#return-game")).toHaveAttribute("href", "/skyjo/rooms/ABC?watch=1");
  await shot(page, "login");
  const return_to = "/skyjo/rooms/ABC?watch=1";
  for (const name of ["Sign in with a passkey", "Sign in with GitHub", "Create a new account with a passkey", "Create with GitHub"]) {
    const before = starts.length;
    await page.getByRole("button", { name, exact: true }).click();
    await expect.poll(() => starts.length).toBe(before + 1);
    await expect(page.getByRole("button", { name, exact: true })).toBeEnabled();
  }
  expect(starts).toEqual([{ op: "login", return_to }, { op: "login", provider: "github", return_to }, { op: "signup", return_to }, { op: "signup", provider: "github", return_to }]);
  await page.goto(`${accounts}/login?op=signup`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Create a new account");
  await expect(cards.locator("h2").first()).toHaveText("I'm new here");
  await expect(page.locator(".login-choices .primary:visible")).toHaveText(["Create a new account with a passkey"]);
});
test("a guest is told what signing in leaves behind", async ({ page, context }) => {
  await asGuest(context);
  await page.goto(`${accounts}/login`);
  await expect(page.locator("#login-identity")).toHaveText("You are playing as the guest Guest-test. Signing in leaves that guest behind, and does not add it to your account.");
  await expect(page.locator(".login-choices > .card:visible h2")).toHaveText(["I already have an account", "Keep this guest"]);
  await shot(page, "login-guest");
  await page.goto(`${accounts}/login?op=upgrade`);
  await expect(page.locator(".login-choices > .card:visible h2")).toHaveText(["Keep this guest", "I already have an account"]);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Save your account");
});
test("continuing as a guest returns to the game, and signing out leaves nobody signed in", async ({ page, context }) => {
  await page.goto(`${accounts}/login?return_to=/skyjo/`);
  await page.getByRole("button", { name: "Continue as guest" }).click();
  await expect(page).toHaveURL(`${site}/skyjo/`);
  expect((await metrics()).guest).toBe(1);
  await page.goto(`${accounts}/settings`);
  await expect(page.locator("#identity")).toHaveText("Guest-test");
  const other = await context.newPage();
  await other.goto(site);
  await expect(other.locator("#home-name")).toHaveText("Playing as Guest-test");
  await page.getByRole("button", { name: "Sign out", exact: true }).click();
  await expect(page).toHaveURL(`${accounts}/login`);
  await expect(page.locator("#login-signup")).toBeVisible();
  await expect(other.locator("[data-signed-out]:visible")).toBeVisible();
  expect((await metrics()).guest).toBe(1);
});
test("the return address cannot leave the site or reach other pages", async ({ page }) => {
  for (const value of ["https://evil.test/", "//evil.test/skyjo/", "/\\evil.test", "javascript:alert(1)", "/skyjo/../accounts/admin", "/unknown/", "/skyjo", "/skyjo/#x", "/accounts/recover", "\t//evil.test"]) {
    await page.goto(`${accounts}/login?return_to=${encodeURIComponent(value)}`);
    await expect(page.locator("#login-as-guest")).toBeVisible();
    await expect(page.locator("#return-game")).toBeHidden();
    await page.getByRole("button", { name: "Continue as guest" }).click();
    await expect(page, value).toHaveURL(`${site}/`);
    await expect(page.locator("#home-name")).toBeVisible();
    await page.context().clearCookies();
  }
});
test("signed-out visitors can send a party link and are asked to sign in for friends", async ({ page }) => {
  await page.goto(site);
  await page.getByRole("button", { name: "Play Skyjo with friends" }).click();
  await expect(page.getByRole("button", { name: "Find a match" })).toBeHidden();
  await page.getByRole("button", { name: "Get a link to send" }).click();
  const url = `${site}/skyjo/party/00000000-0000-4000-8000-0000000000aa`;
  await expect(page.locator("#together-url")).toHaveValue(url);
  await expect(page.locator("#together-open")).toHaveAttribute("href", url);
  const friend = "/?friend=00000000-0000-4000-8000-000000000003";
  await page.goto(site + friend);
  await expect(page.locator("#friend-link-title")).toHaveText("Sign in to add Player as a friend");
  await expect(page.getByRole("button", { name: "Add friend" })).toBeHidden();
  await expect(page.locator("#friend-link-login")).toHaveAttribute("href", `/accounts/login?return_to=${encodeURIComponent(friend)}`);
  expect((await metrics()).guest).toBe(0);
});
test("a recovery link names its account and never sends the token in an address", async ({ page, context }) => {
  await asGuest(context);
  const addresses: string[] = [], sent: unknown[] = [];
  page.on("request", request => addresses.push(request.url(), request.headers().referer ?? ""));
  await page.route(`${accounts}/v1/auth/recover/*`, route => {
    const body = route.request().postDataJSON();
    sent.push(body);
    if (body.token !== "good-token") return route.fulfill({ status: 400, json: { error: "recovery_link_invalid" } });
    return route.request().url().endsWith("/check") ? route.fulfill({ json: { name: "Ada" } }) : route.fulfill({ status: 400, json: { error: "invalid_passkey" } });
  });
  await page.goto(`${accounts}/recover#good-token`);
  await expect(page.locator("#recover-title")).toHaveText("This link is for Ada");
  await expect(page.locator("#recover-guest")).toContainText("leaves that guest behind");
  await shot(page, "recover");
  await page.getByRole("button", { name: "Add a passkey" }).click();
  await expect(page.getByRole("status")).toBeVisible();
  expect(sent).toEqual([{ token: "good-token" }, { token: "good-token" }]);
  expect(addresses.filter(url => new URL(url || site).href.split("#")[0].includes("good-token"))).toEqual([]);
  await page.evaluate(() => { location.hash = "used-token"; });
  await expect(page.locator("#recover-title")).toHaveText("This link cannot be used");
  await expect(page.getByRole("status")).toContainText("Ask for a new link");
  await expect(page.getByRole("button", { name: "Add a passkey" })).toBeHidden();
});
