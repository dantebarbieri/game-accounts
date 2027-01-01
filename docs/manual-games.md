# Hand-scored games

Status: contract v1, `@danteb/accounts-client` 0.6.0, migrations
`0007_manual_games.sql`, `0008_manual_shares.sql` and `0010_scorecard_previews.sql`.

Skyjo, Flip 7, Five Crowns and Rage have a `/scorecard` page for games played in person
with real cards. The page keeps each score sheet in `localStorage`. A signed-in
saved account (the **recorder**) can save a finished sheet to Accounts, and send
the other players links to add the game to their own history.

## Product rules

- A manual game is **unverified**. No game server saw it, so it is never rated,
  never counted for calibration or leaderboards, and has **no replay**: no replay
  link, nothing for `/replay/{local_ref}`. It has no `matches` row. It has a
  **scorecard** instead, which can be opened and shared.
- History shows it with a **Manual** tag and "Recorded by \<name\>" (or "Recorded
  by you"), with "Open scorecard" where verified games link a replay.
- Only saved (`full`) accounts keep history (`docs/history.md`), so guests cannot
  save or claim. Both answer `403 full_account_required`; the page should offer
  "Save your account" (`loginUrl("upgrade")`).
- The recorder may say which seat is theirs, or none if they only kept score.
  A recorder who did not play does not see the game in `/v1/me/history`, only in
  `/v1/me/manual-games`.
- There are two kinds of sharing, and neither link does what the other does:
  - **To look at it:** anyone with the link sees the scorecard, without an
    account. Each player can have their own link, as with replays. Only the
    sharer is named; typed names never leave through it.
  - **For the players:** one link for the whole table, from the recorder. It shows
    the names on the sheet, and each player picks their own seat and keeps the
    game. The recorder can also send a link for one seat.
- Each other seat can be claimed by one saved account through a claim link. One
  account holds at most one seat in a game, including the recorder's.
- The recorder can edit (save again), delete, make and revoke links, and undo
  a claim. A claimer can take the game out of their own history.
- Accounts knows only which way scores win: Skyjo and Five Crowns lower,
  Flip 7 and Rage higher. It sums the client's applied per-round `scores` itself; it
  ignores the sheet's `result`. Game-specific rules (doubling, bonuses, end of
  game) stay in the game's page.

## Score sheet

The body is the sheet exactly as the page stores it:

```json
{
  "version": 1, "kind": "manual", "game": "skyjo",
  "id": "uuid made by the page", "startedAt": "RFC 3339", "finishedAt": "RFC 3339",
  "players": [{"seatId": "s1", "name": "Ada"}, {"seatId": "s2", "name": "Bo"}],
  "rounds": [{"scores": {"s1": 12, "s2": -3}, "raw": {"s1": 6, "s2": -3}, "wentOut": "s1", "doubled": true}],
  "result": {"...": "ignored"}
}
```

Validation (`422` with the code shown):

- `game` is `skyjo`, `flip7`, `rage`, `fivecrowns` or `five-crowns` (stored as
  `fivecrowns`), and is configured on this site: `unknown_game`.
- `version` 1, `kind` `"manual"`, `id` a UUID, valid times: `invalid_manual_game`.
- `finishedAt` is set: `manual_game_unfinished`. Only finished games are saved.
- 1 to 20 players with unique `seatId`s (1 to 32 of `A-Z a-z 0-9 - _`):
  `manual_game_players`. Names 1 to 40 characters after trimming, no control
  characters: `invalid_manual_name`.
- 1 to 100 rounds: `manual_game_rounds`. Every round's `scores` has exactly one
  whole number per seat, at most 1,000,000 either way: `invalid_manual_score`.
- At most 64 KiB of JSON: `manual_game_too_large`. Other fields are kept as they
  are and returned by `getManualGame`.

`ended_at` is `finishedAt`, but never later than when Accounts first received the
game. Places are shared on ties (1, 1, 3). Each seat's history `result` is
`win` for a lone first place, `draw` for a shared one, otherwise `loss`.

## API

Every endpoint takes `Authorization: Bearer <accounts token>` (`client.api`).
Rate limits, per account per hour: 120 saves that change something, 100 link
batches, 30 claim checks and claims. Beyond them: `429` with
`manual_save_limit`, `manual_link_limit` or `manual_claim_limit`.

