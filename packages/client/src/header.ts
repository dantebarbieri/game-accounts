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
    private signingOut = false;
    private feedback = "";
    private readonly avatar = this.node("span");
    private readonly nameLabel = this.node("span");
    private readonly kindLabel = this.node("span");
    private readonly signIn = this.node("a");
    private readonly save = this.node("a");
    private readonly settings = this.node("a");
    private readonly signOut = this.node("button");
    private readonly recover = this.node("button");
    private readonly statusLabel = this.node("span");

    constructor() {
      super();
      const root = this.attachShadow({ mode: "open" });
      const style = this.node("style");
      style.textContent = `
        :host { display: block; color-scheme: light dark; font: 400 .875rem/1.4 system-ui, sans-serif;
          color: #172033; --account-header-surface: #f3f5f8; --account-header-accent: #174eae; }
        [hidden] { display: none !important; }
        section { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem .75rem;
          padding: .5rem .75rem; border-radius: .5rem; background: var(--account-header-surface); }
        .avatar { font-size: 1.65rem; }
        .identity { display: flex; flex-direction: column; min-width: 0; max-width: 18rem; }
        .name { font-weight: 650; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
        .kind { font-size: .75rem; }
        nav { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem .75rem; }
        a, button { font: inherit; color: var(--account-header-accent); }
        a { text-underline-offset: .15em; }
        button, .primary { display: inline-block; padding: .4rem .65rem; border: 1px solid currentColor;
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
      this.signOut.type = this.recover.type = "button";
      this.signOut.textContent = "Sign out";
      this.recover.textContent = "Connect account";
      this.signOut.addEventListener("click", () => { void this.logout(); });
      this.recover.addEventListener("click", () => {
        // Keep window.open inside the explicit user gesture, before any async work.
        if (!this.accounts || this.accounts.getState().status !== "unavailable") return;
        try {
          this.feedback = this.accounts.openPopup()
            ? "Complete account connection in the popup."
            : "Popup blocked. Allow popups or use Sign in to connect your account.";
        } catch {
          this.feedback = "Could not open account connection. Try Sign in instead.";
        }
        this.render();
      });
      this.statusLabel.className = "status";
      this.statusLabel.setAttribute("role", "status");
      this.statusLabel.setAttribute("aria-live", "polite");
      this.statusLabel.setAttribute("aria-atomic", "true");
      actions.append(this.save, this.signIn, this.settings, this.signOut, this.recover);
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
      this.signingOut = false;
      this.feedback = "";
    }

    private async logout() {
      const client = this.accounts;
      if (!client || this.signingOut) return;
      const revision = this.revision;
      this.signingOut = true;
      this.feedback = "";
      this.render();
      try {
        await client.logout();
      } catch {
        if (revision === this.revision) this.feedback = "Could not sign out. Please try again.";
      } finally {
        if (revision === this.revision) {
          this.signingOut = false;
          this.render();
        }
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
        : "Not connected";
      this.signIn.hidden = !this.accounts || (!!account && !canSave);
      this.save.hidden = !this.accounts || !canSave;
      this.settings.hidden = !this.accounts;
      this.signOut.hidden = !account;
      this.signOut.disabled = this.signingOut;
      this.signOut.textContent = this.signingOut ? "Signing out…" : "Sign out";
      this.recover.hidden = state?.status !== "unavailable";
      if (this.accounts) {
        this.signIn.href = this.accounts.loginUrl("login");
        this.save.href = this.accounts.loginUrl("upgrade");
        this.settings.href = this.accounts.settingsUrl();
      } else {
        for (const link of [this.signIn, this.save, this.settings]) link.removeAttribute("href");
      }
      this.statusLabel.textContent = this.feedback || (state?.status === "unavailable"
        ? "Account connection unavailable. Connect using a popup or visit account settings."
        : state?.status === "connecting" ? "Connecting account…" : "");
    }
  }

  customElements.define(tagName, AccountHeader);
  return AccountHeader;
}
