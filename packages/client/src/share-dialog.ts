import {
  copyLink, hasShareSheet, openShareSheet, replayLink, ReplayShareError, type ReplayLink
} from "./replay-share.js";

export interface ShareDialogOptions {
  /** The game's registry id, such as `skyjo`. */
  game: string;
  localRef: string;
  /** What the share sheet calls the link, such as "Skyjo replay". */
  title: string;
  /** A token for this game. With `force`, a new one. Rejects with code `signed_out` when nobody is signed in. */
  getToken: (force?: boolean) => Promise<string>;
  /** The link, if the page knows it. It is shown at once, and still checked. */
  link?: ReplayLink;
  /** Whether the player is a guest, who can lose access to the account. */
  guest?: boolean;
  /** Called whenever the link turns out to be, or becomes, something else. `undefined`: this game cannot be shared. */
  onChange?: (link: ReplayLink | undefined) => void;
  /** Gets the focus when the dialog closes. */
  opener?: HTMLElement | null;
}

/** What nobody else saw during the game, where it is not a hand of cards. */
const HIDDEN: Record<string, string> = { pandemic: "card", sorry: "card", stratego: "piece" };
const revealed = (game: string) => game === "flip7"
  // Every card is dealt face up, but the replay has the seed, and so the cards nobody drew.
  ? "Anyone with the link can watch this whole game, with your name but nobody else’s. It also shows which cards nobody drew."
  : `Anyone with the link can watch this whole game and see every ${HIDDEN[game] ?? "hand"}, with your name but nobody else’s.`;
const SIGNED_OUT = "You are not signed in anymore. Sign in again to share this game.";
const codeOf = (error: unknown) => (error as { code?: unknown } | null)?.code;

/** Colors come from `--share-*` on the page, for games with their own dark theme. */
export const STYLE = `
  :host { --surface: var(--share-surface, #fff); --text: var(--share-text, #172033); --muted: var(--share-muted, #53647d);
    --line: var(--share-line, #c3cddb); --accent: var(--share-accent, #174eae); --on-accent: var(--share-on-accent, #fff);
    --error: var(--share-error, #a52735); }
  @media (prefers-color-scheme: dark) {
    :host { --surface: var(--share-surface, #202938); --text: var(--share-text, #edf2fa); --muted: var(--share-muted, #a9b5cb);
      --line: var(--share-line, #4a5870); --accent: var(--share-accent, #a8caff); --on-accent: var(--share-on-accent, #10203a);
      --error: var(--share-error, #ffacb4); }
  }
  *, ::before, ::after { box-sizing: border-box; }
  [hidden] { display: none !important; }
  dialog { width: min(30rem, calc(100% - 24px)); max-height: calc(100dvh - 24px); overflow: auto; overflow-wrap: anywhere; margin: auto; padding: min(1.25rem, 6vw);
    border: 1px solid var(--line); border-radius: 1rem; background: var(--surface); color: var(--text);
    font: 400 1rem/1.5 var(--share-font, system-ui, sans-serif); text-align: start; }
  dialog::backdrop { background: #0009; }
  .bar { display: flex; align-items: center; justify-content: space-between; gap: min(1rem, 3vw); }
  h2 { margin: 0; font-size: 1.2rem; line-height: 1.3; outline: none; }
  p { margin: .75rem 0 0; }
  label { display: block; margin-top: 1rem; font-size: .875rem; font-weight: 600; }
  input { display: block; width: 100%; min-height: 2.75rem; margin-top: .375rem; padding: .5rem .75rem; font: inherit; font-size: 1rem; font-weight: 400;
    border: 1px solid var(--line); border-radius: .5rem; background: transparent; color: inherit; }
  button { min-height: 2.75rem; min-width: 2.75rem; padding: .5rem 1rem; font: inherit; font-size: .95rem; font-weight: 600; cursor: pointer;
    border: 1px solid var(--line); border-radius: .5rem; background: transparent; color: inherit; }
  button.main { border-color: var(--accent); background: var(--accent); color: var(--on-accent); }
  button:disabled { opacity: .6; cursor: wait; }
  :is(button, input):focus-visible { outline: 3px solid var(--accent); outline-offset: 2px; }
  .close { flex-shrink: 0; min-width: 44px; padding: 0; border-color: transparent; }
  .row { display: flex; flex-wrap: wrap; gap: .5rem; margin-top: .75rem; }
  .row > button { flex: 1 1 auto; }
  .stop { margin-top: 1rem; padding-top: .25rem; border-top: 1px solid var(--line); }
  .stop p { color: var(--muted); font-size: .875rem; }
  .stop button { margin-top: .75rem; }
  section { margin-top: 1rem; padding-top: 1rem; border-top: 1px solid var(--line); }
  section > p { margin-top: .375rem; font-size: .9rem; }
  .note { color: var(--muted); }
  .note:empty { display: none; }
  h3 { margin: 0; font-size: 1rem; }
  [role=status], [role=alert] { font-size: .9rem; }
  :is([role=status], [role=alert]):empty { margin: 0; }
  [role=alert] { color: var(--error); }
`;

