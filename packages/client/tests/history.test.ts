import { describe, expect, it } from "vitest";
import { historyQuery } from "../src/history.js";

describe("history query", () => {
  it("repeats list filters and namespaces facets and score ranges", () => {
    const query = new URLSearchParams(historyQuery({
      game: ["pandemic", "skyjo"], result: ["win"], vs: "bot", rated: false, difficulty: ["heroic"],
      facets: { side: "South", players: 4 }, scores: { outbreaks: { max: 3 }, cures: { min: 2 } },
      sort: "score", order: "desc", limit: 50, cursor: "abc"
    }));
    expect(query.getAll("game")).toEqual(["pandemic", "skyjo"]);
    expect(query.get("rated")).toBe("false");
    expect(query.get("f.side")).toBe("South");
    expect(query.get("f.players")).toBe("4");
    expect(query.get("smax.outbreaks")).toBe("3");
    expect(query.get("smin.cures")).toBe("2");
    expect(query.get("sort")).toBe("score");
    expect(query.get("cursor")).toBe("abc");
    expect(query.has("from")).toBe(false);
  });
  it("is empty for no filter", () => expect(historyQuery()).toBe(""));
});