| Client method | HTTP |
|---|---|
| `saveManualGame(sheet, { recorderSeat })` | `POST /accounts/v1/me/manual-games` `{"game": sheet, "recorder_seat": "s1" \| null}` |
| `getManualGame(clientId)` | `GET /accounts/v1/me/manual-games/{client_id}` |
| `listManualGames({ game, limit, cursor })` | `GET /accounts/v1/me/manual-games` |
| `deleteManualGame(clientId)` | `DELETE /accounts/v1/me/manual-games/{client_id}` |
| `createClaimLinks(clientId, seats?)` | `POST /accounts/v1/me/manual-games/{client_id}/claim-links` `{"seats": ["s2"]}` (optional) |
| `revokeClaimLinks(clientId, seats?)` | `DELETE /accounts/v1/me/manual-games/{client_id}/claim-links?seat=s2` |
| `releaseManualSeat(clientId, seatId)` | `DELETE /accounts/v1/me/manual-games/{client_id}/seats/{seat_id}` |
| `checkManualClaim(token)` | `POST /accounts/v1/manual-claims/check` `{"token"}` |
| `claimManualSeat(token, seat?)` | `POST /accounts/v1/manual-claims/claim` `{"token", "seat"}` |
| see "Sharing" below | `GET`, `POST`, `DELETE /accounts/v1/me/history/{history_id}/share` |
| `sharedScorecard(token)` in `scorecard-share` | `POST /accounts/v1/manual-shares/open` `{"token"}`, without an account |
| `leaveManualGame(historyId)` | `DELETE /accounts/v1/me/history/{history_id}` |

`client_id` is the sheet's `id`. Saving is idempotent: the same sheet and
`recorder_seat` answer `"unchanged"`; a changed one `"updated"`, keeping its
claims. A seat removed from the sheet loses its claim and link. Saving another
game's sheet under an existing `id` is `409 manual_game_mismatch`. Taking a seat
someone claimed as `recorder_seat` is `409 seat_claimed`.

Save, get and list return this game object (`{status, game}` for save,
`{items, next_cursor}` for list, newest save first, `limit` up to 100):

```json
{
  "id": "history id", "client_id": "sheet id", "game": "skyjo", "game_name": "Skyjo",
  "kind": "manual", "verified": false,
  "started_at": "...", "ended_at": "...", "updated_at": "...",
  "score_order": "asc", "rounds": 7, "recorder_seat": "s1",
  "recorded_by": {"id": "uuid", "name": "Dante"},
  "players": [{"seat_id": "s1", "name": "Ada", "total": 87, "place": 1,
    "status": "recorder | claimed | link_pending | open",
    "account": {"id": "uuid", "name": "ada"}, "link_expires_at": null}],
  "winners": ["s1"]
}
```

`getManualGame` adds `record`, the stored sheet. Deleting answers
`{"deleted": true}`, or `false` if it was not saved, and removes the game from
every player's history and activity.

`createClaimLinks` answers
`{"links": [{"seat_id", "name", "url", "expires_at"}]}`, by default for every
seat that is neither the recorder's nor claimed. The `url` is
`https://games.danteb.com/accounts/manual/claim#<token>`. A new link for a seat
replaces its earlier one. Links work once, for 30 days. Asking for a claimed seat
is `409 seat_claimed`. Revoking answers `{"revoked": n}`.

`checkManualClaim` answers without using the link:

```json
{
  "game": "skyjo", "game_name": "Skyjo", "kind": "manual", "verified": false,
  "ended_at": "...", "score_order": "asc", "rounds": 7, "recorded_by": {"name": "Dante"},
  "seat_id": "s2", "players": [{"seat_id", "name", "total", "place", "claimed": false}],
  "winners": ["s1"], "your_seat": null, "can_claim": true,
  "reason": null
}
```

`reason` is `full_account_required`, `already_in_game` or `all_seats_claimed` when
`can_claim` is false. For a link to the whole game `seat_id` is null, and claiming
needs the `seat` the player picked: `422 invalid_seat` without one, `409
seat_claimed` if someone was faster. Claiming answers `{"history_id", "seat_id", "history_url"}`; the recorder
gets a `manual_seat_claimed` activity item. An unknown, used, revoked or expired
link is `404 claim_link_invalid`. `leaveManualGame` is `409 manual_recorder` for
the recorder, who deletes instead.

## Sharing

`/accounts/v1/me/history/{history_id}/share` answers `GET`, `POST {"kind": "view" |
"claim"}` and `DELETE ?kind=view|claim` with the same body. Everyone outside the
game gets a 404.

```json
{"url": "https://games.danteb.com/accounts/scorecard/<preview_id>#<token>",
 "claim": {"url": "https://games.danteb.com/accounts/manual/claim#<token>",
           "expires_at": "...", "open_seats": ["Bo"]}}
```

- `url` is the caller's own view-only link, or null. It stays the same while it is
  on. Turned off, it is dead for good. It also ends when its owner leaves the game,
  or is suspended or deleted, and when the game is deleted.
- `claim` is null for everyone but the recorder (`403` if they ask for one). Its `url`
  is only in the answer to the `POST` that made it, because Accounts stores the
  hash. A new one replaces the one before. It lasts 30 days, for any number of
  players, and does not end the links for single seats.

`POST /accounts/v1/manual-shares/open` answers `{game, game_name, ended_at,
score_order, shared_by: {name, seat_id}, manual: {players, rounds}}`, or `404
share_link_invalid`. Players other than the sharer are "Player 2" and so on, by seat.
Rounds and
`details` keep only what cannot be typed text, see below.

`@danteb/accounts-client/scorecard-share` has the dialog for both links,
`openScorecardShareDialog({ historyId, title, request })`, which the history page and the
games use.