/**
 * The dialog behind "Share replay", for every game and the history page: it says what is
 * revealed, then makes, sends, copies or stops the player's link. Resolves once it is closed.
 */
export function openShareDialog(options: ShareDialogOptions): Promise<void> {
  const { game, localRef, getToken, onChange } = options;
  const make = <K extends keyof HTMLElementTagNameMap>(tag: K, props: object = {}, ...children: Node[]): HTMLElementTagNameMap[K] => {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...children);
    return node;
  };
  const button = (textContent: string, onclick: () => void, className = "") => make("button", { type: "button", textContent, onclick, className });

  /** `null`: not shared. `undefined`: cannot be, or not known yet. */
  let link = options.link;
  let state: "checking" | "failed" | "known" = link ? "known" : "checking";
  let request = 0;
  const sheet = hasShareSheet();

  // Both run straight from the tap, because iPhones refuse them after any waiting.
  const copy = async (url: string) => {
    problem.textContent = "";
    status.textContent = await copyLink(url, field) ? "Link copied." : "The link is selected, so you can copy it yourself.";
  };
  const send = async (url: string) => {
    problem.textContent = "";
    if (!await openShareSheet(url, options.title)) await copy(url);
  };

  const heading = make("h2", { id: "title", textContent: "Share replay", tabIndex: -1, autofocus: true });
  const close = button("✕", () => dialog.close(), "close");
  close.setAttribute("aria-label", "Close");
  const field = make("input", { readOnly: true, onfocus: () => field.setSelectionRange(0, field.value.length) });
  const sendButton = button("Send link", () => { if (link) void send(link); }, "main");
  const copyButton = button("Copy link", () => { if (link) void copy(link); }, sheet ? "" : "main");
  const stop = button("Stop sharing", () => void change("DELETE"));
  const start = button("Make a link", () => void change("POST"), "main");
  const again = button("Try again", () => void check());
  sendButton.hidden = !sheet;
  const linked = make("div", {},
    make("label", { textContent: "Link to this game" }, field),
    make("div", { className: "row" }, sendButton, copyButton),
    make("div", { className: "stop" },
      make("p", { textContent: `The link works until you stop sharing.${options.guest
        ? " You are a guest, so only this browser can stop it. Save your account to do that anywhere." : ""}` }),
      stop));
  const first = make("div", { className: "row" }, start, again);
  const status = make("p"), problem = make("p");
  status.setAttribute("role", "status");
  problem.setAttribute("role", "alert");
  const dialog = make("dialog", {},
    make("div", { className: "bar" }, heading, close),
    make("p", { id: "about", textContent: revealed(game) }),
    linked, first, status, problem);
  dialog.setAttribute("aria-labelledby", "title");
  dialog.setAttribute("aria-describedby", "about");

  const render = () => {
    linked.hidden = !link;
    if (link) field.value = link;
    start.hidden = state !== "known" || link !== null;
    again.hidden = state !== "failed";
    first.hidden = start.hidden && again.hidden;
  };
  const learn = (now: ReplayLink | undefined) => {
    const changed = state !== "known" || now !== link;
    link = now;
    state = "known";
    if (now === undefined) problem.textContent = "This game cannot be shared.";
    render();
    if (changed) onChange?.(now);
  };
  const explain = (error: unknown) => codeOf(error) === "signed_out" ? SIGNED_OUT
    : error instanceof ReplayShareError || typeof codeOf(error) === "string" ? (error as Error).message
      : "Sharing did not work. Please try again.";

  /** Asks the game, once more with a new token if it did not accept this one or could not check it. */
  const ask = async (method: "GET" | "POST" | "DELETE") => {
    const once = async (force: boolean) => replayLink({ game, localRef, method, token: await getToken(force) });
    const answer = await once(false).catch(async (error: unknown) => {
      const refused = error instanceof ReplayShareError ? error.status : 0;
      if (refused !== 401 && refused !== 503) throw error;
      if (refused === 503) await new Promise(resolve => setTimeout(resolve, 1000));
      return once(true);
    });
    // A game says the same to someone whose session has ended.
    if (answer === undefined) await getToken(true);
    return answer;
  };
  const check = async () => {
    const mine = ++request;
    problem.textContent = "";
    if (!link) {
      state = "checking";
      status.textContent = "Checking…";
      if (again.matches(":focus")) heading.focus();
    }
    render();
    try {
      const now = await ask("GET");
      if (mine !== request) return;
      if (status.textContent === "Checking…") status.textContent = "";
      if (link && !now && linked.matches(":focus-within")) heading.focus();
      if (link && now === null) status.textContent = "This game is not shared anymore. The old link no longer works.";
      learn(now);
    } catch (error) {
      if (mine !== request) return;
      if (!link) { state = "failed"; status.textContent = ""; }
      problem.textContent = explain(error);
      render();
    }
  };
  const change = async (method: "POST" | "DELETE") => {
    const mine = ++request, pressed = method === "POST" ? start : stop;
    status.textContent = problem.textContent = "";
    pressed.disabled = true;
    try {
      const now = await ask(method);
      if (mine !== request) return;
      learn(now);
      if (now !== undefined) status.textContent = now ? "The link is ready." : "Sharing is off. The old link no longer works.";
    } catch (error) {
      if (mine === request) problem.textContent = explain(error);
    } finally {
      pressed.disabled = false;
      // The button just pressed may be gone, and the next one is what they came for.
      if (mine === request && dialog.open) (link === undefined ? heading : link ? method === "DELETE" ? stop : sheet ? sendButton : copyButton : start).focus();
    }
  };

  const closed = showShareDialog(dialog, options.opener).then(() => { request++; });
  render();
  void check();
  return closed;
}

