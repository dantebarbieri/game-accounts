# Party links

A party link lets people play one game together from the games portal or a text
message: `{game url}/party/{party_id}`, such as
`https://games.danteb.com/skyjo/party/{party_id}`. The first person to open it gets a
new room; everyone after that joins the same room. Accounts and the game never
talk to each other about it, so it also works for people who are signed out.
Signed-out visitors can also create a link; inviting friends by name needs an
account.

## Party id

A lowercase, hyphenated random UUID (v4), created by Accounts. It is unguessable
and is the only thing needed to join, exactly like a room code. Games treat it
as opaque and reject anything that is not a UUID.

## Game server: `POST /api/party/{party_id}`

Paths below are the game's own. In the browser they start with `/{game}`
(docs/single-origin.md).

Request: `{"player_name": "Mom"}`, plus the game's usual optional
`Authorization: Bearer <game token>`. Name handling, identity, rate limits and
draining behave exactly as in the game's normal create and join endpoints.

- No live room for this party: create a normal casual (unrated) room with the
  game's default online settings, seat the caller as host, remember
  `party_id -> room`.
- A live room exists and is in its lobby: join it as a player.
- A live room exists but the caller cannot be seated (full, or already
  started): return the game's normal join error. The page then offers to watch,
  if the game supports spectators.
- The caller already has a seat in it (same signed-in account): return to that
  seat, if the game's normal join does so.

Response 200: the game's normal join response, plus `room_code` and
`created: bool`.

Lookup and creation are atomic: two people opening the link at the same moment
must land in one room. The mapping lives as long as the room. If the game
persists rooms across restarts, persist the mapping with the room. When the room
is gone, the same link creates a fresh one.

## Game page: `/party/{party_id}`

1. If this browser already holds a seat in this party's room, reconnect to it
   (a refresh must never take a second seat).
2. Otherwise find a player name, in this order: the signed-in account's name if
   the account is already available, `name` from the URL fragment
   (`#name=Mom`, URI-encoded, untrusted, trimmed to the game's name limit), the
   name this browser last used, or a single "Your name" field with a Join
   button. Never wait on the account connection for more than about 2 seconds,
   and never require it.
3. POST, store the session exactly as the normal create/join flow does, and
   replace the URL with the game's normal room page.
4. On an error, say what happened in plain words with "Try again" and
   "All games" actions.

Link previews reuse the game's existing tags. The page must not be cached by the
service worker in a way that hides a new deploy.

## "All games" link

Every game's site header (or its home and lobby pages, if there is no shared
header) has a plain link "All games" to `/`. It
opens in the same tab. During a live game, follow how the game already handles
its other header links, so nobody loses a game by tapping it.
