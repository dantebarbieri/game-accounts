# Shared game accounts

Rust/axum accounts service, Postgres migrations, a game-server Rust client, pure
ratings/calibration logic, and browser clients for danteb.com games. This repository
does not deploy to the homeserver or change any game repository.

Use American English in authored UI text, documentation, comments and identifiers.
Run `node scripts/check-american-english.mjs` for the same common-spelling check
used by CI. Generated assets, dependency lockfiles and vendored code are excluded;
the check preserves narrowly listed external API names and legacy error-code
aliases instead of breaking their contracts. Regenerate static browser helpers
with `pnpm build` after editing their TypeScript sources.

Accounts and every game share one address, `https://games.danteb.com`. The portal
is at `/`, everything else here is under `/accounts`, and each game is at
`/{game}/`. [`docs/single-origin.md`](docs/single-origin.md) is the contract.
Service paths below, such as `/v1/ready`, start with `/accounts` on the public
listener. Internal paths do not.

## Packages

| Consumer | Package | Version |
|---|---|---|
| Rust game servers | `game-accounts` | `0.2.0` |
| Game calibration CLIs | `game-ratings` | `0.1.0` |
| Browser code | `@danteb/accounts-client` | `0.5.2` |
| Svelte | `@danteb/accounts-svelte` | `0.2.1` |
| React | `@danteb/accounts-react` | `0.2.0` |

Pin dependencies to the **full merged commit SHA**, not a moving branch. For Cargo:

```toml
game-accounts = { git = "https://github.com/dantebarbieri/game-accounts", rev = "<full-commit-sha>" }
game-ratings = { git = "https://github.com/dantebarbieri/game-accounts", rev = "<full-commit-sha>" }
```

The browser packages are a pnpm workspace. Build with `pnpm install && pnpm build`;
consume the built packages through the workspace, or `pnpm pack` each package for
an immutable tarball. See each package's README for its API. Tokens stay in memory;
game pages never read or send the refresh cookie.

## Service configuration

Run Postgres 17, then `cargo run -p accounts-server --bin accounts-server`.
Migrations run at startup. The public and internal listeners are separate routers:
the public router never exposes an internal write endpoint.

| Variable | Requirement |
|---|---|
| `DATABASE_URL` | Required Postgres connection string. Use a secret in production. |
| `ACCOUNTS_PUBLIC_URL` | HTTPS origin shared with the games; default `https://games.danteb.com`. No path or trailing slash. It is the token issuer and the passkey host. |
| `ACCOUNTS_PUBLIC_BIND` | Default `0.0.0.0:8080`. |
| `ACCOUNTS_INTERNAL_BIND` | Required **specific private-interface IP** and port, such as `172.30.239.2:8081`. Wildcard binding is refused. |
| `ACCOUNTS_GAMES_FILE` | Required path to the game configuration JSON below. |
| `ACCOUNTS_SIGNING_KEY_FILE` | Required Ed25519 PKCS#8 private PEM, mounted as a secret. |
| `ACCOUNTS_SIGNING_KID` | Unique identifier for the signing key. |
| `ACCOUNTS_NEXT_SIGNING_KEY_FILE` / `ACCOUNTS_NEXT_SIGNING_KID` | Optional next Ed25519 secret and unique key ID; configure both to prepublish a replacement. |
| `ACCOUNTS_ROTATE_KEY_FILE` | Required persistent, high-entropy refresh-rotation HMAC secret. Do not regenerate on restart. |
| `ACCOUNTS_VAPID_PRIVATE_KEY_FILE` | VAPID private key secret; enables Web Push delivery. |
| `ACCOUNTS_VAPID_PUBLIC_KEY` | Corresponding base64url public key exposed to the accounts page. |
| `ACCOUNTS_VAPID_SUBJECT` | VAPID contact URI; defaults to the accounts website. |
| `ACCOUNTS_ENGINE_BUILD_<GAME>` | Deployed immutable engine SHA; required when importing a calibration for that game. |
| `ACCOUNTS_RULES_VERSION_<GAME>` | Deployed rules version; required when importing a calibration. |
| `RUST_LOG` | Optional tracing filter. Request bodies, cookies and tokens are not logged. |
| `ACCOUNTS_TRUSTED_PROXIES` | Optional comma-separated exact proxy IPs (not CIDRs); only these peers may supply `X-Forwarded-For` for guest rate limiting. |