### Link previews

Share the complete `url` returned by Accounts. Chat apps fetch
`GET /accounts/scorecard/{preview_id}` without the fragment. The HTML includes
Open Graph and Twitter card tags and a standings list. The 1200 × 630 PNG at
`/accounts/scorecard/{preview_id}/scores.png` shows up to five players in
finishing order. Only the sharer's account name appears, just as on the full
scorecard. If the sharer kept score without playing or finished outside the
first five, the preview credits them above the standings. Flip 7 also shows
table totals for recorded busts, freezes and Flip 7s, omitting zero counts.
The random preview ID alone reveals this summary, including the sharer's name.
It cannot open the full sheet or claim a seat.

The browser forwards the fragment to the game's shared scorecard page. Old
links directly to that page still work, but their fragments are invisible to
preview services. Copy the link from Share again to get a preview for an
existing game. The page and image check for a live share on every request and
send `no-store` and `noindex`. A chat app may keep a copy after sharing stops.

## Scorecard pages

Each game shows a finished manual game with the same scorecard as its other games:

- `/{game}/scorecard/history/{history_id}` (`scorecard_url` in the history), for the
  players, from `getHistoryEntry(id).manual`.
- `/{game}/scorecard/shared#<token>`, for anyone, from `sharedScorecard(token)`. It must not
  start the accounts client, and uses `hideFromSearch()`.

Every game that can save a sheet has both pages. A new one needs them live before Accounts accepts
its sheets, because the history links to them.

### What a game records

A game may put more in its sheet than the scores, without a change to Accounts: any
field in a round, and a top-level `details` object about the whole game. Players get
all of it back as it was saved. Through a view-only link only numbers, flags,
seat ids and names of fields (a lowercase letter, then letters, digits and `_`, up to 32)
get through, and in `details` also codes: a lowercase letter, then lowercase letters, digits
and `_`, up to 32. So never use a typed name as a field or a code.

Everything beyond `scores` is optional, for the player and for the page that shows it. A page
must not guess what was not recorded: Flip 7 marks a player as frozen only if the sheet
says so, and nobody as having stayed.

| Game | In a round | `details` |
|---|---|---|
| Skyjo | `raw`, `wentOut` (a seat), `doubled` | |
| Flip 7 | `entries` by seat: `points`, `bust`, `flip7`, `frozen` | |
| Five Crowns | `wentOut` (seats) | `rules`: `standard` or `aunt_janet` |
| Rage | `entries` by seat: `bid`, `tricks`, `bonus`, `mad`, `challenge` | its settings, such as `scoring`: `classic` |

## History

Manual games are ordinary `history_games` rows with `source: "manual"`, so
`/v1/me/history`, its filters, detail and export include them. Differences:

- List and detail items have `source` (`report`, `match` or `manual`) and
  `recorded_by` (`{id, name}`, null for verified games).
- `rated` is false, `replay` is `{"available": false}` and `replay_url` is
  null. `rules_version` is `"manual"` and `duration_secs` comes from the sheet.
- Facet `mode: "manual"`, so `?f.mode=manual` lists only them.
- `score` is the seat's total, with `score_order`. `scores` is `{"total"}`.
- Unclaimed seats are `kind: "anonymous"` with the sheet's name; claimed ones
  are `full` with the account.
- `scorecard_url` is the game's page for it, and `scorecard_shared` whether the caller
  has a view-only link. They are null and false for verified games.
- Detail adds `manual: {players, rounds}` from the sheet.

Consumers that link replays must keep checking `replay_url` (the accounts page
and share helpers already do).

## Privacy and safety

- Claim tokens are 256-bit random values. Only their SHA-256 is stored. They
  travel in the URL fragment and request bodies, never in a path or query,
  so the proxy and the service never log them. The request type has no
  `Debug`.
- The claim page never creates an account. Signed out, it offers "Sign in" and
  "Create an account", which return to `/accounts/manual/claim`; the page keeps
  the token in `sessionStorage` for that tab meanwhile.
- The check shows other seats only as names, totals and whether they are
  claimed, never who claimed them.
- Deleting an account ends its claims and its pending links, and unlinks its own
  seat in games it recorded. Other players keep those games.

## What a scorecard page does

1. When a game finishes and the visitor has a saved account, offer
   "Save to my account" and optionally "I was …" to pick `recorderSeat`. Guests
   see "Save your account first"; signed-out visitors "Sign in".
2. Call `saveManualGame(sheet, { recorderSeat })`. Remember the returned
   `game.id` (history id) next to the sheet if useful. Call it again after any
   edit of a saved sheet; `unchanged` is fine.
3. Offer "Send links to the other players": `createClaimLinks(sheet.id)`, then
   show each `url` with the seat's name, using `copyLink`/`openShareSheet` from
   `@danteb/accounts-client/replay-share`. Do not store links; make new ones.
4. Deleting a saved sheet locally should ask whether to `deleteManualGame` too.
5. Retry saves on network errors; treat `422` as final and show
   `accountErrorMessage(error)`.
