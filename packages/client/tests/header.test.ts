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
    openPopup: vi.fn((): Window | null => null),
    start: vi.fn(),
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
    expect(accounts.mock.openPopup).not.toHaveBeenCalled();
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
    const first = client(), second = client({ account: null });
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

  it("opens recovery only synchronously from an explicit unavailable-session click", () => {
    const { root, accounts } = mount(client({ status: "unavailable", error: "private diagnostic" }));
    const recovery = button(root, "Connect account");
    expect(recovery.hidden).toBe(false);
    expect(accounts.mock.openPopup).not.toHaveBeenCalled();
    let handlingClick = true;
    accounts.mock.openPopup.mockImplementation(() => {
      expect(handlingClick).toBe(true);
      return null;
    });
    recovery.click();
    handlingClick = false;
    expect(accounts.mock.openPopup).toHaveBeenCalledTimes(1);
    expect(root.querySelector("[role=status]")?.textContent).toContain("Popup blocked");
    expect(root.textContent).not.toContain("private diagnostic");
    accounts.update({ status: "ready" });
    expect(recovery.hidden).toBe(true);
    recovery.click();
    expect(accounts.mock.openPopup).toHaveBeenCalledTimes(1);
  });

  it("shows successful-popup guidance and catches popup failures without auto-retrying", () => {
    const { root, accounts } = mount(client({ status: "unavailable" }));
    accounts.mock.openPopup.mockReturnValue(window);
    button(root, "Connect account").click();
    expect(root.querySelector("[role=status]")?.textContent).toContain("Complete account connection");
    accounts.mock.openPopup.mockImplementation(() => { throw new Error("private diagnostic"); });
    button(root, "Connect account").click();
    expect(root.querySelector("[role=status]")?.textContent).toContain("Could not open");
    expect(accounts.mock.openPopup).toHaveBeenCalledTimes(2);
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

  it("uses the supplied client's sign-out flow and renders the resulting guest", async () => {
    const accounts = client({ account: { id: "saved-1", name: "Saved player", kind: "full" } });
    const { root } = mount(accounts);
    accounts.mock.logout.mockImplementation(async () => {
      accounts.update({ account: { id: "guest-2", name: "New guest", kind: "guest" } });
    });
    button(root, "Sign out").click();
    await vi.waitFor(() => expect(button(root, "Sign out").disabled).toBe(false));
    expect(accounts.mock.logout).toHaveBeenCalledTimes(1);
    expect(root.querySelector(".name")?.textContent).toBe("New guest");
    expect(root.querySelector(".kind")?.textContent).toBe("Guest account");
    expect(link(root, "Save account").hidden).toBe(false);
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
    expect(button(root, "Connect account").hidden).toBe(true);
    pending.update({ status: "idle" });
    expect(root.querySelector("[role=status]")?.textContent).toBe("");
    expect(registerAccountHeader()).toBe(customElements.get("accounts-header"));
  });
});