Game configuration (credentials are random values of at least 256 bits):

```json
[
  {
    "id": "pandemic",
    "display_name": "Pandemic",
    "url": "https://games.danteb.com/pandemic",
    "credential_file": "/run/secrets/pandemic_accounts_credential"
  },
  {
    "id": "stratego",
    "display_name": "Stratego",
    "url": "https://games.danteb.com/stratego",
    "credential_file": "/run/secrets/stratego_accounts_credential"
  }
]
```

Also configure `sorry`, `skyjo`, `fivecrowns`, `flip7` and `rage` the same way
before enabling those games. A game missing here has no tile on the
games page, and a tile appears as soon as its game is listed, so add a new game when
its site is up. Five Crowns rates its two rule sets apart:
`fivecrowns:ffa` and `fivecrowns:janet-ffa`. Each `url` must be
`ACCOUNTS_PUBLIC_URL`, `/` and the game's ID, which is also its token audience. Credentials are stored hashed in Postgres, and every internal
operation is scoped to the credential's game. Never expose port 8081 through the
reverse proxy. Mount the service on a dedicated internal network at its configured
IP, and connect only game backends to that network.

The reverse proxy terminates HTTPS and forwards `/`, `/sw.js`, `/manifest.webmanifest`
and `/accounts/...` to port 8080 with their paths unchanged. It must keep the
`__Host-acct_*` cookies away from the game servers. It also
disables response buffering/caching for SSE, and must preserve `Origin`. Set
`ACCOUNTS_TRUSTED_PROXIES` to its exact IP and have it append the actual client IP
to `X-Forwarded-For`. Untrusted peers cannot override their socket IP; malformed
trusted chains are rejected. Do not trust forwarded identity headers.
`/admin` mutations require the application's
owner check and recent passkey reauthentication; optional outer Authelia auth is
not a substitute. Monitor `GET /v1/ready`.

SIGTERM/Ctrl-C stops both listeners and ends public and internal SSE bodies through
the same shutdown signal, so connected event subscribers do not hold deployment
shutdown open. Clients reconnect with their last event cursor; internal subscribers
receive a fresh snapshot. Allow a short graceful-stop window for ordinary in-flight
requests rather than waiting for long-lived event connections.

### OAuth and passkeys

Register these exact production redirect/callback URLs with the providers:

* Discord: `https://games.danteb.com/accounts/oauth/callback/discord`
* GitHub: `https://games.danteb.com/accounts/oauth/callback/github`
* Google: `https://games.danteb.com/accounts/oauth/callback/google`

For another address, replace only the origin. A provider remains disabled
when either its client ID or client secret is unset. Provider identities use only
the provider's stable subject: no email, name or picture is imported, and accounts
are never automatically merged. Google ID tokens are signature/issuer/audience/
nonce checked; all callbacks use PKCE and one-use, browser-bound flows.

Set `ACCOUNTS_OAUTH_DISCORD_CLIENT_ID` / `ACCOUNTS_OAUTH_DISCORD_CLIENT_SECRET`,
`ACCOUNTS_OAUTH_GITHUB_CLIENT_ID` / `ACCOUNTS_OAUTH_GITHUB_CLIENT_SECRET`, and
`ACCOUNTS_OAUTH_GOOGLE_CLIENT_ID` / `ACCOUNTS_OAUTH_GOOGLE_CLIENT_SECRET`.
Each accepts a `_FILE` suffix to read a mounted secret instead.

Signing-key state is durable in Postgres. Configure the next secret to publish
its public key at least 24 hours before normal activation; the previous public
key remains available for 15 minutes. An emergency rotation removes the
compromised key immediately and revokes every session it ever signed. Removed
keys cannot be restored by restarting with stale environment variables.

