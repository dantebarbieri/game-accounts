// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
// @ts-expect-error The accounts page module is plain JavaScript.
import { activityText, historyParams, renderHistoryItem, renderTrends } from "../../../server/static/history.js";

const item = (over: Record<string, unknown> = {}) => ({
  id: "h1", game: "skyjo", game_name: "Skyjo", local_ref: "r1", ended_at: "2026-02-01T12:00:00Z",
  result: "win", end: "opponent_forfeit", game_end: "completed", place: 1, score: 37, scores: { total: 37, rounds: 6 },
  score_order: "asc", rated: false, duration_secs: 1260, variant: "", facets: {}, seat: 0,
  players: [
    { seat: 0, kind: "full", name: "Me", account_id: "a", bot_strategy: null, bot_difficulty: null, result: "win", place: 1, end: "opponent_forfeit", score: 37, scores: {}, side: null },
    { seat: 1, kind: "bot", name: "Greedy-SK", account_id: "b", bot_strategy: "Greedy", bot_difficulty: "hard", result: "loss", place: 2, end: "completed", score: 80, scores: {}, side: null },
    { seat: 2, kind: "anonymous", name: "<img src=x onerror=alert(1)>", account_id: null, bot_strategy: null, bot_difficulty: null, result: "loss", place: 3, end: "forfeit", score: null, scores: {}, side: null }
  ],
  replay_url: "https://skyjo.example.test/replay/r1", replay: { available: true }, ...over
});

describe("accounts history page", () => {
  it("keeps a dated point per match and shows exactly the contributors to the average", () => {
    const points = Array.from({ length: 12 }, (_, i) => ({
      id: `game-${i}`, ended_at: new Date(Date.UTC(2026, 1, 20 - i)).toISOString(),
      rating: 1500 - i * 10, lower: 1200, upper: 1700, decisions: 16, result: "win",
      opponents: ["<img src=x>"], replay_url: i === 1 ? null : `https://example.test/replay/${i}`,
    }));
    const trend = renderTrends({ games: [], trends: [{ game: "Flip 7", version: "v1", ratings: points.map(p => p.rating), points }] });
    expect(trend.textContent).toContain("~1455 Elo");
    expect(trend.querySelectorAll(".trend-list")[0].children).toHaveLength(10);
    expect(trend.querySelectorAll(".trend-list")[1].children).toHaveLength(2);
    expect(trend.querySelector("time").dateTime).toBe(points[0].ended_at);
    expect(trend.querySelector(".trend-selected a").href).toBe(points[0].replay_url);
    expect(trend.querySelector("img")).toBeNull();
    trend.querySelectorAll("button")[1].click();
    expect(trend.querySelector(".trend-selected").textContent).toContain("Replay unavailable");
    expect(trend.querySelector(".trend-selected").textContent).toContain("1490");
    expect(trend.querySelectorAll("[aria-pressed=true]")).toHaveLength(1);
  });
  it("shows a private range and compares only complete ten-game windows", () => {
    const review = { version: "v1", decisions: 12, rating: 1450, lower: 1300, upper: 1600 };
    expect(renderHistoryItem(item({ review })).textContent).toContain("~1450 Elo (1300–1600) · 12 decisions");
    const text = (ratings: number[]) => renderTrends({ games: [], trends: [{ game: "Skyjo", version: "v1", ratings }] }).textContent;
    expect(text([1400, 1500])).toContain("~1450 Elo · 2 recent reviews");
    expect(text(Array(19).fill(1400))).not.toContain("previous");
    expect(text([...Array(10).fill(1500), ...Array(10).fill(1400)])).toContain("+100 vs. previous 10");
  });
  it("describes activity without telling requesters about declines", () => {
    expect(activityText({ kind: "friend_declined", other: { id: "x", name: "Ann" }, payload: {} })).toBe("You declined Ann's friend request.");
    expect(activityText({ kind: "friend_accepted", other: { id: "x", name: "Ann" }, payload: { by: "x" } })).toBe("Ann accepted your friend request.");
    expect(activityText({ kind: "game_finished", game_name: "Sorry!", payload: { result: "loss", place: 3, seats: 4, end: "completed" } })).toBe("You lost a game of Sorry! (3rd of 4).");
    expect(activityText({ kind: "game_finished", game_name: "Pandemic", payload: { result: "none", end: "abandoned" } })).toBe("Your Pandemic game was abandoned.");
  });
  it("renders untrusted names as text and links replays", () => {
    const li = renderHistoryItem(item()) as HTMLElement;
    expect(li.querySelector("img")).toBeNull();
    expect(li.textContent).toContain("vs Greedy-SK (hard), <img src=x onerror=alert(1)>");
    expect(li.textContent).toContain("Score 37 (lower is better)");
    expect(li.textContent).toContain("OPPONENT FORFEITED");
    expect(li.querySelector("a")?.getAttribute("href")).toBe("https://skyjo.example.test/replay/r1");
    expect(li.querySelector("a")?.getAttribute("rel")).toBe("noopener");
    const missing = renderHistoryItem(item({ replay_url: null, replay: { available: false } })) as HTMLElement;
    expect(missing.querySelector("a")).toBeNull();
    expect(missing.textContent).toContain("Replay unavailable");
  });
  it("tags hand-scored games and never offers a replay", () => {
    const manual = item({ source: "manual", recorded_by: { id: "r", name: "Rita" }, replay_url: null, replay: { available: false }, end: "completed" });
    const li = renderHistoryItem(manual, "a") as HTMLElement;
    expect(li.textContent).toContain("MANUAL");
    expect(li.textContent).toContain("Recorded by Rita");
    expect(li.textContent).toContain("Scored by hand · no replay");
    expect(li.textContent).not.toContain("Casual");
    expect(li.querySelector("a")).toBeNull();
    const card = renderHistoryItem({ ...(manual as object), scorecard_url: "https://games.danteb.com/skyjo/scorecard/history/h" }, "a") as HTMLElement;
    expect(card.querySelector("a")?.textContent).toBe("Open scorecard");
    expect(card.querySelector("a")?.getAttribute("href")).toBe("https://games.danteb.com/skyjo/scorecard/history/h");
    expect((renderHistoryItem(manual, "r") as HTMLElement).textContent).toContain("Recorded by you");
    expect(activityText({ kind: "manual_seat_claimed", other: { id: "x", name: "Ann" }, game_name: "Skyjo", payload: {} })).toBe("Ann added your Skyjo score sheet to their history.");
  });
  it("serializes the filter form to the server query", () => {
    document.body.innerHTML = `<form><select name="game"><option value="pandemic" selected></option></select>
      <select name="vs"><option value="any" selected></option></select><input name="from" value="2026-02-01T00:00">
      <select name="sort"><option value="score:desc" selected></option></select><input name="smax.outbreaks" value="3"><input name="f.difficulty" value=""></form>`;
    const params = historyParams(document.querySelector("form"));
    expect(params.get("game")).toBe("pandemic");
    expect(params.has("vs")).toBe(false);
    expect(params.get("from")).toBe(new Date("2026-02-01T00:00").toISOString());
    expect(params.get("sort")).toBe("score");
    expect(params.get("order")).toBe("desc");
    expect(params.get("smax.outbreaks")).toBe("3");
    expect(params.has("f.difficulty")).toBe(false);
  });
});
