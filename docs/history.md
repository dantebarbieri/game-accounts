# Game history, activity feed and replay links

Status: contract v1 (`HistoryReport.schema = 1`), crate `game-accounts` 0.2.0,
`@danteb/accounts-client` 0.2.0.

## Product rules

- Only **full (saved) accounts** get history. Guest, anonymous and logged-out
  seats are stored as unlinked seats (a name snapshot at most) and never get
  history rows or activity. Spectators are never seats.
- History and activity are **private to their owner**. No endpoint accepts
  another account's id. Public profiles no longer list recent games.
- A game is recorded only once it **started and had at least one human
  action**. Lobbies that never started are not reported.
- Per-seat outcome:
  - `result`: `win` | `loss` | `draw` | `none`. Pandemic uses the team result
    for every seat. In multi-player games a shared first place is `draw`.
    `place` (1..n) is set whenever the game ranks seats.
  - `end`: `completed`; `forfeit` (this seat resigned, timed out, or was
    forfeited after a disconnect); `opponent_forfeit` (another seat forfeited;
    this seat's result is still computed normally); `abandoned`.
  - Game `end` is `abandoned` when the game ended **without** a result (room
    reaped, unrecoverable, no-contest, Sorry turn cap). Then every seat has
    `result: none` and `end` other than `completed` (normally `abandoned`).
    Otherwise game `end` is `completed` and no seat may use `abandoned`.
  - A Pandemic host returning to the lobby mid-game is a team `loss` with
    every seat `end: forfeit` (as ratings already treat it).

## Private performance estimates

After analyzing the signed-in player's completed game or private replay, use
`client.api('/v1/me/reviews/{game}/{local_ref}', {method:'PUT', body:JSON.stringify(review)})`.
Example: `{"seat":0,"version":"v1","decisions":22,"rating":1650,"lower":1480,"upper":1820}`.
Use the history seat index, a positive decision count and integer Elo estimates.
Version identifies a comparable analyzer and calibration (1–64 ASCII letters,
digits, periods, hyphens or underscores; include `team` for team estimates).
Skip shared views and estimates with insufficient evidence. Saving is best effort:
the response is `{}` or 404 if the caller's final report isn't available for that
seat yet. Opening the private review again can safely repeat the write.

The unverified browser summary replaces the caller's own `review` on that history
entry. It appears in private list, detail and export responses and disappears with
the entry. It never enters matchmaking, official ratings or shared scorecards.
Filters return `trends` with up to 20 recent estimates per game, newest first,
restricted to the analyzer version of the most recently played reviewed game.
The page averages up to ten and compares two complete groups of ten when available.
`points` parallels `ratings` for each trend. Each point contains the history
`id`, original `ended_at`, `rating`, `lower`, `upper`, `decisions`, `result`,
opponent display names and nullable `replay_url`. It is scoped to the caller's
own seat. Opening an old review adds that game at its original position;
reopening it updates the same point. Expand a game to see the dated chart,
select a result and open its replay. The list separates the ten contributors
to the current mean from earlier results. Games without estimates stay in
history and do not count as zeroes.

## Internal API (game server to Accounts)

`PUT /internal/v1/history/{local_ref}` on the internal listener, with the
game's existing credential (`Authorization: Bearer <credential>`).

- `local_ref` is the game's UUID for the game, the same value used for
  `/internal/v1/matches/{local_ref}` and `/api/replays/{local_ref}`.
- Independent of the match/ratings flow: no prior `open` is needed, and a game
  with anonymous seats can (and should) be reported.
- Idempotent by `(game, local_ref)` over the canonical JSON body:
  - first time: `200 {"status":"stored"}`
  - identical retry: `200 {"status":"duplicate"}`
  - no seat is an active full account after normalization:
    `200 {"status":"ignored"}` and nothing is stored (logged-out and
    guest-only games, including matchmade guests reported as `full`)
  - different body: `409 {"error":"history_conflict"}` (the crate logs and
    acknowledges)
  - invalid body: `422 {"error":"invalid_history"}` (the crate parks it)
  - bad credential: `401`
- An unknown, guest, deleted or non-full `account_id` on a `full` seat is
  downgraded to an unlinked `guest`/`anonymous` seat rather than rejected. A
  bot seat keeps its `account_id` only if it is one of **this game's** bot
  accounts (`/internal/v1/bots`). The same full account in two seats is 422.
- Older games that do not send reports still get basic history: when a match
  is finalized via `/result` (or a forfeit-synthesizing `/abandon`), Accounts
  derives a metadata-free row (`source: "match"`, replay availability
  unknown). A later report for the same `local_ref` replaces it once; activity
  is not duplicated.

Body (`game_accounts::HistoryReport`); timestamps are RFC 3339 (the crate
serializes its Unix-second fields that way):

```json
{
  "schema": 1,
  "started_at": "2026-12-14T19:00:00Z",
  "ended_at": "2026-12-14T19:20:00Z",
  "duration_secs": 1200,
  "moves": 84,
  "end": "completed",
  "rated": false,
  "pool": "stratego:casual",
  "variant": "stratego",
  "rules_version": "2",
  "engine_build": "field-tactics-server/9e5494f",
  "score_order": "asc",
  "seats": [
    {
      "seat": 0,
      "account_id": "uuid or null",
      "kind": "full | guest | anonymous | bot",
      "display_name": "Ada",
      "bot": {"strategy": "stratego-general", "version": "1", "difficulty": "general"},
      "result": "win | loss | draw | none",
      "place": 1,
      "end": "completed | forfeit | opponent_forfeit | abandoned",
      "score": 37,
      "scores": {"total": 37, "rounds": 6},
      "side": "South",
      "facets": {"color": "Red"}
    }
  ],
  "metadata": {"end_reason": "flag_captured"},
  "facets": {"difficulty": "heroic", "players": 4},
  "replay": {"available": true, "format": 1, "sha256": "<64 hex>", "bytes": 12345}
}
```

Limits and rules:

- 1 to 8 seats with unique non-negative seat numbers. `bot` is present iff
  `kind == "bot"`. Omit `display_name` for bots and full accounts if you like;
  Accounts shows the live account name for linked seats.
- `rules_version` (1 to 100 characters) is the game's `RULES_REV`.
  `engine_build` (up to 200 characters) is the exact build that produced the
  replay. Together with `replay.format` these pin what is needed to render
  an old replay.
- `score` is the game's primary number for sorting and range filters.
  `score_order` says which direction is better (`asc` = lower is better).
  `scores` holds up to 16 named finite numbers; keys match `[a-z0-9_]{1,32}`.
- `facets` (report-level, then per-seat, merged with the seat's `side` as
  `side`) are exact-match filter values: up to 16 keys `[a-z0-9_]{1,32}`,
  values string (at most 64 characters), number or bool.
- `metadata` is a JSON object, at most 16 KiB serialized, shown on the detail
  view. Put typed per-game details here.
- `replay.available` must be a bool. `sha256`/`bytes` describe the stored
  `ReplayBundle.bundle` string (`ReplayRef::for_bundle`). Accounts stores only
  this reference; the game keeps the bundle.
- `ended_at` may be at most 10 minutes in the future; `duration_secs` at most
  60 days.

### Rust crate (`game-accounts` 0.2.0)

```rust
let mut tx = store.begin().await?;
// ... final action, write_replay(...), report_result(...) as today ...
client.report_history(&mut tx, local_ref, &report).await?; // or tx.report_history
tx.commit().await?;
```

- `StoreTx::report_history` stages the report in `accounts_history_outbox` in
  the caller's transaction. A rollback publishes nothing. Restaging an
  identical report is a no-op; a different one is `RecordError::Conflict`.
  Basic shape errors are `RecordError::Invalid`.
- The existing delivery task (`AccountsClient::start`) also drains the
  history outbox. It retries with exponential backoff capped at 5 minutes
  (Accounts down never blocks play), acknowledges 2xx/409, and parks on 422
  (`Store::is_history_parked`, `Store::unpark_history`). The row is deleted
  after acknowledgment. `Store::history_report(id)` reads a pending one.
- `ReplayRef::for_bundle(&ReplayBundle)` and `ReplayRef::unavailable()` build
  the replay reference. `FakeAccounts::history(id)` and `history_count()` support
  game tests.
- The table is created on `Store::connect`; no game migration is needed.

## Public API (owner only, bearer token with `accounts` audience)

- `GET /v1/me/activity?limit=&cursor=&kind=` returns
  `{items:[{id,kind,other:{id,name}|null,game,game_name,history_id,payload,created_at}],next_cursor}`,
  newest first. Kinds:
  - friends: `friend_request_sent`, `friend_request_received`,
    `friend_accepted`, `friend_declined` (decliner only),
    `friend_request_canceled`, `friend_removed`
  - blocks: `blocked`, `unblocked`
  - games: `game_finished`
  - account: `name_changed`, `sign_in_method_added`,
    `sign_in_method_removed`, `account_saved`, `skyjo_claimed`,
    `signed_out_everywhere`
- `GET /v1/me/history` returns `{items, next_cursor}`, filtered and paginated
  by keyset on the server. Query parameters:
  - `game`, `result`, `end`, `opponent` (account id), `difficulty`,
    `bot_strategy` can each be repeated; values within one key match any
    (OR).
  - `from`, `to` (RFC 3339, end exclusive), `rated`, `vs` (`any`, `human` or
    `bot`), `score_min`, `score_max`, `duration_min`, `duration_max`, `place`.
  - `f.<facet>=<value>` (exact match) and `smin.<key>` / `smax.<key>` (score
    ranges).
  - `sort` (`ended_at` by default, `duration` or `score`), `order` (`asc` or
    `desc`), `limit` (at most 100, default 25), `cursor` (opaque; only valid
    with the same sort and order).
  - Sorting by score lists only scored games.
- `GET /v1/me/history/{id}` returns the full detail (players, metadata,
  `rules_version`, `engine_build`, `replay`, `replay_url`, `source`,
  `recorded_by`, `manual`). It returns 404 unless the caller has an entry for it.
- List and detail items have `source`: `report` or `match` for verified games,
  `manual` for games scored by hand, which are unrated, have no replay
  (`replay_url` null) and name their recorder in `recorded_by`. See
  [`manual-games.md`](manual-games.md). `DELETE /v1/me/history/{id}` takes a
  claimed manual game out of the caller's history.
- `GET /v1/me/history/filters` returns the values present in the caller's own
  history (games, opponents, difficulties, strategies, facets, score keys).
- `GET /v1/me/export` now includes `history` and `activity`.
- The accounts site serves the browser at `/history`; settings shows the
  feed.

`@danteb/accounts-client` 0.2.0 adds `getActivity`, `getHistory(filter)`,
`getHistoryEntry`, `getHistoryFilters` and `historyQuery`. Games do not need
it for reporting.

## Browser-played games (local games against the computer)

Some games run single-player games entirely in the browser (the engine and bot
run in a worker, as with Stratego `/play`). The game server never sees them,
so the browser submits the finished game to **its own game server**. That
server verifies it by replaying it with the same engine, then stores and
reports it through the normal internal API above. Accounts' API is
unchanged; games never post history to Accounts from the browser.

Scope:

- Recorded: finished local games between one signed-in **full** account and
  computer opponents, including the human resigning (`forfeit`).
- Not recorded: guests or logged-out players; pass-and-play (several people
  on one device, so the signed-in person's side is unknown); games closed
  before they end (no abandoned local games).
- Exception, co-op Pandemic: every seat shares the team result, so a local
  game with several person-controlled seats **is** recorded. Typically one
  person plays several roles, though it can also be people sharing the
  device. The signed-in account is credited on `human_seat`. The other
  person-controlled seats are reported as `kind: anonymous` with their role
  as `display_name`. Computer teammates stay `bot`. The report adds facet
  `"humans_on_device": <count>`.

### Game server endpoint: `POST /api/history/local`

This is same-origin on the game. It needs `Authorization: Bearer <game token>`,
from `getToken("game")`. The body is JSON, at most 1 MiB.

```json
{
  "schema": 1,
  "client_game_id": "uuid v4 created in the browser when the game starts",
  "rules_rev": 2,
  "engine_build": "build string of the WASM engine that played it",
  "started_at": "RFC 3339",
  "ended_at": "RFC 3339",
  "human_seat": 0,
  "record": { "...": "game-specific complete record: config, seed, setups, actions" }
}
```

Server behavior:

1. **Authentication**
   - No or invalid token: `401`.
   - A guest's token: `200 {"status":"ignored"}`, and nothing is stored.
2. **Identity and idempotency**
   - `local_ref = UUIDv5(9d3b5c1e-2f4a-4b8e-9a61-6c0d7e2f4a10, "<game_id>:<account_id>:<client_game_id>")`.
   - Resubmitting the same body returns
     `200 {"status":"duplicate","local_ref","replay_url"}`.
   - A different body for the same `local_ref` returns `409`.
3. **Verification:** replay `record` from its seed and config with the
   server's engine, checking every action for legality. The game must have
   reached a terminal state, or ended with the human seat resigning. Failures:
   - `422 {"error":"invalid_record"}` for an illegal, incomplete or
     inconsistent record.
   - `422 {"error":"unsupported_rules"}` when this server cannot replay
     `rules_rev`.
   - The computer's moves are checked for legality only. They are not
     re-derived, so a player can only falsify their own casual history.
4. **Storage:** in one transaction, store the game like a finished server
   game (room, actions, replay bundle) and stage `report_history`:
   - The human seat is `kind: full` with the account. The computer seats are
     `kind: bot` with the bot account id (from `/internal/v1/bots`), strategy
     and difficulty.
   - `rated: false`.
   - `pool` is the game's casual pool.
   - Facet `"mode": "local"`.
   - `replay` is `ReplayRef::for_bundle`.
   - Other fields follow the normal semantics.
5. **Response:** `200 {"status":"stored","local_ref","replay_url":"/replay/<local_ref>"}`.
   Replay access follows the normal participant rule; the submitter is the
   only account.
6. **Timestamps:** the client clock is untrusted. Clamp `ended_at` to the
   server's receive time. Use `started_at` only if it is earlier than
   `ended_at` and no more than 7 days before it; otherwise use `ended_at` minus
   the summed think time, or `ended_at`. `duration_secs` is derived from these.
7. **Rate limit:** at most 120 submissions per account per hour; beyond that,
   `429`.

Browser behavior:

- When a local game ends and the player is signed in with a full account,
  save the submission in `localStorage` (keyed by `client_game_id`) **before**
  sending it.
- Send it in the background, never blocking or delaying the result screen.
- Remove it after a `2xx`, `409` or `422`. Keep it and retry on network errors
  or `5xx`/`429`: on the next page load, on `online`, and on
  `visibilitychange`, with backoff.
- On `401`, refresh the token once; if it still fails, keep the submission
  until the next sign-in.
- Retain at most 50 queued submissions (drop the oldest).
- After `stored`/`duplicate`, show a quiet "Saved to your history" link to
  the replay.

## Replay deep link (each game implements this)

- Accounts links to `{game url}/replay/{local_ref}` when
  `replay.available` is not `false`. Keep any existing `/replay?ref=` URL
  working.
- The page fetches `GET {game url}/api/replays/{local_ref}`:
  - **Live game:** 404, as today; nothing hidden leaks.
  - **Any human seat had an `account_id` (full or guest):** the
    request needs `Authorization: Bearer <game token>`, from the shared client's
    `getToken("game")`, whose `sub` is one of the game's seated human
    accounts. Otherwise answer 404, not 403, so the replay's existence is not
    revealed. Spectators are not seats.
  - **All seats anonymous:** unchanged. The unguessable `local_ref` is the
    capability, so end-of-game links for logged-out players keep working.
- No token in the browser shows "Sign in to view this replay" with the
  accounts header or sign-in widget, then retries.
- **Unsupported replays:** if the bundle's `replay_format` or `rules_rev` is
  not supported by the current build, show "This replay was recorded by an
  older version and can't be played here" plus a "Download replay JSON" button,
  instead of crashing. Prefer rendering from stored per-step views
  (`view_after`), which need no engine, over re-simulating.
- A missing bundle for a finished account game shows "Replay unavailable".
- A participant can also make a public link to a finished game. See
  [`replay-links.md`](replay-links.md). The history page offers the same.

## Data model (migration `0004_history.sql`)

- `activity`: durable, owner-only feed (separate from the `events` SSE
  delivery queue).
- `history_games`: one row per `(game_id, local_ref)`, with an optional link to
  `matches`, the replay reference, metadata, rules and engine pins, and
  `report_sha256`.
- `history_players`: every seat, linked or not.
- `history_entries`: denormalized per full-account participant, indexed for
  owner-scoped keyset pagination by time, game, duration and score, plus GIN
  indexes on opponents and facets.
- Retention: kept until account deletion. Deletion removes the owner's
  entries and activity and clears their name snapshot; other players keep the
  game with that seat shown as "Deleted player".

## Rollout

1. Deploy Accounts. The migration is additive and existing endpoints are
   unchanged, so pinned games keep working and immediately get match-derived
   history.
2. Each game bumps its `game-accounts` pin, reports history, adds the
   `/replay/{local_ref}` route and auth, and is deployed with the usual pin
   bump. Order between games does not matter.

Rolling back Accounts leaves the new tables unused. Rolling back a game just
stops its reports; derived history continues for rated or all-account games.

## Known gaps and follow-ups

Tracked as GitHub issues in each repository (label `follow-up`).

- **Accounts (`game-accounts`)**
  - The `/history` page and activity card are covered by mocked Playwright
    tests; verify them once against production data after deploy.
  - No backfill of matches finished before this release: deliberately
    deferred, since there are few of them.
  - Friend-visible history (results only, opt-in, off by default) is a
    possible later feature. It is not built.
  - The `/v1/me/history/filters` aggregation scans the owner's entries. That
    is fine at current volumes; cache it if histories grow large.
- **Skyjo**
  - Matchmade seats are reported as `full` before the player connects, so a
    guest cannot be distinguished yet. Accounts downgrades unknown or guest ids
    and ignores reports without a saved account. A clean fix sends the
    seat's account kind in the room request.
  - Abandoned and unrecoverable games have no replay bundle, and their
    reports carry no scores.
  - A casual disconnect that a bot takes over is not counted as a forfeit;
    only forfeits recorded on the rated ledger are.
- **Pandemic**
  - Abandoned (unrecoverable) reports carry no scores or roles.
  - Rooms saved before this release lack the per-seat guest flag (Accounts
    downgrades guests).
  - Bundles from a newer build keep the "newer version" wording.
- **Stratego (`field-tactics-game`)**
  - There is still no `game-admin export-replays`, `check-compat` or `drain`,
    so deploys only quiesce.
  - Abandoned games have no replay bundle.
  - Draws and anonymous seats are covered by unit tests only.
- **Sorry**
  - The README references a frontend `replay-check` that does not exist.
  - Bot strategy versions are not tracked (`bot.version` is empty).
  - Unrecoverable-at-restart reports are exercised but not asserted by a test.
- **All games:** confirm in production that the web server's SPA fallback
  serves `/replay/<local_ref>`.
