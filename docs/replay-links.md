# Replay links

A player can turn a finished game into a link that anyone can open. This page is
the contract between the games; the private replay page it builds on is in
[`history.md`](history.md#replay-deep-link-each-game-implements-this). Five Crowns
is the reference implementation.

## Rules

- Replays stay private until someone shares one. Any one seated player with an
  account (saved or guest) in a finished game can share it, without asking the
  others.
- The link carries its own random token of 160 bits. It is never the game's
  `local_ref`.
- Each player has their own link to a game. Turning one off leaves the others on.
- While a game is shared, its link is stable: Share on the finished game, on the replay
  page and in the history always gives the same one.
- "Stop sharing" kills a link for good. Sharing again later makes a new one, and the old
  one stays dead.
- The whole game is shown, with everything that was hidden during play, such as hands and
  the order of the deck. The dialog says so before the link
  is made.
- The sharer's name and the computer players' names are shown. Every other person is
  "Player 2" and so on, by seat, also if they forfeited to a computer.
- Links do not expire. They stop when turned off, or when the sharer's account is
  deleted or suspended.
- Nobody can share a game in which no person had an account.
- A saved replay in a player's history can be shared. That includes a game played on the
  device and uploaded later. A game that is only in the browser cannot be shared.

## Endpoints on the game's server

These are the paths the game's server sees. In the browser they start with `/{game}`
([`single-origin.md`](single-origin.md)), so a link that people send is
`https://games.danteb.com/{game}/shared/{token}`.

| | Who | Answer |
|---|---|---|
| `GET /api/replays/{local_ref}/share` | a participant | `{"url": "/shared/<token>"}`, or `{"url": null}` while not sharing |
| `POST` on the same path | a participant | turns sharing on; the same body |
| `DELETE` on the same path | a participant | turns it off; `{"url": null}` |
| `GET /api/shares` | anyone signed in | their active links in this game: `{"shares": {"<local_ref>": "/shared/<token>"}}` |
| `GET /api/shared/{token}` | anyone | the public copy of the replay, as JSON |
| `/shared/{token}` | anyone | the page |

- Participants send `Authorization: Bearer <game token>`. Everyone else gets the same
  404 as for a game that does not exist: no token or a bad one, another account, a
  live game, or a game nobody had an account in. `GET` also answers 404 if this
  server cannot make a public copy of the game, so a button that `GET` allows works.
- `GET /api/shares` lists only the links of the account in the token. It answers
  `{"shares": {}}` when there are none, 401 without a valid token and 503 while tokens
  cannot be checked. Here 404 means that this game cannot share replays at all.
- All of these are sent with `Cache-Control: private, no-store`.
- `url` and the paths in `shares` are on the game's own server. The browser helpers add
  the address and `/{game}`.
- `GET /api/shared/{token}` answers 404 for every token that does not work, whatever
  the reason, and 422 if the link is good but this version of the server cannot read
  the stored game.
- `POST`, `DELETE` and the public `GET` are limited per client address like the
  game's other endpoints, and answer 429.
- Both the public JSON and the page, errors included, are sent with `SHARED_HEADERS`:
  `Cache-Control: no-store`, `Referrer-Policy: no-referrer`,
  `X-Robots-Tag: noindex, nofollow, noarchive` and `X-Content-Type-Options: nosniff`.
  The page also has the robots and referrer `<meta>` tags, and the service worker
  neither answers nor stores `/{game}/shared/` and `/{game}/api/shared/`.
- The page is sent with `Link: </{game}/api/shared/{token}>; rel="alternate";
  type="application/json"`, so a program that is given the page finds the data.

The public copy is each game's own JSON, close to its replay bundle. `shared_by` is the
sharer's seat. It never contains an account ID (people's or bots'), a room code, a
`local_ref`, a session or the name of another person.

## The history page

`/accounts/history`, and the recent games on the front page, have a "Share" button for each
game with a replay. Links belong to the games, and Accounts stores nothing about them:

- The page asks each game in the list once for `GET /{game}/api/shares`, and marks the
  games that are shared. The dialog then uses the participant endpoints above.
- Each game gets a token for that game only. The page gets it as any game's page does, from
  `POST /accounts/v1/session/ensure` with `{"game": "<game>", "scope": "game"}`. No token
  works for two games, and the page's own `accounts` token never goes to a game.
- A game that answers 404, answers with a web page, or is down shows no button. So a game
  gains the button by deploying `GET /api/shares`, without a change to Accounts.
- A replay that this version of a game cannot share says so in the dialog.

## What the crate does

`game_accounts::share` keeps the links in a table in the game's own store, SQLite or
Postgres. `Store::connect` creates it, no other table changes, and older versions of a
game ignore it, so rolling a game back is safe: the links just do not open until it is
rolled forward again.

- `Store::replay_share`, `share_replay` and `stop_sharing_replay` read and change one
  player's link. The game checks first that the player may do so.
- `Store::replay_shares(account_id)` reads all of one player's links.
- `AccountsClient::shared_replay(token)` finds the game behind a link. Use only this
  for public requests, because it also checks the sharer's account.
- `shared_names` gives every seat its public name without collisions.
- `ShareState` is the body of the participant endpoints, `ShareList` of `/api/shares`, and `SHARED_HEADERS` the
  headers above.

`@danteb/accounts-client/share-dialog` has the whole dialog, without a framework:

```ts
import { openShareDialog } from "@danteb/accounts-client/share-dialog";
void openShareDialog({
  game: "skyjo", localRef, title: "Skyjo replay", opener: button,
  getToken: force => client.getToken("game", force),
  guest: account.kind === "guest", link, onChange: setLink
});
```

It says what is revealed, makes, sends, copies and stops the link, and handles focus, a
session that ended and a server that is down. What each game
reveals ("see every hand") is in `HIDDEN` and `revealed` in its source. While it is open, the
page's own keyboard shortcuts see no keys. Colors follow the device unless the page sets
`--share-surface`, `--share-text`, `--share-muted`, `--share-line`, `--share-accent`,
`--share-on-accent`, `--share-error` and `--share-font`; a game with its own dark theme
must set the colors.

`@danteb/accounts-client/replay-share` has the parts: `replayLink`, `sharedReplays`,
`copyLink`, `openShareSheet`, `hasShareSheet` and `hideFromSearch`. Neither loads the rest
of the client.

## Deleted accounts

Accounts needs no change. It keeps a permanent record of every deleted or suspended
account, sends new ones to connected games at once (`Suspended`),
and lists all of them in the snapshot that starts every connection. The crate stores
that list with the game's data and checks it each time a link is opened.

- **Accounts cannot be reached:** links keep working on the last known list.
- **The game was down or disconnected during the deletion:** the next snapshot has it.
  The crate also asks for a fresh snapshot every hour, and gives up on a connection
  that has been silent for 45 seconds.
- **No list was ever received:** no link opens.

The wire format does not tell deletion from suspension, so a suspended player's links
stop too. They would work again if the suspension were lifted. Suspending or deleting an
account also ends its sessions, so its browsers become signed out on every page and it
cannot make new links. A recovery link does not work for it either.

## Adding it to a game

Five Crowns is the example to read: `shared.rs`, the share routes in `lib.rs`, the tests at
the end of `tests/accounts.rs`, `shared-replay.tsx` and `docker/nginx.conf`. Its dialog is
older than the shared one and need not be copied.

**Server**

1. Move the `game-accounts` pin (crate and vendored client) to a version with
   `Store::replay_shares`. `Store::connect` makes the table, in SQLite and in Postgres; do
   not add a migration.
2. Split the check in `GET /api/replays/{local_ref}` so the share endpoints can reuse
   it, and require a seated account even where an all-anonymous replay is open.
3. Write the public copy. Read the stored replay into types and build a new value field
   by field, taking structs apart without `..`, so that a field added later does not
   compile until someone decides about it. Take the seats from the game's record, not
   from the browser. Replace names **everywhere** they are stored: seats, embedded
   saves, histories, logs and any text made from them.
   - Decide whose name to hide by who **sat** there, not by who plays the seat now. A bot
     that takes over a seat can keep the person's name, and even their account.
   - A bot's strategy name can be free text that a player typed. Publish only names, or
     parts of names, that the game itself defines.
4. Add the three participant routes, `GET /api/shares`, `GET /api/shared/{token}` and the
   two limits. Everything is on one address, so no CORS is needed. `/api/shares` is short:

   ```rust
   let shares = client.store().replay_shares(player.id).await?;
   Ok(([(CACHE_CONTROL, "private, no-store")], Json(ShareList::from(shares))))
   ```

   Answer 401 without a valid token. A server that runs without accounts answers 404.
5. Test who may share: a player, another player with a link of their own, a guest, a
   stranger, nobody, a live game and a game without accounts. Test that a link is stable,
   that it dies when stopped, that the next one is new, and that `/api/shares` lists only
   the caller's. Search the raw text of the public answer: no account ID, other person's
   name, room code or `local_ref` anywhere in it.

**Web server and service worker**

6. Give `/shared/` the headers above. In nginx, `try_files /index.html =404`
   inside the location keeps them; falling through to `location /` loses them.
   Build the `Link` header from a `map` on `$request_uri` that matches only a valid
   token, never from `$uri`, which is decoded and could add headers of its own. Write
   `/{game}` into it yourself, because the proxy has already removed it from the request.
   Keep tokens out of the access log.
7. Leave `/{game}/shared/` and `/{game}/api/` to the network in the service worker. An
   unknown address under `/api/` must answer 404, not the game's page.

**Page**

8. Once the account is known, ask `replayLink`. Show "Share replay" only if the answer is
   not `undefined`, on the finished online game and on `/replay/{local_ref}`. The page may
   not know the `local_ref` when the game ends. The server can then send it with the final
   state, only to seats that may share: Skyjo has an optional `replay_ref` for this.
9. The button calls `openShareDialog`. Load that module when the button appears, not when it
   is pressed. Map the `--share-*` colors to the game's own.
10. `/shared/{token}`: the normal viewer without asking for an account, `hideFromSearch()`
    while it is open, a title that says what it is, and plain messages for a link that
    stopped (404) and for a replay this version cannot play (422). Let the viewer also work
    with the names of the public copy. The accounts code must not start here: keep the
    page outside the accounts provider, or a visitor is signed in or made a guest just by
    opening a link.
11. Test in a browser: share, open the link signed out in another context, stop, and see it
    dead. `five-crowns-server/examples/share-server.rs` is a game server with in-memory
    accounts for this. The dialog is in a shadow root, in a `<div>` at the end of `<body>`.
    Playwright's locators find it, but `document.querySelector` does not, so page audits
    (contrast, tap targets, overflow) must look into the `shadowRoot` too.

Nothing changes in Accounts. Once the game is deployed, check that its rows on
`/accounts/history` have a "Share" button that gives the same link as the game.
