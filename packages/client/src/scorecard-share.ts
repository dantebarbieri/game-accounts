/**
 * Links to games scored by hand: docs/manual-games.md. A view-only link shows the scorecard to
 * anyone. A claim link lets each player pick their seat and keep the game in their history.
 */
import { AccountsError, accountErrorMessage, fetchJson } from "./errors.js";
import { copyLink, hasShareSheet, openShareSheet } from "./replay-share.js";
import { showShareDialog } from "./share-dialog.js";

export interface ScorecardSharing {
  /** The view-only link, or null while this player is not sharing. */
  url: string | null;
  /** Null for anyone but the person who kept score. */
  claim: {
    /** Only in the answer that makes the link. Accounts cannot show it again. */
    url: string | null;
    /** Null while there is no working link. */
    expires_at: string | null;
    /** The names still to be claimed. */
    open_seats: string[];
  } | null;
}
/** What a view-only link shows. The sharer is the only person named. */
export interface SharedScorecard {
  game: string; game_name: string; ended_at: string; score_order: "asc" | "desc";
  shared_by: { name: string; seat_id: string | null };
  manual: { players: { seatId: string; name: string }[]; rounds: Record<string, unknown>[]; details?: Record<string, unknown> | null };
}

/** Opens a view-only link, without an account. Rejects with code `share_link_invalid` once it is off. */
export function sharedScorecard(token: string): Promise<SharedScorecard> {
  return fetchJson("/accounts/v1/manual-shares/open", {
    method: "POST", credentials: "omit", cache: "no-store",
    headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token })
  }) as Promise<SharedScorecard>;
}

export interface ScorecardShareOptions {
  /** The game's history id. */
  historyId: string;
  /** What the share sheet calls the link, such as "Skyjo scorecard". */
  title: string;
  /** Asks Accounts as the signed-in account. */
  request: (path: string, body?: object, method?: string) => Promise<unknown>;
  /** Called with the view-only link whenever it is known or changes. */
  onChange?: (link: string | null) => void;
  /** Gets the focus when the dialog closes. */
  opener?: HTMLElement | null;
}

const date = (iso: string) => new Date(iso).toLocaleDateString(undefined, { dateStyle: "medium" });