Passkeys use the site's host as RP ID, its exact HTTPS origin,
discoverable credentials and required user verification. Ceremonies run on the
accounts pages. A passkey works only on the host that created it, so
`passkeys.rp_id` records that host and other hosts' passkeys are ignored. Refresh cookies are host-only, Secure,
HttpOnly and SameSite=Lax. All cookie JSON endpoints require the site's exact
Origin and JSON content type, and nothing sends CORS headers.

### Browser setup

Use the framework-neutral client with the game's ID. It calls the service directly
and takes one Web Lock, shared by every tab and game, around each cookie change.

Opening a page never creates an account. `POST /v1/session/ensure` answers
`{"account":null}` to someone signed out, and only `POST /v1/session/guest`, behind
a button that says so, makes a guest. Signing out leaves the visitor signed out.

Web Push opt-in happens on the accounts page: invite alerts from the games page,
turn reminders per game in settings. iPhones allow it only from a Home Screen
icon, which has its own cookies, so the page explains saving and signing in. The service worker at `/sw.js`
handles all games. Endpoint validation is repeated at subscribe and send, with a
fixed push-host allowlist, public-address filtering, pinned DNS resolution, no
proxies or redirects, a 10-second timeout, and bounded responses. Payloads contain
only game, match and notification kind, plus the room code for a turn or the
sender's name for an invite, encrypted with RFC 8291 and signed with VAPID. A turn
alert opens `/{game}/rooms/{room_code}`, or `/` if the room code is missing or not
letters, digits, `-` and `_`. HTTP 404/410 (after its first ten minutes) and five consecutive failures remove
the subscription.

Account pages adapt to light/dark mode and mobile screens. Guests save their
existing identity with a discoverable passkey (`upgrade`), then can sign in from
another device with the ordinary passkey login prompt (including its phone/QR
option). Settings expose enabled providers from `/v1/config` only; unconfigured
OAuth providers have no visible buttons. Profile edits send changed fields only.
An empty or null `flag` clears it; validation identifies `name` or `flag`, and
legacy-reserved names point to the Skyjo claim page without merging accounts.

Games can put the framework-neutral `<accounts-header>` at the top of their
page and assign their shared `AccountsClient` to its `client` property. It shows
the identity, guest/saved status, save/sign-in, settings and sign-out controls,
and for signed-out visitors "Sign in" and "Continue as guest". See
`packages/client/README.md` for the registration, framework integration and
lifecycle contract.

## Game-server integration

The `game-accounts` crate verifies Ed25519 access tokens offline with issuer,
audience, expiry, key ID and admission-denylist checks. A WebSocket's first message
is `Hello` within five seconds; tokens do not belong in URLs. Start its health
poller, events consumer and ledger delivery worker, and close affected sockets
on revocation/suspension/key removal.

Configure `ACCOUNTS_INTERNAL_URL`, `ACCOUNTS_PUBLIC_URL`, `ACCOUNTS_GAME_ID`,
`ACCOUNTS_CREDENTIAL_FILE` and `STATE_DIR` in game servers. Persist the JWKS cache.
A cold start without usable keys fails closed.

Ledger calls borrow the game's transaction and return **Staged, not durable**.
Commit the action and ledger item together before broadcasting. The delivery
worker reads only committed rows, preserves open/outcome/terminal FIFO order,
parks 422 responses, retries transport failures, and retains the ledger until its
terminal acknowledgment. SQLite uses WAL and FULL synchronization; Postgres
uses the caller's existing game database. Run just one delivery worker per store.

Queue rooms must use acknowledged queued-open before gameplay starts. Unknown,
expired or superseded request IDs cannot alter another reservation. Games that
resume after a crash do not abandon their matches; a pending terminal result
always replays the exact committed result.

`penalties_allowed()` is true only in fresh `Up`. Startup, the first failed
health poll and a stalled poller suppress penalties. Clock credit uses the union
of outages, so overlapping server/accounts downtime is not counted twice.

