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
  Sharing twice returns the same link; sharing again after stopping makes a new one,
  and the old one stays dead.
- The whole game is shown, every hand included. The dialog says so before the link
  is made.
- The sharer's name and the computer players' names are shown. Every other person is
  "Player 2" and so on, by seat, also if they forfeited to a computer.
- Links do not expire. They stop when turned off, or when the sharer's account is
  deleted or suspended.
- Nobody can share a game in which no person had an account.

## Endpoints on the game's server

These are the paths the game's server sees. In the browser they start with `/{game}`
([`single-origin.md`](single-origin.md)), so a link that people send is
`https://games.danteb.com/{game}/shared/{token}`.

| | Who | Answer |
|---|---|---|
| `GET /api/replays/{local_ref}/share` | a participant | `{"url": "/shared/<token>"}`, or `{"url": null}` while not sharing |
| `POST` on the same path | a participant | turns sharing on; the same body |
| `DELETE` on the same path | a participant | turns it off; `{"url": null}` |
| `GET /api/shared/{token}` | anyone | the public copy of the replay, as JSON |
| `/shared/{token}` | anyone | the page |

- Participants send `Authorization: Bearer <game token>`. Everyone else gets the same
  404 as for a game that does not exist: no token or a bad one, another account, a
  live game, or a game nobody had an account in. `GET` also answers 404 if this
  server cannot make a public copy of the game, so a button that `GET` allows works.
- `url` is a path on the game's own server. `replayLink` adds the address and `/{game}`.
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

## What the crate does

`game_accounts::share` keeps the links in a table in the game's own store, SQLite or
Postgres. `Store::connect` creates it, no other table changes, and older versions of a
game ignore it, so rolling a game back is safe: the links just do not open until it is
rolled forward again.

- `Store::replay_share`, `share_replay` and `stop_sharing_replay` read and change one
  player's link. The game checks first that the player may do so.
- `AccountsClient::shared_replay(token)` finds the game behind a link. Use only this
  for public requests, because it also checks the sharer's account.
- `shared_names` gives every seat its public name without collisions.
- `ShareState` is the body of the participant endpoints, and `SHARED_HEADERS` the
  headers above.

`@danteb/accounts-client/replay-share` has the browser side: `replayLink`,
`copyLink`, `openShareSheet`, `hasShareSheet` and `hideFromSearch`. It does not load
the rest of the client.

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

1. Move the `game-accounts` pin (crate and vendored client) to a version with
   `share.rs`.
2. Split the check in `GET /api/replays/{local_ref}` so the share endpoints can reuse
   it, and require a seated account even where an all-anonymous replay is open.
3. Write the public copy. Read the stored replay into types and build a new value field
   by field, taking structs apart without `..`, so that a field added later does not
   compile until someone decides about it. Take the seats from the game's record, not
   from the browser. Replace names **everywhere** they are stored: seats, embedded
   saves, histories, logs and any text made from them.
4. Add the routes and the two limits. Everything is on one address, so no CORS is needed.
5. Test the raw text of the public answer: no account ID, other person's name, room
   code or `local_ref` anywhere in it. Five Crowns has `examples/share-server.rs`, a game
   server with in-memory accounts, so that browser tests can make real links.
6. Web server: give `/shared/` the headers above. In nginx, `try_files /index.html =404`
   inside the location keeps them; falling through to `location /` loses them.
   Build the `Link` header from a `map` on `$request_uri` that matches only a valid
   token, never from `$uri`, which is decoded and could add headers of its own. Write
   `/{game}` into it yourself, because the proxy has already removed it from the request.
7. Service worker: leave `/{game}/shared/` and `/{game}/api/` to the network. If an installed older version
   would answer it with "not found", replace that version as was done for party links.
8. Page: ask `GET .../share` once the account is known and show "Share replay" only if
   the answer is not `undefined`, on the finished online game and on
   `/replay/{local_ref}`.
9. Dialog: say what is revealed, then "Make a link". Once there is a link, show it with
   "Copy link", "Share…" where `hasShareSheet()`, and "Stop sharing". Never copy or
   share after waiting for a request: iPhones allow both only straight from a tap.
10. `/shared/{token}`: the normal viewer without asking for an account, a title that
    says what it is, and plain messages for a link that stopped and for a replay this
    version cannot play.
