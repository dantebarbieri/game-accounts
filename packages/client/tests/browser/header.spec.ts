import { expect, install, openGame, shot, test } from "./site.js";

test.beforeEach(({ context }) => install(context));

const accountOf = (kind: string) => ({ id: "a", name: "Maximiliana Featherstonehaugh", kind, flag: "US" });
const people = {
  "signed-out": [{ status: "ready", account: null }, ["Sign in", "Continue as guest"]],
  guest: [{ status: "ready", account: accountOf("guest") }, ["Save account", "Sign in", "Account settings", "Sign out"]],
  "signed-in": [{ status: "ready", account: accountOf("full") }, ["Account settings", "Sign out"]],
  unavailable: [{ status: "unavailable", account: null }, ["Sign in", "Try again"]]
} as const;

for (const [who, [state, names]] of Object.entries(people)) {
  test(`the header's links and buttons are easy to tap: ${who}`, async ({ page }) => {
    await openGame(page, "skyjo");
    await page.addStyleTag({ content: "body { margin: 0; }" });
    await page.evaluate(state => {
      const header = document.querySelector("accounts-header") as any;
      header.client = { getState: () => state, subscribe: () => () => {}, loginUrl: () => "/login", settingsUrl: () => "/settings" };
    }, state);
    const header = page.locator("accounts-header");
    const height = async () => (await header.boundingBox())!.height;
    for (const text of ["100%", "200%"]) {
      await page.evaluate(size => { document.documentElement.style.fontSize = size; }, text);
      for (const width of [320, 390, 1280]) {
        await page.setViewportSize({ width, height: 700 });
        const controls = await header.locator("a:visible, button:visible").evaluateAll(nodes => nodes.map(node => {
          const { width, height, left, right } = node.getBoundingClientRect();
          return { name: node.textContent, width, height, left, right };
        }));
        expect(controls.map(control => control.name)).toEqual(names);
        for (const control of controls) {
          const at = `${control.name} at ${width}, ${text}`;
          expect(control.height, at).toBeGreaterThanOrEqual(43.9);
          expect(control.width, at).toBeGreaterThanOrEqual(43.9);
          expect(control.left, at).toBeGreaterThanOrEqual(0);
          expect(control.right, at).toBeLessThanOrEqual(width);
          if (text === "100%") expect(control.height, at).toBeLessThan(45);
        }
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
        // One line of targets and a little room. Anything more pushes the games down.
        if (width === 1280 && text === "100%" && who !== "unavailable") expect(await height()).toBeLessThanOrEqual(53);
      }
      if (text === "200%") {
        await page.setViewportSize({ width: 320, height: 700 });
        if (process.env.ACCOUNTS_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/header-${who}-large-${test.info().project.name}.png` });
      } else {
        await shot(page, `header-${who}`);
        await page.setViewportSize({ width: 320, height: 300 });
        if (process.env.ACCOUNTS_SCREENSHOT_DIR) await page.screenshot({ path: `${process.env.ACCOUNTS_SCREENSHOT_DIR}/header-${who}-small-${test.info().project.name}.png` });
      }
    }
  });
}
