import { formatAccountSymbol } from "./symbol.js";
import { AccountsError, accountErrorMessage, fetchJson, notificationOperation } from "./errors.js";
import { mountActivity, mountHistory } from "./history.js";
import { mountPortal, renderGames } from "./portal.js";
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
const activePage = location.pathname === "/" ? "home" : location.pathname === "/settings" ? "settings" : location.pathname === "/claim/skyjo" ? "claim" : location.pathname === "/admin" ? "admin" : location.pathname === "/history" ? "history" : location.pathname.startsWith("/profiles/") ? "public-profile" : "login";
document.querySelectorAll("[data-page]").forEach(section => {
  section.hidden = section.dataset.page !== activePage;
});
document.title = { home: "Play", settings: "Your account", claim: "Claim your Skyjo account", login: "Sign in", history: "Game history", "public-profile": "Player profile", admin: "Accounts administration" }[activePage] + " · danteb games";
document.querySelector(`.site-nav a[href="${location.pathname}"]`)?.setAttribute("aria-current", "page");
document.querySelectorAll('select[name="flag"] option').forEach(option => {
  if (option.value) option.textContent = formatAccountSymbol(option.value);
});
async function cookie(path, body = {}, method = "POST") {
  if (!navigator.locks) throw new AccountsError("locks_required");
  const run = async () => {
    return fetchJson(path, { method, credentials: "same-origin", redirect: "error", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal: AbortSignal.timeout(20_000) });
  };
  return path.startsWith("/v1/session/") ? navigator.locks.request("acct-session", run) : run();
}
async function bearer(path, body, method = "GET") {
  if (!token || token.expires_at * 1000 < Date.now() + 30_000) token = await cookie("/v1/session/ensure", { scope: "accounts", embedder_origin: location.origin });
  return fetchJson(path, { method, credentials: "omit", redirect: "error", headers: { Authorization: `Bearer ${token.access_token}`, ...(body ? { "Content-Type": "application/json" } : {}) }, ...(body ? { body: JSON.stringify(body) } : {}) });
}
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
function returnTo() {
  const requested = new URLSearchParams(location.search).get("return_to");
  return requested === location.origin || Object.hasOwn(configuration?.games ?? {}, requested) ? requested : location.origin;
}
action("[data-provider]", async button => {
  if (location.pathname === "/claim/skyjo" && !claimReady) throw new AccountsError("claim_first");
  await ready;
  const op = activePage === "claim" ? "claim" : activePage === "settings" ? currentAccount?.kind === "guest" ? "upgrade" : "link" : new URLSearchParams(location.search).get("op") === "upgrade" && currentAccount?.kind === "guest" ? "upgrade" : "login";
  const flow = await cookie("/v1/auth/flows", { op, provider: button.dataset.provider, return_to: returnTo() });
  const url = new URL(flow.url);
  if (url.protocol !== "https:" && !(location.hostname === "localhost" && url.hostname === "localhost")) throw new AccountsError("unsafe_redirect");
  location.assign(url.href);
});
async function passkey(register) {
  await ready;
  if (location.pathname === "/claim/skyjo" && !claimReady) throw new AccountsError("claim_first");
  if (!window.PublicKeyCredential) throw new AccountsError("passkey_unavailable");
  const kind = register ? "register" : "authenticate";
  const op = register
    ? activePage === "claim" ? "claim" : currentAccount?.kind === "guest" ? "upgrade" : currentAccount?.kind === "full" ? "link" : "signup"
    : activePage === "settings" ? "reauth" : "login";
  const start = await cookie(`/v1/auth/passkeys/${kind}/start`, { op, return_to: returnTo() });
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
  await loadAccount();
  if (activePage === "settings") await loadMethods();
  if (activePage === "claim" || activePage === "login") {
    location.assign(returnTo() !== location.origin ? returnTo() : activePage === "login" ? "/" : "/settings");
    return;
  }
  tell(register ? "Passkey saved. Your account is ready to use on your other devices." : "Identity verified. You can now update your sign-in methods.");
}
function invalidate() {
  const channel = new BroadcastChannel("accounts-session-invalidated");
  channel.postMessage({ type: "clear" }); channel.close();
}
action("#passkey-login", () => passkey(false));
action("#passkey-register", () => passkey(true));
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
action("#logout", async () => { await cookie("/v1/session/logout", { scope: "accounts", embedder_origin: location.origin }); token = undefined; invalidate(); location.assign("/login"); });
action("#logout-all", async () => { await cookie("/v1/auth/logout-all"); token = undefined; invalidate(); location.assign("/login"); });
action("#delete-account", async () => { if (!confirm("Permanently delete your account and credentials? Ongoing games will run out their clocks.")) return; await bearer("/v1/me", {}, "DELETE"); token = undefined; tell("Account deleted."); });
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
  if (!games.length) throw new AccountsError("push_games_required");
  if (Notification.permission === "denied") throw new AccountsError("notification_permission");
  await notificationOperation(() => navigator.serviceWorker.register("/sw.js", { scope: "/" }));
  const registration = await navigator.serviceWorker.ready;
  const subscription = await notificationOperation(() => registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decode(config.vapid_public_key) }));
  const json = subscription.toJSON();
  try { await bearer("/v1/push/subscriptions", { endpoint: json.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth, games }, "POST"); }
  catch (error) { await subscription.unsubscribe(); throw error; }
  tell("Turn notifications enabled on this device.");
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
  tell("Notifications disabled.");
});
async function loadAccount() {
  const account = await bearer("/v1/me");
  currentAccount = account.account ?? account;
  const guest = currentAccount.kind === "guest";
  document.getElementById("passkey-register").hidden = !guest;
  document.getElementById("login-identity").textContent = guest
    ? `Playing as ${currentAccount.name}. Save this guest, or sign in to a previously saved account.`
    : `You are signed in as ${currentAccount.name}. Signing in switches accounts.`;
  if (activePage !== "settings") return;
  profile = currentAccount;
  document.getElementById("identity").textContent = profile.name;
  document.getElementById("avatar").textContent = formatAccountSymbol(profile.flag);
  document.getElementById("account-kind").textContent = guest ? "GUEST · THIS BROWSER ONLY" : "SAVED ACCOUNT";
  document.getElementById("guest-save").hidden = !guest;
  document.getElementById("saved-method-actions").hidden = guest;
  document.getElementById("reauth-help").hidden = guest;
  const link = document.getElementById("view-profile");
  link.href = `/profiles/${encodeURIComponent(profile.id)}`; link.hidden = false;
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
async function loadPublicProfile() {
  const id = location.pathname.split("/")[2];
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
  configuration = await fetchJson("/v1/config", { credentials: "omit", redirect: "error" });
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
  if (!pushAvailable) document.getElementById("push-help").textContent = "Turn reminders are not available on this device or are not configured yet.";
  const returnLink = document.getElementById("return-game");
  returnLink.hidden = returnTo() === location.origin; returnLink.href = returnTo(); returnLink.rel = "noreferrer";
  await loadAccount();
  if (activePage === "home") await mountPortal(bearer, currentAccount, configuration.game_options ?? []);
  if (activePage === "settings") {
    await loadMethods();
    await mountActivity(bearer);
  }
  if (activePage === "history") await mountHistory(bearer, currentAccount);
  if (activePage === "public-profile") await loadPublicProfile();
})();
void ready.catch(report);
