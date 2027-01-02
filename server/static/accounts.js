import { formatAccountSymbol } from "./symbol.js";
import { AccountsError, accountErrorMessage, fetchJson } from "./errors.js";
import { mountActivity, mountHistory } from "./history.js?v=2";
import { enableAlerts } from "./alerts.js";
import { mountPortal, renderGames } from "./portal.js";
import { createShares } from "./shares.js";
// The service serves everything but the portal under this path.
const BASE = "/accounts";
let token;
let currentAccount;
let profile;
let configuration;
let claimReady = false;
const status = document.getElementById("status");
const tell = (message, kind = "success") => { status.textContent = message; status.hidden = !message; status.dataset.kind = kind; };
const placeStatus = target => { target.closest("article")?.append(status); };
const report = error => {
  tell(accountErrorMessage(error), "error");
  document.getElementById("claim-hint").hidden = error.code !== "name_reserved_skyjo";
};
const PAGES = { "/": "home", "/accounts/settings": "settings", "/accounts/claim/skyjo": "claim", "/accounts/admin": "admin", "/accounts/history": "history", "/accounts/recover": "recover", "/accounts/manual/claim": "manual-claim" };
const activePage = PAGES[location.pathname] ?? (location.pathname.startsWith("/accounts/profiles/") ? "public-profile" : "login");
document.querySelectorAll("[data-page]").forEach(section => {
  section.hidden = section.dataset.page !== activePage;
});
document.title = { home: "Play", settings: "Your account", claim: "Claim your Skyjo account", login: "Sign in", recover: "Get back into your account", "manual-claim": "Add a game to your history", history: "Game history", "public-profile": "Player profile", admin: "Accounts administration" }[activePage] + " · danteb games";
document.querySelector(`.site-nav a[href="${location.pathname}"]`)?.setAttribute("aria-current", "page");
document.querySelectorAll('select[name="flag"] option').forEach(option => {
  if (option.value) option.textContent = formatAccountSymbol(option.value);
});
/** One at a time in every tab and game, so a late answer cannot bring back an old session. */
async function cookie(path, body = {}, method = "POST") {
  if (!navigator.locks) throw new AccountsError("locks_required");
  return navigator.locks.request("acct-session", () =>
    fetchJson(BASE + path, { method, credentials: "same-origin", redirect: "error", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal: AbortSignal.timeout(20_000) }));
}
/** Finds out who is signed in, without creating an account. */
async function session() {
  if (!token || token.expires_at * 1000 < Date.now() + 30_000) {
    const result = await cookie("/v1/session/ensure", { scope: "accounts" });
    token = result.account ? result : undefined;
  }
  return token;
}
/** Signed-out visitors ask without a token, and the server decides what they may see. */
async function bearer(path, body, method = "GET") {
  const current = await session();
  return fetchJson(BASE + path, { method, credentials: "omit", redirect: "error", headers: { ...(current ? { Authorization: `Bearer ${current.access_token}` } : {}), ...(body ? { "Content-Type": "application/json" } : {}) }, ...(body ? { body: JSON.stringify(body) } : {}) });
}
const gameTokens = new Map();
/** A token for one game's own server, which takes no other. Only for whoever this page is about. */
async function gameToken(game, force = false) {
  const held = gameTokens.get(game);
  if (!force && held && held.expires_at * 1000 > Date.now() + 30_000) return held.access_token;
  const result = await cookie("/v1/session/ensure", { game, scope: "game" });
  if (!result.account) throw new AccountsError("signed_out");
  if (result.account.id !== currentAccount?.id) throw new AccountsError("session_changed");
  gameTokens.set(game, result);
  return result.access_token;
}
const shares = createShares(gameToken, bearer);
function action(selector, callback) {
  document.querySelectorAll(selector).forEach(button => button.addEventListener("click", async event => {
    event.preventDefault(); button.disabled = true; tell("");
    placeStatus(button);
    try { await callback(button); } catch (error) { report(error); } finally { button.disabled = false; }
  }));
}
const encode = bytes => btoa(String.fromCharCode(...new Uint8Array(bytes))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const decode = value => Uint8Array.from(atob(value.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
function credentialJSON(value) {
  const response = value.response;
  return { id: value.id, rawId: encode(value.rawId), type: value.type, authenticatorAttachment: value.authenticatorAttachment, clientExtensionResults: value.getClientExtensionResults(),
    response: { clientDataJSON: encode(response.clientDataJSON), ...(response.attestationObject ? { attestationObject: encode(response.attestationObject), transports: response.getTransports?.() ?? [] } : {}),
      ...(response.authenticatorData ? { authenticatorData: encode(response.authenticatorData), signature: encode(response.signature), userHandle: response.userHandle ? encode(response.userHandle) : null } : {}) } };
}
/** The page to go to after signing in. The server checks it again. */
function returnTo() {
  const requested = new URLSearchParams(location.search).get("return_to");
  try {
    const url = new URL(requested, location.origin), [, game, ...rest] = url.pathname.split("/");
    if (url.href === location.origin + requested && !url.hash &&
        (["/", "/accounts/settings", "/accounts/history", "/accounts/manual/claim"].includes(url.pathname) || rest.length && isGame(game))) return requested;
  } catch { /* fall back below */ }
  return ["settings", "claim"].includes(activePage) ? "/accounts/settings" : "/";
}
const isGame = id => (configuration?.game_options ?? []).some(game => game.id === id);
action("[data-provider]", async button => {
  if (activePage === "claim" && !claimReady) throw new AccountsError("claim_first");
  await ready;
  const op = activePage === "login" && button.closest("#login-saved") ? "login" : attachOperation();
  const flow = await cookie("/v1/auth/flows", { op, provider: button.dataset.provider, return_to: returnTo() });
  const url = new URL(flow.url);
  if (url.protocol !== "https:" && !(location.hostname === "localhost" && url.hostname === "localhost")) throw new AccountsError("unsafe_redirect");
  location.assign(url.href);
});
/** What saving a new sign-in method means for whoever is here now. */
const attachOperation = () => activePage === "claim" ? "claim" : currentAccount?.kind === "guest" ? "upgrade" : currentAccount ? "link" : "signup";
async function passkey(register, recovery) {
  await ready;
  if (activePage === "claim" && !claimReady) throw new AccountsError("claim_first");
  if (!window.PublicKeyCredential) throw new AccountsError("passkey_unavailable");
  const kind = register ? "register" : "authenticate";
  const op = register ? attachOperation() : activePage === "settings" ? "reauth" : "login";
  const start = recovery
    ? await cookie("/v1/auth/recover/start", { token: recovery })
    : await cookie(`/v1/auth/passkeys/${kind}/start`, { op, return_to: returnTo() });
  const options = start.publicKey ?? start.public_key ?? start.options?.publicKey ?? start.options;
  options.challenge = decode(options.challenge);
  if (register) {
    options.user.id = decode(options.user.id);
    options.authenticatorSelection = { ...options.authenticatorSelection, userVerification: "required", residentKey: "required" };
    options.excludeCredentials?.forEach(value => { value.id = decode(value.id); });
  } else {
    options.userVerification = "required";
    options.allowCredentials?.forEach(value => { value.id = decode(value.id); });
  }
  const credential = await navigator.credentials[register ? "create" : "get"]({ publicKey: options });
  if (!credential) throw new AccountsError("passkey_canceled");
  await cookie(`/v1/auth/passkeys/${kind}/finish`, { id: start.id, credential: credentialJSON(credential), label: "Passkey" });
  token = undefined; invalidate();
  if (activePage !== "settings") {
    // Going back should not return to a used link or a finished sign-in.
    location.replace(recovery ? "/accounts/settings" : returnTo());
    return;
  }
  await loadAccount();
  await loadMethods();
  tell(register ? "Passkey saved. Your account is ready to use on your other devices." : "Identity verified. You can now update your sign-in methods.");
}
// Other tabs must not go on showing the previous account.
const sessions = new BroadcastChannel("accounts-session-invalidated");
sessions.addEventListener("message", () => location.reload());
window.addEventListener("pageshow", event => { if (event.persisted) location.reload(); });
function invalidate() { sessions.postMessage({ type: "clear" }); }
action("#passkey-login", () => passkey(false));
action("#recover", () => passkey(true, location.hash.slice(1)));
action("[data-guest]", async () => {
  await ready;
  await cookie("/v1/session/guest", { scope: "accounts" });
  invalidate();
  if (activePage === "login") location.replace(returnTo()); else location.reload();
});
action('[data-passkey="authenticate"]', () => passkey(false));
action('[data-passkey="register"]', () => passkey(true));
async function loadMethods() {
  const methods = await cookie("/v1/auth/methods/list");
  const list = document.getElementById("methods");
  list.replaceChildren();
  for (const method of methods.methods ?? methods) {
    const item = document.createElement("li"), remove = document.createElement("button");
    const details = document.createElement("div");
    details.className = "method-details";
    if (method.provider) {
      details.textContent = method.label ?? method.provider;
    } else {
      const form = document.createElement("form"), label = document.createElement("label"), nickname = document.createElement("input"), save = document.createElement("button");
      label.textContent = "Passkey nickname";
      nickname.value = method.label ?? "Passkey"; nickname.required = true; nickname.maxLength = 80;
      nickname.autocomplete = "off"; nickname.name = "label";
      label.append(nickname);
      save.textContent = "Save nickname"; save.type = "submit";
      const dates = document.createElement("p");
      dates.className = "small";
      const date = value => value && Number.isFinite(Date.parse(value))
        ? new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" }) : null;
      dates.textContent = `Added: ${date(method.created_at) ?? "date unavailable"} · Last used: ${date(method.last_used_at) ?? "not used yet"}`;
      form.append(label, dates, save); details.append(form);
      form.addEventListener("submit", async event => {
        event.preventDefault(); save.disabled = true; placeStatus(form); tell("");
        try {
          await cookie(`/v1/auth/passkeys/${encodeURIComponent(method.id ?? method.credential_id)}`, { label: nickname.value }, "PATCH");
          await loadMethods(); tell("Passkey nickname saved.");
        } catch (error) { report(error); } finally { save.disabled = false; }
      });
    }
    item.append(details);
    remove.textContent = "Remove";
    remove.className = "danger";
    remove.setAttribute("aria-label", `Remove ${method.label ?? method.provider ?? "passkey"}`);
    remove.addEventListener("click", async () => {
      remove.disabled = true;
      placeStatus(remove);
      try {
        const path = method.provider
          ? `/v1/auth/methods/${encodeURIComponent(method.provider)}/${encodeURIComponent(method.subject)}`
          : `/v1/auth/passkeys/${encodeURIComponent(method.id ?? method.credential_id)}`;
        await cookie(path, {}, "DELETE");
        await loadMethods(); tell("Login method removed.");
      } catch (error) { report(error); remove.disabled = false; }
    });
    item.append(remove); list.append(item);
  }
}
document.getElementById("profile")?.addEventListener("submit", async event => {
  event.preventDefault();
  placeStatus(event.target);
  const button = event.target.querySelector("button");
  button.disabled = true;
  document.getElementById("claim-hint").hidden = true;
  try {
    await ready;
    const values = Object.fromEntries(new FormData(event.target));
    const body = {};
    if (values.name !== profile.name) body.name = values.name;
    if (values.flag !== (profile.flag ?? "")) body.flag = values.flag;
    if (Object.keys(body).length) await bearer("/v1/me", body, "PATCH");
    token = undefined;
    await loadAccount(); invalidate(); tell("Profile saved.");
  } catch (error) { report(error); } finally { button.disabled = false; }
});
document.getElementById("claim")?.addEventListener("submit", async event => {
  event.preventDefault();
  placeStatus(event.target);
  try {
    claimReady = false;
    document.getElementById("claim-methods").disabled = true;
    const body = Object.fromEntries(new FormData(event.target));
    if (!body.name) delete body.name;
    try { await cookie("/v1/auth/claim/skyjo", { ...body, return_to: returnTo() }); }
    finally { event.target.elements.password.value = ""; }
    claimReady = true;
    document.getElementById("claim-methods").disabled = false;
    tell("Legacy account verified. Attach a new login method within 10 minutes. A method already used by another account cannot be moved.");
  } catch (error) { report(error); }
});
action("#logout", async () => { await cookie("/v1/session/logout"); invalidate(); location.assign("/accounts/login"); });
action("#logout-all", async () => { await cookie("/v1/auth/logout-all"); invalidate(); location.assign("/accounts/login"); });
action("#delete-account", async () => {
  if (!confirm("Permanently delete your account and credentials? Ongoing games will run out their clocks.")) return;
  await bearer("/v1/me", {}, "DELETE");
  token = undefined; invalidate();
  document.querySelector("main").prepend(status);
  await loadAccount();
  tell("Account deleted.");
});
action("#export", async () => {
  const data = await bearer("/v1/me/export");
  const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
  const a = document.createElement("a"); a.href = url; a.download = "accounts-export.json"; a.click(); setTimeout(() => URL.revokeObjectURL(url), 1000);
});
action("#push-enable", async () => {
  await ready;
  const config = configuration;
  if (!config.vapid_public_key) throw new AccountsError("push_unavailable");
  const games = [...document.querySelectorAll('#push-games input:checked')].map(input => input.value);
  const invites = document.getElementById("push-invites").checked;
  if (!games.length && !invites) throw new AccountsError("push_games_required");
  await enableAlerts(bearer, config.vapid_public_key, currentAccount, { games, invites });
  tell("Alerts are on for this device.");
});
action("#push-disable", async () => {
  const registration = await navigator.serviceWorker.getRegistration("/");
  const subscription = await registration?.pushManager.getSubscription();
  if (subscription) {
    try {
      const json = subscription.toJSON();
      const stored = await bearer("/v1/push/subscriptions", { endpoint: json.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth, games: [] }, "POST");
      await bearer(`/v1/push/subscriptions/${encodeURIComponent(stored.id)}`, undefined, "DELETE");
    } finally { await subscription.unsubscribe(); }
  }
  tell("Alerts are off for this device.");
});
async function loadAccount() {
  if (await session()) {
    const account = await bearer("/v1/me");
    currentAccount = account.account ?? account;
  } else currentAccount = null;
  const guest = currentAccount?.kind === "guest", name = currentAccount?.name;
  document.querySelectorAll("[data-signed-in]").forEach(section => { section.hidden = !currentAccount; });
  document.querySelectorAll("[data-signed-out]").forEach(section => { section.hidden = !!currentAccount; });
  if (!currentAccount && activePage !== "login") {
    const link = document.getElementById("nav-account");
    link.textContent = "Sign in"; link.href = "/accounts/login";
  }
  if (activePage === "login") showLogin(guest, name);
  if (activePage === "recover" && currentAccount) {
    document.getElementById("recover-guest").textContent = guest
      ? `You are playing as the guest ${name} in this browser. This leaves that guest behind, and does not add it to your account.`
      : `You are signed in as ${name} in this browser. This switches to the account above.`;
    document.getElementById("recover-guest").hidden = false;
  }
  if (!currentAccount) return;
  if (activePage !== "settings") return;
  profile = currentAccount;
  document.getElementById("identity").textContent = profile.name;
  document.getElementById("avatar").textContent = formatAccountSymbol(profile.flag);
  document.getElementById("account-kind").textContent = guest ? "GUEST · THIS BROWSER ONLY" : "SAVED ACCOUNT";
  document.getElementById("guest-save").hidden = !guest;
  document.getElementById("saved-method-actions").hidden = guest;
  document.getElementById("reauth-help").hidden = guest;
  const link = document.getElementById("view-profile");
  link.href = `/accounts/profiles/${encodeURIComponent(profile.id)}`; link.hidden = false;
  document.querySelector('#profile [name="name"]').value = profile.name;
  const select = document.querySelector('#profile [name="flag"]');
  if (profile.flag && ![...select.options].some(option => option.value === profile.flag)) {
    select.add(new Option(formatAccountSymbol(profile.flag), profile.flag));
  }
  select.value = profile.flag ?? "";
  document.getElementById("methods-help").textContent = guest
    ? "No sign-in method yet. Save your guest with a passkey above so you can return from any device."
    : "Use your device's fingerprint, face or PIN. Your biometric data never leaves your device.";
}
function showLogin(guest, name) {
  const byId = id => document.getElementById(id), op = new URLSearchParams(location.search).get("op");
  byId("login-upgrade").hidden = !guest;
  byId("login-signup").hidden = byId("login-as-guest").hidden = !!currentAccount;
  byId("login-guest").textContent = name ?? "";
  byId("login-identity").hidden = !currentAccount;
  byId("login-identity").textContent = guest
    ? `You are playing as the guest ${name}. Signing in leaves that guest behind, and does not add it to your account.`
    : `You are already signed in as ${name}. Signing in here switches to another account.`;
  // Someone who chose to save or create an account sees that first.
  const first = op === "upgrade" && guest ? byId("login-upgrade") : op === "signup" && !currentAccount ? byId("login-signup") : null;
  if (!first) return;
  byId("login-title").textContent = document.title = guest ? "Save your account" : "Create a new account";
  first.parentElement.prepend(first);
  for (const [card, chosen] of [[first, true], [byId("login-saved"), false]]) {
    card.classList.toggle("accent", chosen);
    card.querySelector("button").classList.toggle("primary", chosen);
  }
}
async function loadRecovery() {
  const title = document.getElementById("recover-title");
  try {
    const { name } = await cookie("/v1/auth/recover/check", { token: location.hash.slice(1) });
    title.textContent = `This link is for ${name}`;
    document.getElementById("recover-ready").hidden = false;
  } catch (error) { title.textContent = "This link cannot be used"; placeStatus(title); throw error; }
}
// A claim link's token is in the fragment, which never reaches a server or a sign-in's return
// address. It waits in this tab while the visitor signs in.
const MANUAL_KEY = "accounts:manual-claim";
function manualToken() {
  const fresh = location.hash.slice(1);
  if (fresh) { sessionStorage.setItem(MANUAL_KEY, fresh); history.replaceState(null, "", location.pathname); }
  return sessionStorage.getItem(MANUAL_KEY);
}
async function loadManualClaim() {
  const title = document.getElementById("manual-title"), token = manualToken();
  if (!token) { title.textContent = "This link is incomplete"; throw new AccountsError("claim_link_invalid"); }
  if (!currentAccount) {
    title.textContent = "Add this game to your history";
    document.getElementById("manual-signed-out").hidden = false;
    return;
  }
  let offer;
  try { offer = await bearer("/v1/manual-claims/check", { token }, "POST"); }
  catch (error) {
    title.textContent = "This link cannot be used"; placeStatus(title);
    if (error.code === "claim_link_invalid") sessionStorage.removeItem(MANUAL_KEY);
    throw error;
  }
  const mine = offer.players.find(p => p.seat_id === offer.seat_id);
  // A link to the whole game has no seat of its own.
  const pick = !offer.seat_id;
  title.textContent = pick ? "Which player were you?" : `Were you ${mine?.name ?? "this player"}?`;
  document.getElementById("manual-game-title").textContent = `${offer.game_name} · ${new Date(offer.ended_at).toLocaleDateString(undefined, { dateStyle: "medium" })}`;
  document.getElementById("manual-recorded").textContent = `Recorded by ${offer.recorded_by.name} · ${offer.rounds} ${offer.rounds === 1 ? "round" : "rounds"}${offer.score_order === "asc" ? " · lower is better" : ""}`;
  const list = document.getElementById("manual-players"), button = document.getElementById("manual-claim");
  const choose = player => { button.textContent = `I was ${player.name}: add it to my history`; button.disabled = false; };
  list.replaceChildren(...[...offer.players].sort((a, b) => a.place - b.place).map(p => {
    const li = document.createElement("li"), total = document.createElement("strong");
    const open = pick && offer.can_claim && !p.claimed, name = document.createElement(open ? "label" : "span");
    name.textContent = `${p.place}. ${p.name}${p.seat_id === offer.seat_id ? " (this link)" : p.claimed ? " · claimed" : ""}`;
    total.textContent = String(p.total);
    if (p.seat_id === offer.seat_id) li.className = "current";
    if (open) {
      const radio = Object.assign(document.createElement("input"), { type: "radio", name: "manual-seat", value: p.seat_id });
      radio.addEventListener("change", () => choose(p));
      name.prepend(radio);
    }
    li.append(name, total);
    return li;
  }));
  document.getElementById("manual-game").hidden = false;
  const reason = document.getElementById("manual-reason");
  if (offer.reason === "full_account_required") {
    reason.textContent = `You are playing as the guest ${currentAccount.name}. Save it as an account first, then open this page again.`;
    reason.append(" ", Object.assign(document.createElement("a"), { className: "text-link", href: "/accounts/login?op=upgrade&return_to=%2Faccounts%2Fmanual%2Fclaim", textContent: "Save your account" }));
    reason.hidden = false;
    return;
  }
  if (offer.reason === "already_in_game") {
    reason.textContent = "You already have a seat in this game, so you cannot claim another.";
    reason.hidden = false;
    return;
  }
  if (offer.reason === "all_seats_claimed") {
    reason.textContent = "Every seat in this game is already claimed. If one of them is yours, ask whoever kept score.";
    reason.hidden = false;
    return;
  }
  if (pick) { button.textContent = "Pick your name first"; button.disabled = true; }
  else choose(mine ?? { name: "this player" });
  button.hidden = false;
}
action("#manual-claim", async button => {
  const seat = document.querySelector("input[name=manual-seat]:checked");
  try { await bearer("/v1/manual-claims/claim", { token: sessionStorage.getItem(MANUAL_KEY), ...(seat ? { seat: seat.value } : {}) }, "POST"); }
  // Someone else was faster: show who is left.
  catch (error) { if (error.code === "seat_claimed") await loadManualClaim(); throw error; }
  document.querySelectorAll("input[name=manual-seat]").forEach(input => { input.disabled = true; });
  sessionStorage.removeItem(MANUAL_KEY);
  button.hidden = true;
  document.getElementById("manual-title").textContent = "Added to your history";
  const link = Object.assign(document.createElement("a"), { className: "text-link", href: "/accounts/history", textContent: "See your history" });
  tell("Done. The game is in your history, marked Manual. ");
  status.append(link);
});
if (activePage === "manual-claim") window.addEventListener("hashchange", () => location.reload());
// Pasting another link into the same tab only changes the fragment.
if (activePage === "recover") window.addEventListener("hashchange", () => location.reload());
async function loadPublicProfile() {
  const id = location.pathname.split("/")[3];
  const value = await bearer(`/v1/profiles/${encodeURIComponent(id)}`);
  document.getElementById("public-name").textContent = `${formatAccountSymbol(value.flag)} ${value.name}`;
  document.getElementById("public-kind").textContent = value.kind === "bot" ? "Calibrated bot · Fixed comparison ratings" : value.kind === "guest" ? "Guest player" : "Player";
  const list = document.getElementById("public-ratings");
  list.replaceChildren();
  for (const rating of value.ratings ?? []) {
    const row = document.createElement("div"), name = document.createElement("span"), score = document.createElement("strong");
    row.className = "rating-row"; name.textContent = rating.pool; score.textContent = `${rating.rating}${rating.fixed ? " · Fixed" : rating.provisional ? " · Provisional" : ""}`;
    row.append(name, score); list.append(row);
  }
  if (!list.childElementCount) list.textContent = "No rated games yet. Play an eligible all-human match to get started.";
}
const ready = (async () => {
  configuration = await fetchJson(BASE + "/v1/config", { credentials: "omit", redirect: "error" });
  if (activePage === "home") renderGames(configuration.game_options ?? []);
  for (const button of document.querySelectorAll("[data-provider]")) {
    button.hidden = !(configuration.providers ?? []).includes(button.dataset.provider);
  }
  document.querySelectorAll(".providers").forEach(group => { group.hidden = !group.querySelector("button:not([hidden])"); });
  for (const game of configuration.game_options ?? []) {
    const label = document.createElement("label"), input = document.createElement("input"), text = document.createElement("span");
    label.className = "game-toggle"; input.type = "checkbox"; input.value = game.id; input.checked = true; text.textContent = game.name;
    label.append(input, text); document.getElementById("game-toggles").append(label);
  }
  const pushAvailable = !!configuration.vapid_public_key && "serviceWorker" in navigator && "PushManager" in window;
  document.getElementById("push-enable").disabled = !pushAvailable;
  if (!pushAvailable) document.getElementById("push-help").textContent = "Alerts are not available in this browser. On an iPhone, first add the games page to your Home Screen.";
  const returnLink = document.getElementById("return-game");
  returnLink.hidden = !isGame(returnTo().split("/")[1]); returnLink.href = returnTo();
  await loadAccount();
  if (activePage === "home") await mountPortal(bearer, currentAccount, configuration.game_options ?? [], configuration.vapid_public_key, shares);
  if (activePage === "recover") await loadRecovery();
  if (activePage === "manual-claim") await loadManualClaim();
  if (activePage === "public-profile") await loadPublicProfile();
  if (!currentAccount) return;
  if (activePage === "settings") {
    await loadMethods();
    await mountActivity(bearer);
  }
  if (activePage === "history") await mountHistory(bearer, currentAccount, shares);
})();
void ready.catch(report);
