# @danteb/accounts-client

Browser-only, memory-only accounts client, v0.1.0. Importing is SSR-safe;
call `start()` only after mounting. Local/offline play never requires this client.

```ts
import { AccountsClient } from "@danteb/accounts-client";
const accounts = new AccountsClient();
await accounts.start();
const token = await accounts.getToken(); // game audience, for WS Hello
socket.send(JSON.stringify({ type: "Hello", token }));
const unsubscribe = accounts.subscribe(() => render(accounts.getState()));
// On a user click if embedded storage/session coordination is unavailable:
accounts.openPopup();
// On application teardown:
unsubscribe();
accounts.destroy();
```

`api<T>("/v1/...", init)` sends an accounts-audience Bearer token without cookies.
Never put tokens in URLs, persistent stores, analytics or logs. `getState()` contains
profile/game state, not tokens. Tokens are refreshed approximately two minutes
before expiry. A 401 is retried once with a fresh token.

`formatAccountSymbol(flag)` converts ISO country codes (for example `US`) to
Unicode flag emoji, preserves literal emoji, and supplies a missing-symbol
fallback. Svelte and accounts pages share this formatter. The client build
copies its compiled module to `server/static/symbol.js`; keep that deployed
asset alongside `accounts.js`. Profile form values remain raw ISO codes.

`start()` catches connection failures and exposes `status: "unavailable"` and
an error. `getToken` and `api` reject on failure. Existing game sockets and local
play should continue. `destroy()` removes the frame, closes its popup, cancels
SSE, clears tokens and rejects pending requests.

Events use fetch/ReadableStream with Authorization and Last-Event-ID. A Web Lock
elects one leader on each game origin; followers receive non-token events through
BroadcastChannel and resync independently. Reconnects always query
`/v1/matchmaking/state` and `/v1/me/games`. Browsers without Web Locks cannot safely
refresh sessions and fail closed.

## Important WebKit limitation

The browser matrix found that WebKit partitions the accounts iframe's Web Locks
by its top-level game origin, even for HTTPS sibling subdomains. **WebKit embeds
therefore fail closed before any cookie mutation and require the first-party
popup.** The popup shares the accounts-origin lock across games. This is a
conservative known-engine guard, not a claim that an iframe storage-partition
feature probe exists. Unknown privacy policies may still require a popup.
The design's universal hidden-iframe sharing gate is **not** satisfied by this
fallback, despite the supported browser tests passing. Production Safari,
real DNS/TLS and tracking-protection policies still require deployment testing.

## Accounts-origin assets / backend contract

Serve `server/static/frame.html` at `/frame`, `login.html` at `/login`,
`settings.html` at `/settings`, `claim.html` at `/claim/skyjo`, `sw.js` at `/sw.js`,
and JS/CSS at `/static/*`. Frame CSP must set exact game `frame-ancestors`,
`script-src 'self'`, `connect-src 'self'`, and no inline scripts. Do not set COOP
`same-origin` on `/frame`: that severs the popup opener. Do not put a sandbox
without same-origin/scripts on the frame. The parent must allow this frame in CSP.

* `GET /v1/config` (public): `{games: {"https://pandemic.danteb.com":"pandemic", ...},
  vapid_public_key?: string}`. This map is server configuration, never supplied
  by the embedding game's message.
* Same-origin JSON `POST /v1/session/{ensure,refresh,logout}`:
  `{embedder_origin, scope:"game"|"accounts"}` → `{access_token, expires_at,
  account:{id,name,kind,flag?}}`. `expires_at` is Unix seconds. The server validates
  the embedder against its game map and derives audience itself. Accounts pages
  may request scope accounts with the accounts origin as embedder.
  Stale refresh 409 is retried once inside `acct-session`; fetch timeout is 20s.
* Bearer `GET /v1/me/games` → `[{local_ref,game,url,your_turn,deadline?,
  opponents?,time_control?}]` (the client normalizes `local_ref` to `match`,
  and also accepts `{games:[{match,...}]}`); `GET /v1/matchmaking/state` → authoritative state;
  `GET /v1/events` → SSE. Allowlisted game CORS must allow Authorization,
  Last-Event-ID and JSON headers **without credentials**.
* Account pages: Bearer `GET/PATCH/DELETE /v1/me`, `GET /v1/me/export`.
* Cookie JSON `POST /v1/auth/flows {op,provider,return_to}` →
  `{id,url}`; only server-validated return origins may redirect.
* Cookie JSON `POST /v1/auth/passkeys/{register,authenticate}/start {op,return_to}`
  → `{id,publicKey}` (WebAuthn base64url options). Finish:
  `POST .../finish {id,credential,label}` with standard JSON WebAuthn credential.
  Discoverable credentials and required user verification are set client-side
  and must also be enforced server-side.
* Cookie JSON `POST /v1/auth/methods/list {}` → `{methods:[...]}`;
  `DELETE /v1/auth/methods/{provider}/{subject} {}`,
  `DELETE /v1/auth/passkeys/{credential_id} {}`; enforce recent re-auth and no
  last-method removal. `POST /v1/auth/logout-all {}`.
* Legacy page: cookie JSON `POST /v1/auth/claim/skyjo {username,password}`;
  backend must establish a browser-bound single-use claim capability. The page
  alone is not a migration implementation.
* Bearer `POST /v1/push/subscriptions` with flattened
  `{endpoint,p256dh,auth,games:string[]}` → `{id}`; `DELETE /v1/push/subscriptions/{id}`.
  The page extracts keys from standard PushSubscription JSON. Server owns endpoint/SSRF
  validation and per-device account binding. `enablePush(client,key,games)`
  runs only from an accounts-origin top-level user gesture.

The frame fixes source and origin for its lifetime, ignores message-supplied
audiences, replies only to an exact targetOrigin and shares token caches through
audience-specific channels. Refresh credentials are never available to JS.

## Validation

```text
pnpm --filter @danteb/accounts-client build
pnpm --filter @danteb/accounts-client check
pnpm --filter @danteb/accounts-client test
pnpm --filter @danteb/accounts-client test:browser:install
pnpm --filter @danteb/accounts-client test:browser
```

The Playwright Chromium/Firefox/WebKit suite uses HTTPS sibling origins routed
to local mocks (no external accounts, provider or database). It tests source and
origin rejection, forced audience, cross-game guest serialization, scoped token
sharing, stale-refresh retry, popup fallback/opener detachment, idempotent message
retries, memory-only state and SSE leadership. Unit tests also cover the minimal
push payload and click-origin allowlist. For intercepted WebKit requests, the mock
forwards cookies from the browser cookie jar because WebKit omits network-added
Cookie headers from interception. Thus the suite does not prove real network
SameSite enforcement; it does exercise real browser Web Locks and origin isolation.
It does **not** prove backend refresh-family rotation, real OAuth, WebAuthn
authenticator validation, encrypted push delivery, production Safari or real
TLS/cookie deployment behavior.
