// Activity feed (settings page) and game history browser (/accounts/history).
// Everything is rendered with textContent; server strings are never parsed as HTML.
const el = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter(child => child !== null && child !== undefined && child !== false));
  return node;
};
const when = value => new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
const ordinal = n => {
  const suffix = ["th", "st", "nd", "rd"], v = n % 100;
  return n + (suffix[(v - 20) % 10] ?? suffix[v] ?? suffix[0]);
};
const minutes = secs => secs < 60 ? `${secs}s` : secs < 3600 ? `${Math.round(secs / 60)} min` : `${Math.floor(secs / 3600)} h ${Math.round(secs % 3600 / 60)} min`;
const words = key => key.replaceAll("_", " ");
const RESULTS = { win: "Win", loss: "Loss", draw: "Draw", none: "No result" };

export function activityText(item) {
  const who = item.other?.name ?? "a player";
  const game = item.game_name ?? item.game ?? "a game";
  const p = item.payload ?? {};
  switch (item.kind) {
    case "friend_request_sent": return `You sent a friend request to ${who}.`;
    case "friend_request_received": return `${who} sent you a friend request.`;
    case "friend_accepted": return p.by === item.other?.id ? `${who} accepted your friend request.` : `You accepted ${who}'s friend request.`;
    case "friend_declined": return `You declined ${who}'s friend request.`;
    case "friend_request_canceled": return `You canceled your friend request to ${who}.`;
    case "friend_removed": return `You removed ${who} from your friends.`;
    case "blocked": return `You blocked ${who}.`;
    case "unblocked": return `You unblocked ${who}.`;
    case "game_finished": {
      if (p.end === "abandoned") return `Your ${game} game was abandoned.`;
      const verb = { win: "You won", loss: "You lost", draw: "You drew" }[p.result] ?? "You finished";
      const place = p.place && p.seats > 2 ? ` (${ordinal(p.place)} of ${p.seats})` : "";
      const forfeit = p.end === "forfeit" ? " by forfeit" : p.end === "opponent_forfeit" ? " after an opponent forfeited" : "";
      return `${verb} a game of ${game}${place}${forfeit}.`;
    }
    case "name_changed": return `You changed your name from ${p.from} to ${p.to}.`;
    case "sign_in_method_added": return `You added a sign-in method (${p.method}).`;
    case "sign_in_method_removed": return `You removed a sign-in method (${p.method}).`;
    case "account_saved": return `You saved your guest account (${p.method}).`;
    case "skyjo_claimed": return "You claimed your old Skyjo account.";
    case "manual_seat_claimed": return `${who} added your ${game} score sheet to their history.`;
    case "signed_out_everywhere": return "You signed out on every device.";
    default: return "Account activity.";
  }
}

export function mountActivity(bearer) {
  const list = document.getElementById("activity"), more = document.getElementById("activity-more");
  let cursor = null;
  const load = async () => {
    const page = await bearer(`/v1/me/activity?limit=10${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`);
    for (const item of page.items) {
      const link = item.kind === "game_finished" && item.game ? el("a", { href: `/accounts/history?game=${encodeURIComponent(item.game)}`, className: "text-link", textContent: "History" }) : null;
      list.append(el("li", {}, el("span", {}, activityText(item), link ? " " : "", link), el("time", { dateTime: item.created_at, textContent: when(item.created_at) })));
    }
    cursor = page.next_cursor;
    more.hidden = !cursor;
    document.getElementById("activity-empty").hidden = list.childElementCount > 0;
  };
  // The feed is secondary: report its failures inline, never in the page status.
  const fail = () => {
    const hint = document.getElementById("activity-empty");
    hint.textContent = "Activity is unavailable right now. Reload to try again.";
    hint.hidden = false;
  };
  more.addEventListener("click", () => { more.disabled = true; load().catch(fail).finally(() => { more.disabled = false; }); });
  return load().catch(fail);
}

function describe(item) {
  const me = item.players.find(p => p.seat === item.seat);
  const others = item.players.filter(p => p.seat !== item.seat);
  const opponents = others.map(p => p.kind === "bot"
    ? `${p.name}${p.bot_difficulty ? ` (${p.bot_difficulty})` : ""}` : p.name).join(", ");
  const manual = item.source === "manual";
  // A hand-kept sheet's times are whatever the recorder's device said.
  const bits = manual ? [when(item.ended_at)] : [when(item.ended_at), minutes(item.duration_secs), item.rated ? "Rated" : "Casual"];
  if (item.place && item.players.length > 2) bits.push(`${ordinal(item.place)} of ${item.players.length}`);
  if (item.score !== null) bits.push(`Score ${item.score}${item.score_order === "asc" ? " (lower is better)" : ""}`);
  const extra = Object.entries(item.scores ?? {}).filter(([key]) => !(item.score !== null && item.scores[key] === item.score && Object.keys(item.scores).length === 1));
  if (extra.length) bits.push(extra.map(([key, value]) => `${words(key)} ${value}`).join(" · "));
  if (me?.side) bits.push(me.side);
  const ending = { forfeit: "You forfeited", opponent_forfeit: "Opponent forfeited", abandoned: "Abandoned" }[item.end];
  return { opponents, bits, ending };
}

