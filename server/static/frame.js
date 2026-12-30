import { AccountsError, accountErrorMessage, fetchJson } from "./errors.js";
const protocol = "danteb.accounts.v1";
const embedded = window.parent !== window;
const peer = embedded ? window.parent : window.opener;
const connected = () => peer && (embedded ? window.parent === peer : window.opener === peer);
const popup = !embedded && new URLSearchParams(location.search).get("popup") === "1";
let handedOff = false;
const status = document.getElementById("status");
const timeout = popup ? setTimeout(() => {
  status.textContent = "We could not finish connecting to your game. Close this window and select Reconnect accounts in the game to try again. No sign-in window opens automatically.";
  document.getElementById("close-window").hidden = false;
}, 25_000) : undefined;
document.getElementById("close-window").addEventListener("click", () => window.close());
if (popup && !peer) {
  clearTimeout(timeout);
  status.textContent = "This helper needs to be opened by a game. You can close it and return to the game, or open account settings below.";
  document.getElementById("close-window").hidden = false;
}
// WebKit partitions Web Locks by top-level origin, including same-site sibling games.
// The cookie is shared, so an embedded frame asks the server to leave it in place.
const webkit = /AppleWebKit/i.test(navigator.userAgent) && !/(Chrome|Chromium|Edg|OPR|Firefox)\//i.test(navigator.userAgent);
const unlocked = webkit && embedded;
let boundOrigin, game, config, initialized, lastAccount, channels = new Map(), cache = new Map();
const requests = new Map();
const invalidation = new BroadcastChannel("accounts-session-invalidated");
invalidation.onmessage = () => {
  cache.clear();
  if (boundOrigin && connected()) peer.postMessage({ protocol, type: "session_changed" }, boundOrigin);
};
const ready = fetchJson("/v1/config", { credentials: "omit", redirect: "error" })
  .then(value => { config = value; });
void ready.catch(error => { status.textContent = accountErrorMessage(error); });
function subscribe(audience) {
  if (channels.has(audience)) return;
  const channel = new BroadcastChannel(`accounts-tokens:${audience}`);
  channel.onmessage = event => {
    if (event.data?.type === "query") {
      const token = cache.get(audience);
      if (fresh(token)) channel.postMessage({ type: "token", result: token });
    } else if (event.data?.type === "token" && valid(event.data.result, audience)) {
      cache.set(audience, publicResult(event.data.result));
    }
  };
  channels.set(audience, channel);
}
function valid(value, audience) {
  if (typeof value?.access_token !== "string" || !Number.isFinite(value.expires_at) ||
      typeof value.account?.id !== "string" || typeof value.account.name !== "string" ||
      !["guest", "full"].includes(value.account.kind)) return false;
  try {
    const encoded = value.access_token.split(".")[1].replace(/-/g, "+").replace(/_/g, "/");
    const claims = JSON.parse(atob(encoded));
    return claims.aud === audience && claims.iss === location.origin && claims.sub === value.account.id;
  } catch { return false; }
}
function publicResult(value) {
  return {
    access_token: value.access_token, expires_at: value.expires_at,
    account: { id: value.account.id, name: value.account.name, kind: value.account.kind,
      flag: typeof value.account.flag === "string" ? value.account.flag : null }
  };
}
function fresh(value) { return value && value.expires_at * 1000 > Date.now() + 120_000; }
async function cookieCall(action, scope) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 20_000);
  try {
    for (let attempt = 0; attempt < 2; attempt++) {
      try { return await fetchJson(`/v1/session/${action}`, {
        method: "POST", credentials: "same-origin", redirect: "error", signal: controller.signal,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ embedder_origin: boundOrigin, scope, ...(unlocked && { unlocked }) })
      }); } catch (error) {
        if (error instanceof AccountsError && error.status === 409 && attempt === 0) continue;
        throw error;
      }
    }
  } finally { clearTimeout(timer); }
}
async function tokenFor(data) {
  if (unlocked && !navigator.cookieEnabled) throw new AccountsError("first_party_required");
  if (!navigator.locks) throw new AccountsError("locks_required");
  return navigator.locks.request("acct-session", async () => {
    const scope = data.scope === "accounts" ? "accounts" : "game";
    const audience = scope === "accounts" ? "accounts" : game;
    if (data.type !== "logout") {
      channels.get(audience).postMessage({ type: "query" });
      await new Promise(resolve => setTimeout(resolve, 50));
      const token = cache.get(audience);
      if (!data.force && fresh(token)) { lastAccount = JSON.stringify(token.account); return token; }
    }
    if (data.type === "logout") { cache.clear(); invalidation.postMessage({ type: "clear" }); }
    const raw = await cookieCall(data.type === "logout" ? "logout" : initialized ? "refresh" : "ensure", scope);
    initialized = true;
    if (!valid(raw, audience)) throw new AccountsError("invalid_session");
    const result = publicResult(raw);
    const fingerprint = JSON.stringify(result.account);
    if (lastAccount && fingerprint !== lastAccount) {
      cache.clear();
      invalidation.postMessage({ type: "clear" });
    }
    lastAccount = fingerprint;
    cache.set(audience, result);
    channels.get(audience).postMessage({ type: "token", result });
    return result;
  });
}
window.addEventListener("message", async event => {
  if (popup && connected() && event.source === peer && event.origin === boundOrigin &&
      event.data?.protocol === protocol && event.data.type === "handoff_complete" && handedOff) {
    clearTimeout(timeout);
    status.textContent = "Connected. Returning to your game...";
    window.close();
    document.getElementById("close-window").hidden = false;
    return;
  }
  if (!connected() || event.source !== peer || !event.data || event.data.protocol !== protocol ||
      typeof event.data.id !== "string" || event.data.id.length > 100 ||
      !["token", "logout"].includes(event.data.type)) return;
  try { await ready; } catch { return; }
  if (!Object.hasOwn(config.games ?? {}, event.origin)) return;
  if (boundOrigin && event.origin !== boundOrigin) return;
  if (!boundOrigin) {
    boundOrigin = event.origin;
    game = config.games[boundOrigin];
    if (typeof game !== "string" || !game || game === "accounts") return;
    subscribe(game); subscribe("accounts");
  }
  const origin = boundOrigin;
  let request = requests.get(event.data.id);
  if (!request) {
    if (requests.size >= 100) return;
    request = tokenFor(event.data).then(
      result => ({ protocol, id: event.data.id, type: "token", result }),
      error => ({ protocol, id: event.data.id, type: "error", error: accountErrorMessage(error), code: error instanceof AccountsError ? error.code : "unknown_error" })
    );
    requests.set(event.data.id, request);
    setTimeout(() => requests.delete(event.data.id), 30_000);
  }
  const reply = await request;
  if (!connected()) return;
  peer.postMessage(reply, origin);
  if (reply.type === "token") {
    handedOff = true;
    status.textContent = "Connected securely. Finishing the handoff to your game...";
  } else {
    status.textContent = "Unable to connect. Close this window and select Reconnect accounts in your game to try again.";
    document.getElementById("close-window").hidden = false;
  }
});
