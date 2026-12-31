// Games portal (/). Server strings are only ever rendered as text.
import { renderHistoryItem } from "./history.js";
import { formatAccountSymbol } from "./symbol.js";
import { mountAlerts } from "./alerts.js";
import { mountTogether } from "./together.js";

// Presentation only: a game missing here still gets a tile from /v1/config.
const DETAILS = {
  skyjo: { about: "Swap and flip cards to get the lowest score.", players: "2-8 players" },
  sorry: { about: "Race your pawns home and bump everyone else.", players: "2-4 players" },
  fivecrowns: { about: "Collect sets and runs. The wild card changes every round.", players: "2-7 players" },
  flip7: { about: "Take one more card, or stop while you're ahead?", players: "2-8 players" },
  rage: { about: "Guess how many tricks you'll win, then win exactly that many.", players: "2-8 players" },
  stratego: { about: "Hide your army and capture the other side.", players: "2 players" },
  pandemic: { about: "Work as a team to stop four diseases.", players: "2-6 players, same team" }
};
const ORDER = Object.keys(DETAILS);
export const el = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter(Boolean));
  return node;
};
export const icon = id => el("img", { src: `/accounts/static/games/${Object.hasOwn(DETAILS, id) ? id : "game"}.svg`, alt: "", width: 72, height: 72 });
const rank = game => (ORDER.indexOf(game.id) + ORDER.length + 1) % (ORDER.length + 1);

export function renderGames(games) {
  document.getElementById("games").replaceChildren(...[...games].sort((a, b) => rank(a) - rank(b)).map(game => {
    const details = Object.hasOwn(DETAILS, game.id) ? DETAILS[game.id] : null;
    const together = el("button", { type: "button", className: "together", hidden: true, textContent: "With friends" });
    together.dataset.game = game.id;
    together.setAttribute("aria-label", `Play ${game.name} with friends`);
    const play = el("a", { className: "play", href: `${game.url}/`, textContent: "Play" });
    play.setAttribute("aria-label", `Play ${game.name}`);
    return el("li", { className: "game-tile" },
      icon(game.id),
      el("span", { className: "game-text" },
        el("strong", { textContent: game.name }),
        details && el("span", { textContent: details.about }),
        details && el("span", { className: "small", textContent: details.players })),
      el("span", { className: "game-actions" }, play, together));
  }));
}

export function renderActive(active, games) {
  document.getElementById("active").replaceChildren(...[...active].sort((a, b) => b.your_turn - a.your_turn).map(match =>
    el("li", {}, el("a", { className: "game-tile", href: match.url },
      icon(match.game),
      el("span", { className: "game-text" },
        el("strong", { textContent: games.find(game => game.id === match.game)?.name ?? match.game }),
        el("span", { textContent: match.your_turn ? "It's your turn" : "Game in progress" })),
      el("span", { className: "play", textContent: "Continue" })))));
  document.getElementById("continue").hidden = !active.length;
}

function renderInvites(invites, games, name, dismiss) {
  document.getElementById("invite-list").replaceChildren(...invites.map(invite => {
    const game = games.find(value => value.id === invite.game)?.name ?? invite.game;
    const no = el("button", { type: "button", textContent: "No thanks" });
    no.addEventListener("click", () => { no.disabled = true; void dismiss(invite); });
    return el("li", { className: "game-tile" },
      icon(invite.game),
      el("span", { className: "game-text" },
        el("strong", { textContent: game }),
        el("span", { textContent: `${invite.from.name} invited you` })),
      el("span", { className: "game-actions" }, el("a", { className: "play", href: withName(invite.url, name), textContent: "Join" }), no));
  }));
  document.getElementById("invites").hidden = !invites.length;
}

/** The game fills in this name, so nobody has to type it again. */
export const withName = (url, name) => name ? `${url}#name=${encodeURIComponent(name)}` : url;

/** `account` is null for someone who is signed out: they can play and send links. */
export async function mountPortal(bearer, account, games, pushKey, shares) {
  if (!account) {
    await mountTogether(bearer, null, games).friendLink();
    return;
  }
  const guest = account.kind !== "full";
  document.getElementById("home-avatar").textContent = formatAccountSymbol(account.flag);
  document.getElementById("home-name").textContent = `${guest ? "Playing as" : "Hi,"} ${account.name}`;
  document.getElementById("home-kind").textContent = guest
    ? "You can start playing now. Save your account to keep your name and see past games."
    : "Your games and history are saved.";
  document.getElementById("home-save").hidden = !guest;
  document.getElementById("home-login").hidden = !guest;
  document.getElementById("home-account").hidden = guest;
  document.getElementById("home-player").hidden = false;

  // Both lists are extras: if one fails, the games stay usable.
  const refresh = async () => {
    const value = await bearer("/v1/me/games");
    renderActive(value.games ?? value, games);
  };
  const recent = async () => {
    if (guest) return;
    const page = await bearer("/v1/me/history?limit=3");
    document.getElementById("recent-games").replaceChildren(...page.items.map(item => shares.add(item, renderHistoryItem(item))));
    document.getElementById("recent").hidden = !page.items.length;
  };
  const together = mountTogether(bearer, account, games);
  const invites = async () => {
    renderInvites(await bearer("/v1/me/invites"), games, account.name, async invite => {
      await bearer(`/v1/invites/${encodeURIComponent(invite.id)}`, undefined, "DELETE").catch(() => {});
      await invites();
    });
  };
  const live = () => Promise.allSettled([refresh(), invites(), together.friends()]).then(() => {
    document.getElementById("all-games").hidden = document.getElementById("continue").hidden && document.getElementById("invites").hidden;
  });
  document.addEventListener("visibilitychange", () => { if (!document.hidden) void Promise.allSettled([live(), recent()]); });
  // An invite should appear while someone is looking at the page.
  setInterval(() => { if (!document.hidden) void live(); }, 15_000);
  await Promise.allSettled([live(), recent(), together.friendLink(), mountAlerts(bearer, account, pushKey)]);
}