Internal match payloads have `pool`, `rules_version`, `source`, `variant`, `rated`,
`request_id`, `room_code` and `seats:[{seat,account_id}]`. Bots use their bot account
ID; repeated bot strategies may occupy several seats, but a human cannot.
Any bot seat makes the whole match casual in every pool, including Pandemic bot
teammates: open returns `rated_at_open:false` with reason `bot_present`, even when
`rated:true` was requested. Use `source:"room"` for bot rooms. Results use:

```json
{
  "payload": {
    "placements": [{"seat": 0, "place": 1}, {"seat": 1, "place": 2}],
    "ended_at": "2026-12-10T00:00:00Z",
    "duration_secs": 120,
    "moves": 12,
    "extra": {}
  }
}
```

Pandemic results require `extra:{"difficulty":"<configured difficulty>","won":true}`.
Missing fixed anchors make a result explicitly unrated (`missing_calibration`),
not lost. Late and short results are stored; shortness affects eligibility only,
and forfeits are exempt. Bot ratings are fixed, calibrated profile comparisons,
never live rating opponents or human leaderboard entries. Historical
recompute uses recorded fixed-anchor snapshots and preserves fixed rows.

Game history is a separate, idempotent report: `PUT /internal/v1/history/{local_ref}`
staged with `StoreTx::report_history` in the transaction that ends the game. It
covers every started game with at least one saved account, including casual,
abandoned and forfeited games and anonymous seats. Each game also serves
`/replay/{local_ref}` with participant-only `/api/replays` access. The full
contract, product rules and owner-only `/v1/me/history` and `/v1/me/activity`
APIs are in [`docs/history.md`](docs/history.md). Players can make public links to
finished replays; that contract is in [`docs/replay-links.md`](docs/replay-links.md).
Games played in person and scored by hand can be saved from the browser, unverified
and without a replay, and shared with the other players by claim links; see
[`docs/manual-games.md`](docs/manual-games.md).

## Administration

Run these inside the accounts container with its environment and secrets:

```sh
accounts-admin grant-owner <account-uuid>
accounts-admin recovery-link <account-uuid>
accounts-admin bots sync --manifest bots.json
accounts-admin calibration import calibration.json
accounts-admin recompute stratego:1v1
accounts-admin void <match-uuid> "<reason>"
accounts-admin void-bot-matches
accounts-admin sync-games
accounts-admin games accepting-new sorry off
accounts-admin games accepting-new sorry on
accounts-admin rotate-keys <next-kid>
accounts-admin rotate-keys <next-kid> --compromised <compromised-kid>
```

`recovery-link` prints a link that lets a saved account add a passkey, for someone
who has lost theirs. Send it privately: whoever opens it first gets the account. It
works once, for 7 days, and replaces the account's previous link. Using it signs
the account out everywhere else and is recorded in the audit log.

After deploying the bot-casual policy, run `accounts-admin void-bot-matches` once
against the accounts database. It atomically voids historical rating-bearing
matches with any `bot_at_open` seat (including Pandemic), marks their results
unrated, and uses the existing ordered recompute under pool locks to rebuild human
ratings without those events. Event rows remain as audit history but cannot replay.
Fixed bot ratings, calibration imports and Pandemic virtual opponents are
preserved. The command prints `bot_matches_voided`; rerunning is safe and reports
zero when there are no new affected matches. No game database access is needed.

For deploy drains, persist `games.accepting_new=false` **before** draining the
game's own rooms. A game backend can instead call
`AccountsClient::set_accepting_new(false).await?` (`true` to resume), which sends
`POST /internal/v1/accepting-new` with `{"accepting_new":false}` using its own
game credential. It can change only its own flag; no game ID is accepted.
Wait for success before proceeding: the client returns HTTP/transport errors
and does not queue this control in the match ledger. The flag survives service
restarts and game config synchronization. New enqueues, proposals from existing
queues and ready-check room dispatch are stopped while off; already-dispatched
room requests and active matches are not canceled. The game must still enforce
its local drain gate for in-flight room creation and wait for active rooms.
Resuming matchmaking is explicit; restarting the game does not toggle the flag.

