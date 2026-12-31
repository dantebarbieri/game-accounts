// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AccountsClient, AccountState } from "../src/index.js";
import { registerAccountHeader, type AccountHeaderElement } from "../src/header.js";

registerAccountHeader();

function client(initial: Partial<AccountState> = {}) {
  let state: AccountState = {
    status: "ready", account: { id: "guest-1", name: "Player", kind: "guest", flag: "US" },
    games: [], matchmaking: null, ...initial
  };
  const listeners = new Set<() => void>();
  const mock = {
    getState: () => state,
    subscribe: vi.fn((listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    }),
    loginUrl: vi.fn((op: string) => `https://accounts.example/login?op=${op}`),
    settingsUrl: vi.fn(() => "https://accounts.example/settings"),
    logout: vi.fn(() => Promise.resolve()),
    continueAsGuest: vi.fn(() => Promise.resolve()),
    start: vi.fn(() => Promise.resolve()),
    destroy: vi.fn()
  };
  return {
    mock, listeners, instance: mock as unknown as AccountsClient,
    update(patch: Partial<AccountState>) {
      state = { ...state, ...patch };
      listeners.forEach(listener => listener());
    }
  };
}

function mount(accounts = client()) {
  const element = document.createElement("accounts-header") as AccountHeaderElement;
  element.client = accounts.instance;
  document.body.append(element);
  return { element, root: element.shadowRoot!, accounts };
}

function link(root: ShadowRoot, text: string) {
  return [...root.querySelectorAll("a")].find(element => element.textContent === text)!;
}

function button(root: ShadowRoot, text: string) {
  return [...root.querySelectorAll("button")].find(element => element.textContent === text)!;
}

afterEach(() => {
  document.body.replaceChildren();
});