/** Shows a dialog above the page, apart from its styles and shortcuts. Resolves once it is closed. */
export function showShareDialog(dialog: HTMLDialogElement, opener?: HTMLElement | null): Promise<void> {
  const host = document.createElement("div");
  host.attachShadow({ mode: "open" }).append(Object.assign(document.createElement("style"), { textContent: STYLE }), dialog);
  document.body.append(host);
  // A click on the dialog itself, and not on something in it, is on its padding or outside.
  dialog.addEventListener("click", event => {
    const box = dialog.getBoundingClientRect();
    const inside = event.clientX >= box.left && event.clientX <= box.right && event.clientY >= box.top && event.clientY <= box.bottom;
    // Enter and the space bar click at 0,0.
    if (event.target === dialog && !inside) dialog.close();
  });
  const leave = () => dialog.close();
  window.addEventListener("popstate", leave);
  // The page's own shortcuts must not see keys meant for the dialog. From in here they seem to
  // come from no text field, and after a click on plain text they come from the page itself.
  // What the browser does with a key, such as Escape and Tab, does not depend on this.
  const keys = ["keydown", "keypress", "keyup"];
  const keep = (event: Event) => { if (dialog.open) event.stopImmediatePropagation(); };
  for (const key of keys) window.addEventListener(key, keep, true);
  return new Promise(resolve => {
    dialog.addEventListener("close", () => {
      window.removeEventListener("popstate", leave);
      for (const key of keys) window.removeEventListener(key, keep, true);
      host.remove();
      opener?.focus();
      resolve();
    });
    dialog.showModal();
  });
}