Bot manifests contain `{game,bots:[{strategy,version,name,description}]}`. Bots
have no login, sessions, friendships, blocks, reports, invites or presence; these
constraints are also enforced by Postgres. Retirement preserves their account
and history. Calibration imports must pass their acceptance evidence and match
the configured deployed engine/rules version. Game-specific simulation engines,
bot manifests and deployment are later rollout phases.

Names are ASCII, unique without regard to case, and rate-limited to one rename
per 30 days; old names are held for 90 days. Avatars are ISO country flags or a
curated emoji set, never uploaded/provider images. Ratings are public. Social
lists are owner-only, and blocking removes friendship/invites and prevents
pairing.

Deleted accounts retain pseudonymous match references so opponents' ratings
remain valid. Credentials and sessions are removed, profiles show "Deleted
player", and data may remain in backups for up to 28 days. Backups and a restore
rehearsal must be configured before production launch; this repository does not
change the homeserver backup list.

## Skyjo legacy accounts

The additive accounts migration `0003_skyjo_legacy.sql` supports Skyjo migration
007's `legacy_account_map`. **Verify a restore into a scratch database before
importing real users.** The CLI requires `--restore-verified` as an explicit
acknowledgment of this gate. This repository does not run the production import,
modify Skyjo's database, move Skyjo roles, or backfill game history.

Use a read-only Skyjo database credential, supplied through an environment
variable rather than a command-line URL:

```sh
# DATABASE_URL points to accounts; SKYJO_DATABASE_URL points to the source.
accounts-admin legacy import-skyjo --database-url-env SKYJO_DATABASE_URL --restore-verified
# Alternatively, read a protected JSON export:
accounts-admin legacy import-skyjo --file /run/secrets/skyjo-users.json --restore-verified
```

The source query is `SELECT id,username,password_hash FROM public.users ORDER BY id`,
inside a read-only transaction. The export is a JSON array with exactly those
three fields (UUID `id`, exact case-sensitive `username`, Argon2 PHC
`password_hash`). For example, generate it with a read-only `psql` session using
`SELECT coalesce(json_agg(u),'[]') FROM (SELECT id,username,password_hash FROM public.users ORDER BY id) u`.
Treat the export as a password-secret backup: protect it, never commit it, and
remove it securely after import. Only Argon2 hashes supported by Skyjo's
`argon2 = 0.5` implementation are accepted, with bounded cost parameters
(memory at most 64 MiB, iterations at most 10, parallelism at most 8).

Import creates `legacy_unclaimed` accounts without sessions or login methods.
Valid available names are retained; case-insensitive collisions, reserved names
and invalid old names get `skyjo-<n>` placeholders and require a new name at
claim. The exact old username is preserved for password lookup. The entire batch
is transactional. Retrying preserves every existing UUID mapping and never
restores a claimed or purged hash; changed usernames for an imported UUID are
rejected. CLI output contains counts, never hashes.

Skyjo fetches mappings from its backend using its normal per-game credential:

```http
GET /internal/v1/legacy/skyjo/map?limit=500
Authorization: Bearer <skyjo-game-credential>
```

The response is
`{"mappings":[{"legacy_user_id":"<uuid>","account_id":"<uuid>"}],"next_cursor":"<uuid-or-null>"}`.
Send the returned UUID as `after` until `next_cursor` is null (JSON null, not the
string `"null"`). Limits are 1–1000; default 500. Only the `skyjo` credential can
read this internal-only endpoint; it never exposes hashes or usernames. After a
completed import, Skyjo should insert these immutable pairs into
`legacy_account_map`, verify any existing pairs agree, then perform its own
transactional seat/stat/role backfill. Restart the scan from the beginning after
any additional import; UUID cursors are not a change feed.

Users visit `https://games.danteb.com/accounts/claim/skyjo` and:

1. POST exact old username/password and optional replacement `name` to
   `/v1/auth/claim/skyjo`, with an optional `return_to` path on this site
   (default `/`). This is a cookie/class-A JSON endpoint:
   exact site `Origin`, JSON content type, no CORS.
