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
connectButton.addEventListener("click", () => accounts.openPopup());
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
asset alongside `accounts.js`. The build also copies the shared safe HTTP/error
helper to `server/static/errors.js`; deploy it alongside `accounts.js` and `frame.js`.
Profile form values remain raw ISO codes.

JSON calls validate HTTP status and content type before decoding. Proxy HTML,
malformed JSON, network failures and known API codes produce safe, readable errors
instead of parser/DOM exception text. `AccountsError` exposes a stable `code` and
optional HTTP `status`; use exported `accountErrorMessage(error)` for user-facing
feedback. Unknown API codes appear only as bounded identifiers, never response
bodies or server-supplied messages. GETs retry a 502/503 once after 250 ms; mutations
are not automatically replayed. Notification registration/subscription retries a
transient browser failure once and explains denied browser permissions.

`start()` catches connection failures and exposes `status: "unavailable"` and
an error. `getToken` and `api` reject on failure. Existing game sockets and local
play should continue. `destroy()` removes the frame, closes its popup, cancels
SSE, clears tokens and rejects pending requests.

Events use fetch/ReadableStream with Authorization and Last-Event-ID. A Web Lock
elects one leader on each game origin; followers receive non-token events through
BroadcastChannel and resync independently. Reconnects always query
`/v1/matchmaking/state` and `/v1/me/games`. Browsers without Web Locks cannot safely
refresh sessions and fail closed.

## WebKit (Safari, and every browser on iPhone)

WebKit partitions the accounts iframe's Web Locks and BroadcastChannels by its
top-level game origin, even for HTTPS sibling subdomains, but the refresh cookie is
shared between them. Two games could therefore refresh at once, and a late response
could restore a cookie that was already replaced, which the server treats as theft.

Embedded WebKit frames avoid that by sending `unlocked: true`. The server checks the
session as usual but leaves a cookie younger than a day in place, so there is nothing
to restore. An older one is replaced by whichever call comes first, and only that
call sets a cookie. Refreshing works in the background, with no popup. A first visit
to two games at the same moment may create two guests; the cookie settles on one.

`document.hasStorageAccess()` is not used to detect a blocked cookie: WebKit answers
false for sibling frames whose cookie works. With cookies turned off, or a frame that
cannot load, the client still asks for the first-party popup.

The first-party helper fetches both accounts and game audience tokens, hands them
to the retained opener, then automatically closes. It opens only from an active
user gesture, never on a timer or `start()`. The tokens stay in the game client's
memory. If your browser requires this fallback, expiry/reload requires another
explicit **Connect account** click rather than silently switching back to a
partitioned iframe identity. Sign-out also uses a click-opened, auto-closing
helper in that mode. A disconnected helper shows a clear timeout/close action
after 25 seconds; it does not sit indefinitely saying "Connecting".

## Reusable account header

All four games can use the same framework-neutral `<accounts-header>` in their
top header. It has no framework dependency and uses an accessible, dark-aware
shadow DOM; profile names and flags are text, never HTML.

```ts
import { AccountsClient } from "@danteb/accounts-client";
import {
  registerAccountHeader,
  type AccountHeaderElement
} from "@danteb/accounts-client/header";

// Register before creating/assigning the element. Safe to import during SSR;
// registration is a no-op until browser customElements/HTMLElement exist.
registerAccountHeader();
const accounts = new AccountsClient();
const header = document.createElement("accounts-header") as AccountHeaderElement;
header.client = accounts;
document.querySelector("header")!.append(header);
void accounts.start();

// Application teardown (the widget never destroys a shared client):
header.remove();
accounts.destroy(); // only when the application no longer needs it
```

Assign an **existing shared** `AccountsClient` to the element's `client` property,
not an HTML attribute. No separate client is created or started by the widget.
It reads `getState()`, subscribes while connected, and unsubscribes on removal
or client replacement; reinserting the element resubscribes. Set `client = null`
to detach without removing the element. The app owns `start()`/`destroy()`.
`registerAccountHeader("my-account-header")` supports an alternate custom tag;
repeated registration of the same tag is a no-op.

Guests see **Save account** (`loginUrl("upgrade")`) and a separate **Sign in**
(`loginUrl("login")`) for an existing account. Saved accounts show their saved
status. Both display the profile symbol/name, **Sign out**, and **Account settings**.
Unclaimed accounts show an unclaimed label and both authentication choices.
The links navigate to the first-party accounts pages; the widget does not
collect passwords, access tokens, or persist account data.

When the iframe session is unavailable, **Connect account** calls `openPopup()`
directly and synchronously from its click handler. It never opens automatically;
popup blockers and sign-out failures produce inline live-status guidance.
Local play remains the host game's responsibility and should continue.

For Svelte or React, register the element once on the client and assign the shared
client through the DOM element/ref after mounting. Remove the element or set its
`client` property to `null` on teardown; do not destroy a client shared elsewhere.
No framework-specific wrapper is required.

## Replay links

`@danteb/accounts-client/replay-share` holds the browser side of public replay links
and imports nothing else: `replayLink(localRef, token, method)` reads, makes or stops
the player's link, `copyLink` and `openShareSheet` must be called straight from a tap,
and `hideFromSearch()` marks a shared page. The contract is in `docs/replay-links.md`.

## Accounts-origin assets / backend contract

Serve `server/static/frame.html` at `/frame`, and the unified `index.html` at
`/` (the games portal), `/login`, `/history`, `/settings`, `/claim/skyjo` and `/profiles/{id}`. Serve `sw.js` at `/sw.js`,
and JS/CSS at `/static/*`. Frame CSP must set exact game `frame-ancestors`,
`script-src 'self'`, `connect-src 'self'`, and no inline scripts. Do not set COOP
`same-origin` on `/frame`: that severs the popup opener. Do not put a sandbox
without same-origin/scripts on the frame. The parent must allow this frame in CSP.

* `GET /v1/config` (public): `{games: {"https://pandemic.danteb.com":"pandemic", ...},
  game_options:[{id,name,origin}], providers:["github"], vapid_public_key?: string}`.
  `providers` contains only enabled OAuth providers; buttons default hidden until
  configuration loads. Client IDs/secrets are never included. These values are
  server configuration, never supplied by the embedding game's message.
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
  passkeys include `label`, `created_at` and nullable `last_used_at`.
  `PATCH /v1/auth/passkeys/{credential_id} {label}` renames a passkey (trimmed,
  1–80 characters, no controls; recent verification required). Settings shows
  editable nicknames and added/last-used dates; no vendor identity is guessed.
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
