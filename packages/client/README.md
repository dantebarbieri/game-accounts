# @danteb/accounts-client

Browser-only, memory-only accounts client, v0.5.2. Importing is SSR-safe;
call `start()` only after mounting. The page must be on the same address as
Accounts (`docs/single-origin.md`). Local/offline play never requires this client.

```ts
import { AccountsClient } from "@danteb/accounts-client";
const accounts = new AccountsClient({ game: "skyjo" }); // the game's registry ID
const unsubscribe = accounts.subscribe(() => render(accounts.getState()));
await accounts.start();
if (accounts.getState().account) {
  const token = await accounts.getToken(); // game audience, for WS Hello
  socket.send(JSON.stringify({ type: "Hello", token }));
}
// Only from a button that says it makes a guest:
guestButton.addEventListener("click", () => accounts.continueAsGuest());
// On application teardown:
unsubscribe();
accounts.destroy();
```

## Signed out

`start()` never creates an account. For a signed-out visitor the state becomes
`{status: "ready", account: null}`, and `getToken()` and `api()` reject with an
`AccountsError` whose `code` is `signed_out`. Let people play by name in that
state. Do not treat it as an outage or call `continueAsGuest()` for them.

`continueAsGuest()` makes a guest, or keeps the account already signed in.
`logout()` leaves the visitor signed out. `loginUrl("login" | "signup" | "upgrade")`
returns to the current page afterward. Signing in, out or as a guest in one tab
updates the others.

## API calls

`api<T>("/v1/...", init)` sends an accounts-audience Bearer token without cookies.
Never put tokens in URLs, persistent stores, analytics or logs. `getState()` contains
profile/game state, not tokens. Tokens are refreshed approximately two minutes
before expiry. A 401 is retried once with a fresh token.

`formatAccountSymbol(flag)` converts ISO country codes (for example `US`) to
Unicode flag emoji, preserves literal emoji, and supplies a missing-symbol
fallback. Svelte and accounts pages share this formatter. The client build
copies its compiled module to `server/static/symbol.js`; keep that deployed
asset alongside `accounts.js`. The build also copies the shared safe HTTP/error
helper to `server/static/errors.js`.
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
an error. The client then retries by itself, after about two seconds at first and
at most about once a minute later. Call `start()` again to retry right away; a call
made while connecting waits for the same attempt. `continueAsGuest()` rejects only
if no guest was made. `getToken` and `api` reject on failure.
Existing game sockets and local play should continue. `destroy()` cancels SSE and
clears tokens.

Events use fetch/ReadableStream with Authorization and Last-Event-ID. A Web Lock
elects one leader among all open games; followers receive non-token events through
BroadcastChannel and resync independently. Reconnects always query
`/v1/matchmaking/state` and `/v1/me/games`. Browsers without Web Locks cannot safely
refresh sessions and fail closed.

## Reusable account header

Every game can use the same framework-neutral `<accounts-header>` in their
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
const accounts = new AccountsClient({ game: "skyjo" });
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

Signed-out visitors see **Sign in**, then **Continue as guest**.
Guests see **Save account** (`loginUrl("upgrade")`) and a separate **Sign in**
(`loginUrl("login")`) for an existing account. Saved accounts show their saved
status. Both display the profile symbol/name, **Sign out**, and **Account settings**.
Unclaimed accounts show an unclaimed label and both authentication choices.
The links navigate to the accounts pages; the widget does not
collect passwords, access tokens, or persist account data.

Every link and button is at least 44 px high. The bar is about 52 px high on one line, and
wraps onto more lines on narrow screens, so do not give it a fixed height.

When Accounts is unavailable, the client retries by itself and **Try again** calls
`start()`. Failures produce
inline live-status guidance.
Local play remains the host game's responsibility and should continue.

For Svelte or React, register the element once on the client and assign the shared
client through the DOM element/ref after mounting. Remove the element or set its
`client` property to `null` on teardown; do not destroy a client shared elsewhere.
No framework-specific wrapper is required.

## Replay links