function replayLink(item) {
  if (item.source === "manual") return item.scorecard_url
    ? el("a", { className: "text-link replay", href: item.scorecard_url, target: "_blank", rel: "noopener", textContent: "Open scorecard" })
    : el("span", { className: "small muted replay", textContent: "Scored by hand · no replay" });
  if (!item.replay_url) return el("span", { className: "small muted replay", textContent: "Replay unavailable" });
  return el("a", { className: "text-link replay", href: item.replay_url, target: "_blank", rel: "noopener",
    textContent: item.replay?.available === null ? "Open replay (if available)" : "Watch replay" });
}

/** `me` is the signed-in account's id, to tell the recorder from the players who claimed a seat. */
export function renderHistoryItem(item, me) {
  const { opponents, bits, ending } = describe(item);
  const manual = item.source === "manual";
  const recorder = manual && item.recorded_by ? (item.recorded_by.id === me ? "Recorded by you" : `Recorded by ${item.recorded_by.name ?? "another player"}`) : null;
  const result = el("span", { className: `result-${item.result}`, textContent: RESULTS[item.result] ?? item.result });
  return el("li", { id: `game-${item.id}` },
    el("div", {},
      el("h3", {}, `${item.game_name} · `, result, item.variant && item.variant !== item.game ? el("span", { className: "badge", textContent: item.variant.toUpperCase() }) : null, ending ? el("span", { className: "badge", textContent: ending.toUpperCase() }) : null,
        manual ? el("span", { className: "badge", title: "Scored by hand. Not verified or rated.", textContent: "MANUAL" }) : null),
      el("p", { className: "meta", textContent: opponents ? `vs ${opponents}` : "Solo" }),
      el("p", { className: "meta", textContent: bits.join(" · ") }),
      item.review && el("p", { className: "meta", textContent:
        `${item.review.version.includes("team") ? "Team performance" : "Performance"}: ~${item.review.rating} Elo (${item.review.lower}–${item.review.upper}) · ${item.review.decisions} ${item.review.decisions === 1 ? "decision" : "decisions"}` }),
      recorder ? el("p", { className: "meta", textContent: recorder }) : null),
    el("div", { className: "replay-actions" }, replayLink(item)));
}

const STATIC = ["game", "result", "end", "vs", "opponent", "difficulty", "rated", "from", "to", "score_min", "score_max"];

export function historyParams(form) {
  const params = new URLSearchParams();
  for (const [key, raw] of new FormData(form)) {
    const value = String(raw).trim();
    if (!value || (key === "vs" && value === "any")) continue;
    if (key === "sort") {
      const [sort, order] = value.split(":");
      if (sort !== "ended_at" || order !== "desc") { params.set("sort", sort); params.set("order", order); }
    } else if (key === "from" || key === "to") {
      const date = new Date(value);
      if (!Number.isNaN(date.valueOf())) params.set(key, date.toISOString());
    } else params.append(key, value);
  }
  return params;
}