/** The dialog behind "Share" on a scorecard. Resolves once it is closed. */
export function openScorecardShareDialog({ historyId, title, request, onChange, opener }: ScorecardShareOptions): Promise<void> {
  const make = <K extends keyof HTMLElementTagNameMap>(tag: K, props: object = {}, ...children: Node[]): HTMLElementTagNameMap[K] => {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...children);
    return node;
  };
  const button = (textContent: string, onclick: () => void, className = "") => make("button", { type: "button", textContent, onclick, className });
  const path = `/v1/me/history/${encodeURIComponent(historyId)}/share`;
  const sheet = hasShareSheet();
  let state: ScorecardSharing | undefined;
  let claimUrl: string | null = null;

  const heading = make("h2", { id: "title", textContent: "Share scorecard", tabIndex: -1, autofocus: true });
  const close = button("✕", () => dialog.close(), "close");
  close.setAttribute("aria-label", "Close");
  const status = make("p"), problem = make("p");
  status.setAttribute("role", "status");
  problem.setAttribute("role", "alert");

  /** One kind of link: what it does, a button to make it, and then the link. */
  const part = (kind: "view" | "claim", name: string, about: string, label: string) => {
    const field = make("input", { readOnly: true, onfocus: () => field.setSelectionRange(0, field.value.length) });
    // Both run straight from the tap, because iPhones refuse them after any waiting.
    const copy = async () => {
      problem.textContent = "";
      status.textContent = await copyLink(field.value, field) ? "Link copied." : "The link is selected, so you can copy it yourself.";
    };
    const send = async () => {
      problem.textContent = "";
      if (!await openShareSheet(field.value, title)) await copy();
    };
    const sendButton = button("Send link", () => void send(), "main");
    const copyButton = button("Copy link", () => void copy(), sheet ? "" : "main");
    sendButton.hidden = !sheet;
    const start = button("", () => void change(kind, "POST"), "main");
    const stop = button(kind === "view" ? "Stop sharing" : "Turn off the link", () => void change(kind, "DELETE"));
    const note = make("p", { className: "note" });
    const linked = make("div", {}, make("label", { textContent: label }, field), make("div", { className: "row" }, sendButton, copyButton));
    const section = make("section", {}, make("h3", { textContent: name }), make("p", { textContent: about }), linked, note, make("div", { className: "row" }, start, stop));
    return { section, field, linked, note, start, stop, next: sheet ? sendButton : copyButton };
  };
  const view = part("view", "Just to look",
    "Anyone with the link can see every round, with your name but nobody else’s. They cannot claim a seat.", "Link to look at the scorecard");
  const claim = part("claim", "For the players",
    "Send this to everyone who played. They see the players’ names, pick their own, and keep the game in their history. They need a saved account.", "Link for the players");
  const parts = { view, claim };
  const again = button("Try again", () => void check());
  const retry = make("div", { className: "row" }, again);
  const dialog = make("dialog", {},
    make("div", { className: "bar" }, heading, close), view.section, claim.section, retry, status, problem);
  dialog.setAttribute("aria-labelledby", "title");

  const render = () => {
    view.section.hidden = !state;
    claim.section.hidden = !state?.claim;
    retry.hidden = !!state || !problem.textContent;
    if (!state) return;
    view.linked.hidden = view.stop.hidden = !state.url;
    view.field.value = state.url ?? "";
    view.start.hidden = !!state.url;
    view.start.textContent = "Make a link";
    view.note.textContent = state.url ? "The link works until you stop sharing." : "";
    if (!state.claim) return;
    const { expires_at, open_seats } = state.claim, open = open_seats.length > 0;
    if (!expires_at) claimUrl = null;
    claim.linked.hidden = !claimUrl;
    claim.field.value = claimUrl ?? "";
    claim.start.hidden = !open || !!claimUrl;
    claim.start.textContent = expires_at ? "Make a new link" : "Make a link";
    claim.stop.hidden = !expires_at;
    claim.note.textContent = !open ? "Every seat has its player."
      : `${expires_at ? claimUrl ? `The link works until ${date(expires_at)}. Copy it now: it is not shown again. `
        : `You made a link that works until ${date(expires_at)}. A new one replaces it. ` : ""}Still to claim: ${open_seats.join(", ")}.`;
  };
  const learn = (now: unknown) => {
    const next = now as ScorecardSharing, changed = !state || state.url !== next.url;
    state = next;
    if (next.claim?.url) claimUrl = next.claim.url;
    render();
    if (changed) onChange?.(next.url);
  };
  const explain = (error: unknown) => error instanceof AccountsError || typeof (error as { code?: unknown } | null)?.code === "string"
    ? accountErrorMessage(error) : "Sharing did not work. Please try again.";
  const check = async () => {
    problem.textContent = "";
    status.textContent = "Checking…";
    render();
    try { learn(await request(path)); } catch (error) { problem.textContent = explain(error); }
    status.textContent = "";
    render();
  };
  const change = async (kind: "view" | "claim", method: "POST" | "DELETE") => {
    const { start, stop, next } = parts[kind], pressed = method === "POST" ? start : stop;
    status.textContent = problem.textContent = "";
    pressed.disabled = true;
    try {
      if (method === "DELETE" && kind === "claim") claimUrl = null;
      learn(method === "POST" ? await request(path, { kind }, "POST") : await request(`${path}?kind=${kind}`, undefined, "DELETE"));
      status.textContent = method === "POST" ? "The link is ready." : "The link is off and no longer works.";
    } catch (error) {
      problem.textContent = explain(error);
    } finally {
      pressed.disabled = false;
      // The button just pressed may be gone.
      if (dialog.open) (pressed.hidden ? method === "POST" ? next : start.hidden ? heading : start : pressed).focus();
    }
  };

  const closed = showShareDialog(dialog, opener);
  void check();
  return closed;
}