`@danteb/accounts-client/replay-share` holds the browser side of public replay links
and imports nothing else: `replayLink({ game, localRef, token, method })` reads, makes or
stops the player's link, `copyLink` and `openShareSheet` must be called straight from a tap,
and `hideFromSearch()` marks a shared page. `sharedReplays({ game, token })` lists all of the
player's links in a game. `@danteb/accounts-client/share-dialog` is the whole dialog in one
call, `openShareDialog`. The contract is in `docs/replay-links.md`.

## Hand-scored games

`saveManualGame`, `getManualGame`, `listManualGames`, `deleteManualGame`,
`createClaimLinks`, `revokeClaimLinks`, `releaseManualSeat`, `checkManualClaim`,
`claimManualSeat` and `leaveManualGame` save score sheets from a game's
`/scorecard` page and share them with the other players. They need a saved
account. The contract is in `docs/manual-games.md`.

## Backend contract

The portal is at `/`, with `sw.js` and `manifest.webmanifest` beside it. Everything
else is under `/accounts`: the pages `/login`, `/history`, `/settings`, `/recover`,
`/claim/skyjo` and `/profiles/{id}`, JS/CSS at `/static/*`, and the API paths below.

* `GET /v1/config` (public): `{game_options:[{id,name,url,matchmaking}],
  providers:["github"], vapid_public_key?: string}`.
  `providers` contains only enabled OAuth providers; buttons default hidden until
  configuration loads. Client IDs/secrets are never included.
* Same-origin JSON `POST /v1/session/{ensure,guest,refresh,logout}`:
  `{game, scope:"game"|"accounts"}` → `{access_token, expires_at,
  account:{id,name,kind,flag?}}`. `expires_at` is Unix seconds. `game` is a registry
  ID and is only optional for scope accounts. `ensure` answers `{account:null}` when
  signed out, and `logout` always does. Only `guest` creates an account.
  Stale refresh 409 is retried once inside `acct-session`; fetch timeout is 20s.
* Bearer `GET /v1/me/games` → `[{local_ref,game,url,your_turn,deadline?,
  opponents?,time_control?}]` (the client normalizes `local_ref` to `match`,
  and also accepts `{games:[{match,...}]}`); `GET /v1/matchmaking/state` → authoritative state;
  `GET /v1/events` → SSE.
* Account pages: Bearer `GET/PATCH/DELETE /v1/me`, `GET /v1/me/export`.
* Cookie JSON `POST /v1/auth/flows {op,provider,return_to}` →
  `{id,url}`; `return_to` is a path the server accepts
  (`docs/single-origin.md`).
* Cookie JSON `POST /v1/auth/passkeys/{register,authenticate}/start {op,return_to}`
  → `{id,publicKey}` (WebAuthn base64url options). Finish:
  `POST .../finish {id,credential,label}` with standard JSON WebAuthn credential.
  Discoverable credentials and required user verification are set client-side
  and must also be enforced server-side.
* Cookie JSON `POST /v1/auth/recover/check {token}` → `{name}`, and
  `POST /v1/auth/recover/start {token}` → `{id,publicKey}`, finished like any
  registration. Only finishing uses up the link.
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
  runs only from a user gesture on the portal or an accounts page.

Refresh credentials are never available to JS.

## Validation

```text
pnpm --filter @danteb/accounts-client build
pnpm --filter @danteb/accounts-client check
pnpm --filter @danteb/accounts-client test
pnpm --filter @danteb/accounts-client test:browser:install
pnpm --filter @danteb/accounts-client test:browser
```

The Playwright Chromium/Firefox/WebKit suite uses the HTTPS address routed
to a local mock (no external accounts, provider or database). It tests that no page
or game creates an account, sign-in choices and return addresses, token audiences,
one session request at a time across games, updates between tabs, stale-refresh
retry, memory-only state and SSE leadership. Unit tests also cover the minimal
push payload and click-address allowlist. For intercepted WebKit requests, the mock
forwards cookies from the browser cookie jar because WebKit omits network-added
Cookie headers from interception. Thus the suite does not prove real network
SameSite enforcement.
It does **not** prove backend refresh-family rotation, real OAuth, WebAuthn
authenticator validation, encrypted push delivery, production Safari or real
TLS/cookie deployment behavior.
