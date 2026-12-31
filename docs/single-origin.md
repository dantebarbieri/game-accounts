# One address for every game

Everything moves to `https://games.danteb.com`. Accounts, the seven games and
the homeserver proxy must follow this contract and switch over together.

All game frontends become trusted accounts code: browsers isolate by host, not
by path. That is a deliberate trade for simpler sign-in.

## Addresses

| Path | Served by |
|---|---|
| `/` | Accounts: the games portal |
| `/sw.js`, `/manifest.webmanifest` | Accounts: portal app and alerts |
| `/accounts/...` | Accounts: pages, `/accounts/v1/...` API, `/accounts/static/...` |
| `/{game}/...` | that game, with `/{game}` removed by the proxy |

Game paths are the registry IDs: `skyjo`, `sorry`, `pandemic`, `stratego`,
`fivecrowns`, `flip7`, `rage`. `/{game}` redirects to `/{game}/`.

`ACCOUNTS_PUBLIC_URL` stays a bare origin, `https://games.danteb.com`. It is the
token issuer and the passkey host. The `/accounts` prefix is fixed in the
service and client. In `games.json`, `origin` is replaced by `url`, for example
`https://games.danteb.com/skyjo`, without a trailing slash. It must be exactly
`ACCOUNTS_PUBLIC_URL`, `/` and the game's ID. The database column keeps its old
name, `games.origin`. In `/accounts/v1/config`, each `game_options` entry has
`url` instead of `origin`, and the old `games` map is gone. Internal APIs do not
change, but `ACCOUNTS_PUBLIC_URL` must change in every game server too, because it
is the token issuer.

## Proxy

Nginx Proxy Manager terminates HTTPS and sends the host to Caddy, which routes
paths. Caddy removes the `__Host-acct_*` cookies from every game request, and
passes the client address so rate limits still see the real visitor. It never
logs query strings, because some games put seat tokens in WebSocket URLs.

## Sessions

- The browser client calls `/accounts/v1/session/...` directly. There is no
  frame, popup, `postMessage` or CORS.
- Requests name their audience with `game` (a registry ID) instead of
  `embedder_origin`. The exact `Origin` and JSON checks stay.
- One Web Lock, `acct-session`, covers cookie changes in every tab and game. One
  BroadcastChannel, `accounts-session-invalidated`, tells other tabs that the
  session changed.
- `return_to` is a path on this site: `/`, anything under `/{game}/` for a known
  game, `/accounts/settings`, `/accounts/history` or `/accounts/manual/claim`
  (see `docs/manual-games.md`), each with an optional query
  and no fragment. Everything else is refused.
- Admin and sign-in method changes still need a recent passkey check.

### Guests are never created by accident

Opening any page while signed out leaves the visitor signed out:

- `POST /accounts/v1/session/ensure` returns `{"account": null}` when there is
  no live session. It never creates an account.
- `POST /accounts/v1/session/guest` creates a guest, only from a button that
  says so. With a live session it returns that session's account.
- Signing out leaves the visitor signed out, not in a new guest.
- The client reports `status: "ready", account: null`. `getToken()` then rejects
  with code `signed_out` and never prompts or creates anything.
- Signed-out pages lead with "Sign in". "Continue as guest" is secondary.
  Creating a new saved account is a separate, clearly named action.
- Without an account, visitors can still see a player's public profile and create
  a party link. Inviting friends and matchmaking need an account.
- Signing in from a guest says which guest is being left, and never merges.

Games keep letting people play by name without an account.

## Passkeys and getting back in

Passkeys belong to one host, so existing ones stop working. Accounts, history,
ratings and friends keep their IDs and are untouched.

- `passkeys.rp_id` records each passkey's host. Existing rows are
  `accounts.danteb.com`. Sign-in, method lists and last-method checks use only
  the current host. Old rows are kept so a rollback works.
- `accounts-admin recovery-link <account UUID>` prints a single-use link valid
  for 7 days: `https://games.danteb.com/accounts/recover#<token>`. Only its hash
  is stored. A new link replaces the account's previous one.
- The page shows the account's name, then adds a passkey. Finishing uses up the
  link, signs out the account's other sessions and writes an audit entry.
  Opening the page alone uses up nothing.
- The page sends the token in a JSON body to `/accounts/v1/auth/recover/check` and
  `/accounts/v1/auth/recover/start`, then finishes like any new passkey.

## Game frontends

- Build with base path `/{game}/`. Links, assets, API calls, WebSockets, invite
  and replay links, and router matching all include it. Game servers keep their
  root routes.
- The service worker is served from and scoped to `/{game}/`. It must only read
  or delete caches with its own game's prefix. `caches.keys()` now lists every
  game's caches.
- An online game is at `/{game}/rooms/{room_code}`. Turn alerts open that page, or
  switch to it if it is already showing. Room codes are 1 to 32 letters, digits,
  `-` or `_`; with any other code the alert opens `/`.
- Links to shared replays are `/{game}/shared/{token}`. The page's `Link` header
  names `/{game}/api/shared/{token}`. See `docs/replay-links.md`.
- The manifest `id`, `start_url`, `scope`, icons and shortcuts use `/{game}/`.
- Prefix `localStorage`, `sessionStorage`, IndexedDB, `BroadcastChannel` and Web
  Lock names with the game. A shared `theme` key is fine if its values match.
  Never call `localStorage.clear()`.
- "All games" links to `/`.

## Old addresses

Each old host redirects to the same place under its new path, keeping the rest
of the URL, so replay links sent earlier still open. Its old service worker URL
instead serves a worker that deletes that host's caches, unregisters itself and
reloads open pages. Otherwise installed games would keep opening their cached
version.

Browser data on old hosts does not move: unfinished local games, settings,
unsent local results, online seats and alert sign-ups.

## Switching over

1. Merge everything without deploying. Pause other game deploys.
2. Back up both Postgres databases and every game's state.
3. Wait for running online games to finish.
4. Deploy Accounts, the games and Caddy together, then change the proxy hosts.
5. Create Dante's recovery link first and check sign-in, history, a live game,
   and an old installed app.
6. Create the other accounts' links.

To roll back, stop Accounts and run this in its database, because the previous
release refuses to start when it finds a migration it does not know:

```sql
DELETE FROM _sqlx_migrations WHERE version = 6;
```

Then restore the previous pins, `games.json`, `ACCOUNTS_PUBLIC_URL` and proxy
hosts. The database changes are additive, and old passkeys work again on the old
host. Deploying this release again reapplies the migration safely. Releases from
this one on accept newer migrations, so later rollbacks do not need this step.
