// "Share" next to finished games. Each game keeps its players' links, so this asks the games.
// Contract: docs/replay-links.md.
import { sharedReplays } from "./replay-share.js";
import { openShareDialog } from "./share-dialog.js";

/** `gameToken(game, force)` gives a token that only that game accepts. */
export function createShares(gameToken) {
  const games = new Map(), rows = new Map();

  const ask = async game => {
    for (const force of [false, true]) {
      try { return await sharedReplays({ game, token: await gameToken(game, force) }); }
      catch (error) { if (force || error.status !== 401) throw error; }
    }
  };
  /** One request per game, however many rows it has. */
  const linksOf = game => {
    if (!games.has(game)) {
      const links = ask(game);
      games.set(game, links);
      // A game that is down may be back when more rows are shown.
      links.catch(() => games.delete(game));
    }
    return games.get(game);
  };

  const draw = (item, links) => {
    const { li, button, badge } = rows.get(item.local_ref);
    const shared = links.has(item.local_ref);
    button.firstChild.data = shared ? "See link" : "Share";
    button.onclick = async () => {
      await openShareDialog({
        game: item.game, localRef: item.local_ref, title: `${item.game_name} replay`,
        getToken: force => gameToken(item.game, force), link: links.get(item.local_ref),
        onChange: link => {
          if (link) links.set(item.local_ref, link); else links.delete(item.local_ref);
          draw(item, links);
        }
      });
      // The list may have been drawn again meanwhile.
      rows.get(item.local_ref)?.button.focus();
    };
    if (!li.contains(button)) li.querySelector(".replay-actions").append(button);
    if (shared) li.querySelector("h3").append(badge); else badge.remove();
  };

  return {
    /** Adds the button to a row once it is known to work. Returns the row. */
    add(item, li) {
      if (!item.replay_url || !item.local_ref) return li;
      const button = document.createElement("button"), badge = document.createElement("span"), which = document.createElement("span");
      button.type = "button";
      which.className = "sr-only";
      which.textContent = ` for ${item.game_name}, ${new Date(item.ended_at).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}`;
      button.append("", which);
      badge.className = "badge";
      badge.textContent = "SHARED";
      rows.set(item.local_ref, { li, button, badge });
      // No button for a game that is down or cannot share: the rest of the row is as good as before.
      linksOf(item.game).then(links => { if (links && rows.get(item.local_ref)?.li === li) draw(item, links); }, () => {});
      return li;
    }
  };
}
