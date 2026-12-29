// Games portal (/). Server strings are only ever rendered as text.
import { renderHistoryItem } from "./history.js";
import { formatAccountSymbol } from "./symbol.js";

// Presentation only: a game missing here still gets a tile from /v1/config.
const DETAILS = {
  skyjo: { about: "Swap and flip cards to get the lowest score.", players: "2-8 players" },
  sorry: { about: "Race your pawns home and bump everyone else.", players: "2-4 players" },
  fivecrowns: { about: "Collect sets and runs. The wild card changes every round.", players: "2-7 players" },
  flip7: { about: "Take one more card, or stop while you're ahead?", players: "2-8 players" },
  stratego: { about: "Hide your army and capture the other side.", players: "2 players" },
  pandemic: { about: "Work as a team to stop four diseases.", players: "2-6 players, same team" }
};
const ORDER = Object.keys(DETAILS);
const el = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter(Boolean));
  return node;
};
const icon = id => el("img", { src: `/static/games/${Object.hasOwn(DETAILS, id) ? id : "game"}.svg`, alt: "", width: 72, height: 72 });
const rank = game => (ORDER.indexOf(game.id) + ORDER.length + 1) % (ORDER.length + 1);

export function renderGames(games) {
  document.getElementById("games").replaceChildren(...[...games].sort((a, b) => rank(a) - rank(b)).map(game => {
    const details = Object.hasOwn(DETAILS, game.id) ? DETAILS[game.id] : null;
    return el("li", {}, el("a", { className: "game-tile", href: game.origin },
      icon(game.id),
      el("span", { className: "game-text" },
        el("strong", { textContent: game.name }),
        details && el("span", { textContent: details.about }),
        details && el("span", { className: "small", textContent: details.players })),
      el("span", { className: "play", textContent: "Play" })));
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

export async function mountPortal(bearer, account, games) {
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
    document.getElementById("recent-games").replaceChildren(...page.items.map(renderHistoryItem));
    document.getElementById("recent").hidden = !page.items.length;
  };
  const update = () => Promise.allSettled([refresh(), recent()]);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) void update(); });
  await update();
}
