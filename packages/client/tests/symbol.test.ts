import { expect, it } from "vitest";
import { formatAccountSymbol } from "../src/symbol.js";
import { formatAccountSymbol as staticSymbol } from "../../../server/static/symbol.js";

it.each([
  ["US", "🇺🇸"],
  ["gb", "🇬🇧"],
  ["🎲", "🎲"],
  ["🤖", "🤖"],
  ["🌈", "🌈"],
  [null, "👤"],
  [undefined, "👤"],
  ["", "👤"]
])("renders account symbol %s identically in SDK and static pages", (symbol, expected) => {
  expect(formatAccountSymbol(symbol)).toBe(expected);
  expect(staticSymbol(symbol)).toBe(expected);
});