describe("account header", () => {
  it("renders a guest with first-party save and existing-account sign-in links", () => {
    const { root, accounts } = mount();
    expect(root.querySelector(".avatar")?.textContent).toBe("🇺🇸");
    expect(root.querySelector(".name")?.textContent).toBe("Player");
    expect(root.querySelector(".kind")?.textContent).toBe("Guest account");
    expect(link(root, "Save account").hidden).toBe(false);
    expect(link(root, "Save account").href).toBe("https://accounts.example/login?op=upgrade");
    expect(link(root, "Sign in").hidden).toBe(false);
    expect(link(root, "Sign in").href).toBe("https://accounts.example/login?op=login");
    expect(link(root, "Account settings").href).toBe("https://accounts.example/settings");
    expect(button(root, "Sign out").hidden).toBe(false);
    expect(accounts.mock.start).not.toHaveBeenCalled();
    expect(button(root, "Continue as guest").hidden).toBe(true);
  });

  it("offers sign-in, then a guest, to someone signed out", async () => {
    const { root, accounts } = mount(client({ account: null }));
    const visible = [...root.querySelectorAll<HTMLElement>("nav > *")].filter(element => !element.hidden);
    expect(visible.map(element => element.textContent)).toEqual(["Sign in", "Continue as guest"]);
    expect(root.querySelector(".kind")?.textContent).toBe("Not signed in");
    expect(accounts.mock.continueAsGuest).not.toHaveBeenCalled();
    accounts.mock.continueAsGuest.mockRejectedValueOnce(new Error("private diagnostic"));
    const guest = button(root, "Continue as guest");
    guest.click(); guest.click();
    expect(accounts.mock.continueAsGuest).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(guest.disabled).toBe(false));
    expect(root.querySelector("[role=status]")?.textContent).toBe("Could not continue as a guest. Please try again.");
  });

  it("reacts to saved profiles without replacing focused controls or interpreting profile HTML", () => {
    const { root, accounts } = mount();
    const settings = link(root, "Account settings");
    settings.focus();
    accounts.update({
      account: { id: "saved-1", kind: "full", name: "<img src=x onerror=alert(1)>", flag: "<script>bad()</script>" }
    });
    expect(root.querySelector(".kind")?.textContent).toBe("Saved account");
    expect(root.querySelector(".name")?.textContent).toBe("<img src=x onerror=alert(1)>");
    expect(root.querySelector(".avatar")?.textContent).toBe("<script>bad()</script>");
    expect(root.querySelector("img, script")).toBeNull();
    expect(link(root, "Save account").hidden).toBe(true);
    expect(link(root, "Sign in").hidden).toBe(true);
    expect(root.activeElement).toBe(settings);
    expect(root.querySelector("[role=status]")?.getAttribute("aria-live")).toBe("polite");
  });

  it("unsubscribes on replacement and removal, reconnects once, and never destroys supplied clients", () => {
    const first = client(), second = client({ status: "idle", account: null });
    const { element, root } = mount(first);
    expect(first.listeners.size).toBe(1);
    element.client = first.instance;
    expect(first.mock.subscribe).toHaveBeenCalledTimes(1);
    element.client = second.instance;
    expect(first.listeners.size).toBe(0);
    expect(second.listeners.size).toBe(1);
    expect(root.querySelector(".kind")?.textContent).toBe("Not connected");
    element.remove();
    expect(second.listeners.size).toBe(0);
    document.body.append(element);
    expect(second.listeners.size).toBe(1);
    element.client = null;
    expect(second.listeners.size).toBe(0);
    expect(link(root, "Sign in").hasAttribute("href")).toBe(false);
    expect(first.mock.destroy).not.toHaveBeenCalled();
    expect(second.mock.destroy).not.toHaveBeenCalled();
  });

  it("returns to the page being shown when a link is used, not when it was drawn", () => {
    const { root, accounts } = mount();
    let page = "/skyjo/";
    accounts.mock.loginUrl.mockImplementation((op: string) => `https://accounts.example/login?op=${op}&return_to=${page}`);
    const uses = ["pointerenter", "pointerdown", "focus", "contextmenu", "click"];
    for (const [text, op] of [["Sign in", "login"], ["Save account", "upgrade"]]) {
      const target = link(root, text);
      target.addEventListener("click", event => event.preventDefault());
      for (const use of uses) {
        page = `/skyjo/rooms/${use}`;
        target.dispatchEvent(new Event(use, { cancelable: true }));
        expect(target.href, use).toBe(`https://accounts.example/login?op=${op}&return_to=${page}`);
      }
    }
  });

  it("retries only from a click while accounts is unavailable", () => {
    const { root, accounts } = mount(client({ status: "unavailable", account: null, error: "private diagnostic" }));
    const retry = button(root, "Try again");
    expect(retry.hidden).toBe(false);
    expect(button(root, "Continue as guest").hidden).toBe(true);
    expect(root.textContent).not.toContain("private diagnostic");
    expect(accounts.mock.start).not.toHaveBeenCalled();
    retry.click();
    expect(accounts.mock.start).toHaveBeenCalledTimes(1);
    accounts.update({ status: "ready" });
    expect(retry.hidden).toBe(true);
  });

  it("disables duplicate sign out and reports a recoverable failure", async () => {
    const { root, accounts } = mount();
    let reject!: (error: Error) => void;
    accounts.mock.logout.mockImplementation(() => new Promise<void>((_, fail) => { reject = fail; }));
    const signOut = button(root, "Sign out");
    signOut.click();
    expect(signOut.disabled).toBe(true);
    signOut.click();
    expect(accounts.mock.logout).toHaveBeenCalledTimes(1);
    reject(new Error("private diagnostic"));
    await vi.waitFor(() => expect(signOut.disabled).toBe(false));
    expect(root.querySelector("[role=status]")?.textContent).toBe("Could not sign out. Please try again.");
  });

  it("shows nobody signed in after signing out", async () => {
    const accounts = client({ account: { id: "saved-1", name: "Saved player", kind: "full" } });
    const { root } = mount(accounts);
    accounts.mock.logout.mockImplementation(async () => accounts.update({ account: null }));
    button(root, "Sign out").click();
    await vi.waitFor(() => expect(link(root, "Sign in").hidden).toBe(false));
    expect(accounts.mock.logout).toHaveBeenCalledTimes(1);
    expect(root.textContent).not.toContain("Saved player");
    expect(button(root, "Sign out").hidden).toBe(true);
  });

  it("does not apply an old client's pending sign-out result to a replacement", async () => {
    const { element, root, accounts } = mount();
    let reject!: (error: Error) => void;
    accounts.mock.logout.mockImplementation(() => new Promise<void>((_, fail) => { reject = fail; }));
    button(root, "Sign out").click();
    element.client = client({ account: null }).instance;
    reject(new Error("old sign out"));
    await Promise.resolve();
    await Promise.resolve();
    expect(root.querySelector("[role=status]")?.textContent).toBe("");
  });

  it("supports connected assignment, idle/connecting state and idempotent registration", () => {
    const { element, root } = mount();
    element.client = null;
    const pending = client({ status: "connecting", account: null });
    element.client = pending.instance;
    expect(root.querySelector("[role=status]")?.textContent).toBe("Connecting account…");
    expect(button(root, "Sign out").hidden).toBe(true);
    expect(button(root, "Try again").hidden).toBe(true);
    pending.update({ status: "idle" });
    expect(root.querySelector("[role=status]")?.textContent).toBe("");
    expect(registerAccountHeader()).toBe(customElements.get("accounts-header"));
  });
});
