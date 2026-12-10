import { expect, it } from "vitest";
import { registerAccountHeader } from "../src/header.js";

it("can import and register the header without evaluating browser globals during SSR", () => {
  expect(typeof globalThis.HTMLElement).toBe("undefined");
  expect(registerAccountHeader()).toBeUndefined();
});