2. The password proof sets a Secure, HttpOnly, host-only browser-flow cookie,
   valid for 10 minutes. It grants no session or API access. Exchange it once
   using `op:"claim"` at `/v1/auth/flows` (OAuth) or
   `/v1/auth/passkeys/register/start`, preserving the same `return_to`.
3. Finish the normal OAuth/passkey ceremony with the flow cookie. Only a
   **new** credential can attach; a credential belonging to any existing
   account cannot be moved or merged. Claim, credential attachment, hash
   erasure, flow consumption and login commit atomically. The previous guest
   session is revoked, but its account/history is not merged.

Wrong/unknown/claimed/expired credentials return `legacy_claim_denied` (401).
`legacy_rename_required` (400) asks for a valid available replacement name.
Attempt limits are persisted: five per exact username per fixed 15-minute window
and 20 per IP per fixed hour; 429 means throttled. Ten failed passwords lock that
legacy user for one hour. IP and username rate-limit identities are keyed hashes;
the existing exact trusted-proxy configuration applies. Argon2 work is bounded
and runs off the async executor.

The 90-day claim window starts with the first nonempty import and is not extended
by retries or later batches. Expired claims fail immediately, including pending
ceremonies; remaining copied hashes are purged at startup and within one minute
of closure while the service runs. `accounts-admin legacy purge-skyjo` runs this
expiry-only purge manually. Claimed hashes are erased in the claim transaction.
Unclaimed accounts and immutable mappings remain. Skyjo's original
`users.password_hash` is deliberately untouched for its separate 30-day rollback
window; its eventual removal belongs to Skyjo's cutover migration. Hashes may
remain in backups for up to 28 days after their respective removal.

## Development and verification

Requires Rust stable, OpenSSL development headers/pkg-config, Node 24, pnpm
10.32.1 and Docker Compose. Windows can use Docker through WSL.

```sh
docker compose -f compose.dev.yml up -d --build
docker compose -f compose.dev.yml exec -T fake-pandemic python /smoke.py
docker compose -f compose.dev.yml down -v
```

The isolated dev stack has Postgres, the accounts service and two fake game
backends. Public HTTP is localhost:58080; Postgres is localhost:55440. Dev HTTPS
origins are used in Origin/cookie contracts; the smoke explicitly replays Secure
cookies over its private local transport. It exercises signed out -> guest -> fake OAuth
upgrade -> ready check -> acknowledged open -> result -> public rating, plus
idempotency and cross-game access isolation. Never enable `dev-fake` in a
production build; it additionally requires `ACCOUNTS_DEV_FAKE=true` and a localhost
address.

CI runs formatting, strict Clippy, Rust unit/property/golden tests, real Postgres
integration tests, SQLite forced-process-kill recovery, the three-engine headless
browser matrix, package type/build checks, and the complete dev-stack smoke.
The `game-ratings` crate pins `skillratings = "=0.29.3"`.

For local Rust integration tests, provide `DATABASE_URL` for a disposable database
whose user can create test databases, plus ephemeral signing and rotation key
files and `ACCOUNTS_SIGNING_KID`. Set `ACCOUNTS_DEV_FAKE=true` for the local fake
OAuth test. Postgres-specific ignored library tests are
executed explicitly in CI, not silently counted as passing:

```sh
cargo test --workspace --all-features --locked
cargo test -p accounts-server --all-features --lib -- --ignored
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
pnpm install --frozen-lockfile
pnpm build && pnpm check && pnpm test
pnpm --filter @danteb/accounts-client test:browser:install
pnpm --filter @danteb/accounts-client test:browser
```

The browser tests' mock site listens on port 4310. If that port is taken, set
`ACCOUNTS_MOCK_PORT` to a free one.

Real-provider consent, physical passkey devices, push-vendor delivery and actual
Safari are not replaced by the fake-provider/headless tests. Validate their
production registrations and devices before public launch. Correspondence seeks,
challenges and game-owned clocks/resume are later phases; Phase 1 provides their
shared health, ledger, turn and push foundations.
