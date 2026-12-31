import { expect, test, type BrowserContext, type Page } from "@playwright/test";
export const site = "https://games.danteb.test";
export const accounts = `${site}/accounts`;
export const backend = `http://localhost:${process.env.ACCOUNTS_MOCK_PORT ?? "4310"}`;
export const metrics = async () => (await fetch(`${backend}/metrics`)).json();

/** Keep a real HTTPS origin in the browser while serving all I/O from the local mock. */
export async function install(context: BrowserContext) {
  await fetch(`${backend}/reset`);
  await context.route(`${site}/**`, async route => {
    const url = new URL(route.request().url());
    const headers = await route.request().allHeaders();
    // WebKit's intercepted request omits network-added Cookie headers. Use its
    // actual cookie jar for these same-site requests when forwarding the mock.
    if (!headers.cookie) {
      const cookies = await context.cookies(url.href);
      if (cookies.length) headers.cookie = cookies.map(cookie => `${cookie.name}=${cookie.value}`).join("; ");
    }
    if (url.pathname === "/accounts/v1/events") {
      return route.fulfill({ contentType: "text/event-stream", body: "id: 1\nevent: your_turn\ndata: {\"match\":\"test\"}\n\n" });
    }
    const response = await fetch(`${backend}${url.pathname}${url.search}`, {
      method: route.request().method(), headers,
      ...(route.request().postData() ? { body: route.request().postData() } : {})
    });
    // The test may have ended.
    await route.fulfill({ status: response.status, headers: Object.fromEntries(response.headers), body: Buffer.from(await response.arrayBuffer()) }).catch(() => {});
  });
}
export const asGuest = (context: BrowserContext) =>
  context.addCookies([{ name: "__Host-acct_guest", value: "guest-1", url: site, httpOnly: true, secure: true, sameSite: "Lax" }]);

export const shot = async (page: Page, name: string) => {
  if (!process.env.ACCOUNTS_SCREENSHOT_DIR) return;
  for (const [size, width, height] of [["desktop", 1280, 900], ["phone", 390, 844]] as const) {
    await page.setViewportSize({ width, height });
    await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/${name}-${size}-${test.info().project.name}.png`, fullPage: true });
  }
};
export const claims = (token: string) => JSON.parse(Buffer.from(token.split(".")[1], "base64url").toString());

/** Opens a game's page with a client on `window.client`. */
export async function openGame(page: Page, game: string, options: Record<string, unknown> = {}, path = "") {
  await page.goto(`${site}/${game}/${path}`);
  await page.evaluate(async ({ game, options }) => {
    const { AccountsClient, registerAccountHeader } = await import(`${location.origin}/accounts/dist/index.js`);
    registerAccountHeader();
    const client = (window as any).client = new AccountsClient({ game, ...options });
    const header = document.createElement("accounts-header") as any;
    header.client = client;
    document.body.append(header);
    await client.start();
  }, { game, options });
}
export const state = (page: Page) => page.evaluate(() => (window as any).client.getState());
export const token = (page: Page, scope: string) => page.evaluate(async scope => {
  try { return { token: await (window as any).client.getToken(scope) }; } catch (error: any) { return { code: error.code }; }
}, scope);
export const hasSession = async (context: BrowserContext) => (await context.cookies(site)).some(cookie => cookie.name.startsWith("__Host-acct"));
export { expect, test };
export type { BrowserContext, Page };