function localInput(iso) {
  const date = new Date(iso);
  if (Number.isNaN(date.valueOf())) return "";
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

/** A player who claimed a seat on someone's score sheet can take it back out. */
function leaveButton(item, li, bearer) {
  const button = el("button", { type: "button", textContent: "Remove from my history" });
  button.addEventListener("click", async () => {
    if (!confirm(`Remove this ${item.game_name} game from your history? ${item.recorded_by?.name ?? "The recorder"} keeps it.`)) return;
    button.disabled = true;
    try { await bearer(`/v1/me/history/${encodeURIComponent(item.id)}`, undefined, "DELETE"); li.remove(); } catch { button.disabled = false; button.textContent = "Could not remove. Try again"; }
  });
  return button;
}

export function renderTrends({ games, trends }) {
  const section = el("details", {}, el("summary", { textContent: "Private performance trends" }),
    el("p", { className: "meta", textContent: "Estimates from recent game reviews, including casual and bot games. These averages are independent of your competitive rating and history filters." }));
  const average = values => Math.round(values.reduce((sum, n) => sum + n, 0) / values.length);
  for (const { game, version, ratings } of trends) {
    const name = games.find(g => g.id === game)?.name ?? game;
    const n = Math.min(10, ratings.length);
    const current = average(ratings.slice(0, n));
    const change = ratings.length === 20 ? current - average(ratings.slice(10)) : null;
    const comparison = change === null ? "" : ` · ${change > 0 ? "+" : ""}${change} vs. previous 10`;
    section.append(el("p", {}, el("strong", { textContent: `${name}${version.includes("team") ? " (team)" : ""}: ~${current} Elo` }),
      ` · ${n} recent ${n === 1 ? "review" : "reviews"}${comparison}`));
  }
  return section;
}

export async function mountHistory(bearer, account, shares) {
  const form = document.getElementById("history-filters"), list = document.getElementById("history");
  const more = document.getElementById("history-more"), empty = document.getElementById("history-empty");
  if (account.kind !== "full") {
    document.getElementById("history-guest").hidden = false;
    form.closest("article").hidden = true;
    return;
  }
  const filters = await bearer("/v1/me/history/filters");
  if (filters.trends?.length) form.before(renderTrends(filters));
  const fill = (id, options) => document.getElementById(id).append(...options.map(([value, label]) => new Option(label, value)));
  fill("h-game", filters.games.map(g => [g.id, `${g.name} (${g.count})`]));
  fill("h-opponent", filters.opponents.map(o => [o.id, `${o.name}${o.bot ? " · bot" : ""} (${o.count})`]));
  fill("h-difficulty", filters.difficulties.map(d => [d, d]));
  const facets = document.getElementById("h-facets"), fieldset = document.getElementById("h-game-fields");
  const renderGameFields = () => {
    const game = form.elements.game.value;
    facets.replaceChildren();
    for (const facet of filters.facets.filter(f => f.game === game && f.values.length > 1)) {
      const id = `h-f-${facet.key}`, select = el("select", { id, name: `f.${facet.key}` }, new Option("Any", ""));
      for (const value of facet.values) select.add(new Option(String(value), String(value)));
      facets.append(el("div", {}, el("label", { htmlFor: id, textContent: words(facet.key).replace(/^./, c => c.toUpperCase()) }), select));
    }
    for (const key of filters.scores.find(s => s.game === game)?.keys ?? []) {
      for (const [bound, label] of [["smin", "at least"], ["smax", "at most"]]) {
        const id = `h-${bound}-${key}`;
        facets.append(el("div", {}, el("label", { htmlFor: id, textContent: `${words(key).replace(/^./, c => c.toUpperCase())} ${label}` }), el("input", { id, name: `${bound}.${key}`, type: "number", step: "any" })));
      }
    }
    fieldset.hidden = !facets.childElementCount;
  };
  const restore = () => {
    const query = new URLSearchParams(location.search);
    for (const key of STATIC) {
      const value = query.get(key);
      if (value === null || !form.elements[key]) continue;
      form.elements[key].value = key === "from" || key === "to" ? localInput(value) : value;
    }
    form.elements.sort.value = `${query.get("sort") ?? "ended_at"}:${query.get("order") ?? (query.get("sort") && query.get("sort") !== "ended_at" ? "asc" : "desc")}`;
    renderGameFields();
    for (const [key, value] of query) if (/^(f|smin|smax)\./.test(key) && form.elements[key]) form.elements[key].value = value;
  };
  let cursor = null, params = new URLSearchParams(), generation = 0;
  const load = async reset => {
    const mine = reset ? ++generation : generation;
    const query = new URLSearchParams(params);
    query.set("limit", "25");
    if (!reset && cursor) query.set("cursor", cursor);
    const page = await bearer(`/v1/me/history?${query}`);
    if (mine !== generation) return;
    if (reset) list.replaceChildren();
    list.append(...page.items.map(item => {
      const li = shares.add(item, renderHistoryItem(item, account.id));
      if (item.source === "manual" && item.recorded_by?.id !== account.id) li.querySelector(".replay-actions").append(leaveButton(item, li, bearer));
      return li;
    }));
    cursor = page.next_cursor;
    more.hidden = !cursor;
    empty.hidden = list.childElementCount > 0;
  };
  form.elements.game.addEventListener("change", renderGameFields);
  form.addEventListener("submit", event => {
    event.preventDefault();
    params = historyParams(form);
    history.replaceState(null, "", params.size ? `/accounts/history?${params}` : "/accounts/history");
    void load(true);
  });
  form.addEventListener("reset", () => setTimeout(() => { renderGameFields(); form.requestSubmit(); }));
  more.addEventListener("click", () => { more.disabled = true; load(false).finally(() => { more.disabled = false; }); });
  restore();
  params = historyParams(form);
  await load(true);
}
