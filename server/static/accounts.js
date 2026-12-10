import { formatAccountSymbol } from "./symbol.js";
let token;
let claimReady = false;
const status = document.getElementById("status");
const tell = message => { status.textContent = message; };
document.querySelectorAll("[data-page]").forEach(section => {
  section.hidden = section.dataset.page !== (location.pathname === "/settings" ? "settings" : location.pathname === "/claim/skyjo" ? "claim" : location.pathname === "/admin" ? "admin" : "login");
});
document.querySelectorAll('select[name="flag"] option').forEach(option => {
  if (option.value) option.textContent = formatAccountSymbol(option.value);
});
async function cookie(path, body = {}, method = "POST") {
  if (!navigator.locks) throw new Error("Web Locks are required for safe session coordination");
  const run = async () => {
    const response = await fetch(path, { method, credentials: "same-origin", redirect: "error", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal: AbortSignal.timeout(20_000) });
    const value = response.status === 204 ? {} : await response.json();
    if (!response.ok) throw new Error(value.message ?? value.error ?? `Request failed (${response.status})`);
    return value;
  };
  return path.startsWith("/v1/session/") ? navigator.locks.request("acct-session", run) : run();
}
async function bearer(path, body, method = "GET") {
  if (!token || token.expires_at * 1000 < Date.now() + 30_000) token = await cookie("/v1/session/ensure", { scope: "accounts", embedder_origin: location.origin });
  const response = await fetch(path, { method, credentials: "omit", redirect: "error", headers: { Authorization: `Bearer ${token.access_token}`, ...(body ? { "Content-Type": "application/json" } : {}) }, ...(body ? { body: JSON.stringify(body) } : {}) });
  if (!response.ok) throw new Error(`Request failed (${response.status})`);
  return response.status === 204 ? {} : response.json();
}
function action(selector, callback) {
  document.querySelectorAll(selector).forEach(button => button.addEventListener("click", async event => {
    event.preventDefault(); button.disabled = true; tell("");
    try { await callback(button); } catch (error) { tell(error.message); } finally { button.disabled = false; }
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
function returnTo() { return new URLSearchParams(location.search).get("return_to") ?? location.origin; }
action("[data-provider]", async button => {
  if (location.pathname === "/claim/skyjo" && !claimReady) throw new Error("Verify your old Skyjo password first.");
  const op = location.pathname === "/claim/skyjo" ? "claim" : location.pathname === "/settings" ? "link" : new URLSearchParams(location.search).get("op") ?? "login";
  const flow = await cookie("/v1/auth/flows", { op, provider: button.dataset.provider, return_to: returnTo() });
  const url = new URL(flow.url);
  if (url.protocol !== "https:" && !(location.hostname === "localhost" && url.hostname === "localhost")) throw new Error("Unsafe authentication redirect");
  location.assign(url.href);
});
async function passkey(register) {
  if (location.pathname === "/claim/skyjo" && !claimReady) throw new Error("Verify your old Skyjo password first.");
  if (!window.PublicKeyCredential) throw new Error("Passkeys are unavailable in this browser");
  const kind = register ? "register" : "authenticate";
  const start = await cookie(`/v1/auth/passkeys/${kind}/start`, { op: register ? location.pathname === "/claim/skyjo" ? "claim" : location.pathname === "/settings" ? "link" : "upgrade" : location.pathname === "/settings" ? "reauth" : "login", return_to: returnTo() });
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
  if (!credential) throw new Error("Passkey ceremony cancelled");
  await cookie(`/v1/auth/passkeys/${kind}/finish`, { id: start.id, credential: credentialJSON(credential), label: "Passkey" });
  token = undefined; new BroadcastChannel("accounts-session-invalidated").postMessage({ type: "clear" });
  tell("Success. Return to your game, or open account settings.");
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
    item.append(document.createTextNode(`${method.label ?? method.provider ?? "Passkey"} `));
    remove.textContent = "Remove";
    remove.addEventListener("click", async () => {
      remove.disabled = true;
      try {
        const path = method.provider
          ? `/v1/auth/methods/${encodeURIComponent(method.provider)}/${encodeURIComponent(method.subject)}`
          : `/v1/auth/passkeys/${encodeURIComponent(method.id ?? method.credential_id)}`;
        await cookie(path, {}, "DELETE");
        await loadMethods(); tell("Login method removed.");
      } catch (error) { tell(error.message); remove.disabled = false; }
    });
    item.append(remove); list.append(item);
  }
}
document.getElementById("profile")?.addEventListener("submit", async event => {
  event.preventDefault();
  try { await bearer("/v1/me", Object.fromEntries(new FormData(event.target)), "PATCH"); tell("Profile saved."); } catch (error) { tell(error.message); }
});
document.getElementById("claim")?.addEventListener("submit", async event => {
  event.preventDefault();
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
  } catch (error) { tell(error.message); }
});
action("#logout", async () => { await cookie("/v1/session/logout", { scope: "accounts", embedder_origin: location.origin }); token = undefined; new BroadcastChannel("accounts-session-invalidated").postMessage({ type: "clear" }); location.assign("/login"); });
action("#logout-all", async () => { await cookie("/v1/auth/logout-all"); token = undefined; new BroadcastChannel("accounts-session-invalidated").postMessage({ type: "clear" }); tell("Signed out everywhere."); });
action("#delete-account", async () => { if (!confirm("Permanently delete your account and credentials? Ongoing games will run out their clocks.")) return; await bearer("/v1/me", {}, "DELETE"); token = undefined; tell("Account deleted."); });
action("#export", async () => {
  const data = await bearer("/v1/me/export");
  const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: "application/json" }));
  const a = document.createElement("a"); a.href = url; a.download = "accounts-export.json"; a.click(); setTimeout(() => URL.revokeObjectURL(url), 1000);
});
action("#push-enable", async () => {
  const config = await (await fetch("/v1/config", { credentials: "omit" })).json();
  if (!config.vapid_public_key) throw new Error("Push notifications are not configured");
  await navigator.serviceWorker.register("/sw.js", { scope: "/" });
  const registration = await navigator.serviceWorker.ready;
  const subscription = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decode(config.vapid_public_key) });
  const games = document.getElementById("push-games").value.split(",").map(value => value.trim()).filter(Boolean);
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
if (location.pathname === "/settings") bearer("/v1/me").then(account => {
  account = account.account ?? account;
  document.getElementById("identity").textContent = `${formatAccountSymbol(account.flag)} ${account.name} (${account.kind})`;
  document.querySelector('[name="name"]').value = account.name;
  document.querySelector('[name="flag"]').value = account.flag ?? "";
  void loadMethods().catch(error => tell(error.message));
}).catch(error => tell(error.message));
