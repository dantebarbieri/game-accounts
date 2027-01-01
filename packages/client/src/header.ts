import type { AccountsClient } from "./index.js";
import { formatAccountSymbol } from "./symbol.js";

/** The application owns this client, including start() and destroy(). */
export interface AccountHeaderElement extends HTMLElement {
  client: AccountsClient | null;
}

/**
 * Register once in the browser; importing and calling this during SSR is safe.
 * The default element is <accounts-header>.
 */
export function registerAccountHeader(tagName = "accounts-header"): CustomElementConstructor | undefined {
  if (typeof customElements === "undefined" || typeof HTMLElement === "undefined") return undefined;
  const registered = customElements.get(tagName);
  if (registered) return registered;

  class AccountHeader extends HTMLElement implements AccountHeaderElement {
    private accounts: AccountsClient | null = null;
    private unsubscribe?: () => void;
    private revision = 0;
    private busy?: "guest" | "logout";
    private feedback = "";
    private readonly avatar = this.node("span");
    private readonly nameLabel = this.node("span");
    private readonly kindLabel = this.node("span");
    private readonly signIn = this.node("a");
    private readonly guest = this.node("button");
    private readonly save = this.node("a");
    private readonly settings = this.node("a");
    private readonly signOut = this.node("button");
    private readonly retry = this.node("button");
    private readonly statusLabel = this.node("span");

    constructor() {
      super();
      const root = this.attachShadow({ mode: "open" });
      const style = this.node("style");
      style.textContent = `
        :host { display: block; color-scheme: light dark; font: 400 .875rem/1.4 system-ui, sans-serif;
          color: #172033; --account-header-surface: #f3f5f8; --account-header-accent: #174eae; }
        [hidden] { display: none !important; }
        section { display: flex; flex-wrap: wrap; align-items: center; gap: .25rem .75rem;
          padding: .25rem .75rem; border-radius: .5rem; background: var(--account-header-surface); }
        .avatar { font-size: 1.65rem; }
        .identity { display: flex; flex-direction: column; min-width: 0; max-width: 18rem; }
        .name { font-weight: 650; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
        .kind { font-size: .75rem; }
        nav { display: flex; flex-wrap: wrap; align-items: center; gap: .25rem .75rem; }
        a, button { display: inline-flex; align-items: center; justify-content: center; box-sizing: border-box;
          min-height: 44px; font: inherit; color: var(--account-header-accent); }
        a { text-underline-offset: .15em; }
        button, .primary { padding: .4rem .65rem; border: 1px solid currentColor;
          border-radius: .35rem; background: transparent; cursor: pointer; text-decoration: none; }
        button:disabled { cursor: wait; opacity: .65; }
        a:focus-visible, button:focus-visible { outline: 3px solid currentColor; outline-offset: 3px; }
        .status { flex-basis: 100%; }
        .status:empty { display: none; }
        @media (prefers-color-scheme: dark) {
          :host { color: #edf2fa; --account-header-surface: #202938; --account-header-accent: #a8caff; }
        }
      `;
      const section = this.node("section");
      section.setAttribute("aria-label", "Account");
      this.avatar.className = "avatar";
      this.avatar.setAttribute("aria-hidden", "true");
      const identity = this.node("span");
      identity.className = "identity";
      this.nameLabel.className = "name";
      this.kindLabel.className = "kind";
      identity.append(this.nameLabel, this.kindLabel);
      const actions = this.node("nav");
      actions.setAttribute("aria-label", "Account actions");
      this.signIn.textContent = "Sign in";
      this.save.textContent = "Save account";
      this.signIn.className = this.save.className = "primary";
      this.settings.textContent = "Account settings";
      // A page can change its address without changing the account, and these links return to it.
      for (const link of [this.signIn, this.save]) {
        for (const use of ["pointerenter", "pointerdown", "focus", "contextmenu", "click"]) link.addEventListener(use, () => this.updateLinks());
      }
      this.guest.type = this.signOut.type = this.retry.type = "button";
      this.guest.textContent = "Continue as guest";
      this.signOut.textContent = "Sign out";
      this.retry.textContent = "Try again";
      this.guest.addEventListener("click", () => { void this.run("guest", client => client.continueAsGuest(), "Could not continue as a guest. Please try again."); });
      this.signOut.addEventListener("click", () => { void this.run("logout", client => client.logout(), "Could not sign out. Please try again."); });
      this.retry.addEventListener("click", () => { void this.accounts?.start(); });
      this.statusLabel.className = "status";
      this.statusLabel.setAttribute("role", "status");
      this.statusLabel.setAttribute("aria-live", "polite");
      this.statusLabel.setAttribute("aria-atomic", "true");
      actions.append(this.save, this.signIn, this.guest, this.settings, this.signOut, this.retry);
      section.append(this.avatar, identity, actions, this.statusLabel);
      root.append(style, section);
      this.render();
    }

    get client(): AccountsClient | null { return this.accounts; }
    set client(client: AccountsClient | null) {
      if (client === this.accounts) return;
      this.detach();
      this.accounts = client;
      if (this.isConnected) this.listen();
      this.render();
    }

    connectedCallback() {
      this.listen();
      this.render();
    }

    disconnectedCallback() { this.detach(); }

    private node<K extends keyof HTMLElementTagNameMap>(tag: K): HTMLElementTagNameMap[K] {
      return this.ownerDocument.createElement(tag);
    }

    private listen() {
      if (this.unsubscribe || !this.accounts) return;
      this.unsubscribe = this.accounts.subscribe(() => {
        this.feedback = "";
        this.render();
      });
    }

    private detach() {
      this.unsubscribe?.();
      this.unsubscribe = undefined;
      this.revision++;
      this.busy = undefined;
      this.feedback = "";
    }

    private async run(action: "guest" | "logout", operation: (client: AccountsClient) => Promise<void>, failure: string) {
      const client = this.accounts;
      if (!client || this.busy) return;
      const revision = this.revision;
      this.busy = action;
      this.feedback = "";
      this.render();
      try {
        await operation(client);
      } catch {
        if (revision === this.revision) this.feedback = failure;
      } finally {
        if (revision === this.revision) {
          this.busy = undefined;
          this.render();
        }
      }
    }

    private updateLinks() {
      if (this.accounts) {
        this.signIn.href = this.accounts.loginUrl("login");
        this.save.href = this.accounts.loginUrl("upgrade");
        this.settings.href = this.accounts.settingsUrl();
      } else {
        for (const link of [this.signIn, this.save, this.settings]) link.removeAttribute("href");
      }
    }

    private render() {
      const state = this.accounts?.getState();
      const account = state?.account;
      const guest = account?.kind === "guest";
      const canSave = guest || account?.kind === "legacy_unclaimed";
      this.avatar.textContent = formatAccountSymbol(account?.flag);
      this.nameLabel.textContent = account?.name ?? "Account";
      this.nameLabel.title = account?.name ?? "";
      this.kindLabel.textContent = account
        ? ({ guest: "Guest account", full: "Saved account", bot: "Bot account", legacy_unclaimed: "Unclaimed account" })[account.kind]
        : state?.status === "ready" ? "Not signed in" : "Not connected";
      this.signIn.hidden = !this.accounts || (!!account && !canSave);
      this.save.hidden = !this.accounts || !canSave;
      this.guest.hidden = !!account || state?.status !== "ready";
      this.settings.hidden = !account;
      this.signOut.hidden = !account;
      this.guest.disabled = this.signOut.disabled = !!this.busy;
      this.signOut.textContent = this.busy === "logout" ? "Signing out…" : "Sign out";
      this.retry.hidden = state?.status !== "unavailable";
      this.updateLinks();
      this.statusLabel.textContent = this.feedback || (state?.status === "unavailable"
        ? "Accounts is unavailable right now. You can still play."
        : state?.status === "connecting" ? "Connecting account…" : "");
    }
  }

  customElements.define(tagName, AccountHeader);
  return AccountHeader;
}
