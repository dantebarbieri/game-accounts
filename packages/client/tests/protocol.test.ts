import { describe, expect, it } from "vitest";
import { isTokenResponse, trustedReply } from "../src/protocol.js";
import { readEvents } from "../src/sse.js";
describe("message trust boundary", () => {
  const source = {} as Window;
  it("requires both exact origin and the retained window handle", () => {
    expect(trustedReply({ origin: "https://accounts.danteb.com", source }, "https://accounts.danteb.com", source)).toBe(true);
    expect(trustedReply({ origin: "https://accounts.danteb.com.evil.test", source }, "https://accounts.danteb.com", source)).toBe(false);
    expect(trustedReply({ origin: "https://accounts.danteb.com", source: {} as Window }, "https://accounts.danteb.com", source)).toBe(false);
    expect(trustedReply({ origin: "https://accounts.danteb.com", source: null }, "https://accounts.danteb.com", null)).toBe(false);
  });
  it("rejects malformed token results", () => {
    expect(isTokenResponse({ access_token: "x", expires_at: Infinity, account: { id: "1", name: "Guest", kind: "guest" } })).toBe(false);
    expect(isTokenResponse({ access_token: "x", expires_at: 123, account: { id: "1", name: "Guest", kind: "admin" } })).toBe(false);
    expect(isTokenResponse(null)).toBe(false);
  });
});
describe("fetch SSE", () => {
  it("parses UTF-8 byte splits, CRLF boundaries, multiline data and persistent cursor", async () => {
    const bytes = new TextEncoder().encode(': heartbeat\r\nid: 42\r\nevent: your_turn\r\ndata: {"emoji":"🎲"}\r\n\r\ndata: first\ndata: second\n\n');
    const stream = new ReadableStream<Uint8Array>({ start(controller) { for (const byte of bytes) controller.enqueue(new Uint8Array([byte])); controller.close(); } });
    const events = [];
    for await (const event of readEvents(stream)) events.push(event);
    expect(events).toEqual([
      { type: "your_turn", id: "42", data: { emoji: "🎲" } },
      { type: "message", id: "42", data: "first\nsecond" }
    ]);
  });
  it("does not deliver incomplete events or invalid cursor values", async () => {
    const stream = new ReadableStream<Uint8Array>({ start(controller) { controller.enqueue(new TextEncoder().encode("id: good\nid: evil\0cursor\ndata: 1\n\ndata: incomplete")); controller.close(); } });
    const events = [];
    for await (const event of readEvents(stream)) events.push(event);
    expect(events).toEqual([{ type: "message", id: "good", data: 1 }]);
  });
  it("cancels a blocked read on abort", async () => {
    let cancelled = false;
    const stream = new ReadableStream<Uint8Array>({ cancel() { cancelled = true; } });
    const abort = new AbortController();
    const read = (async () => { for await (const _ of readEvents(stream, abort.signal)) {} })();
    abort.abort(); await read;
    expect(cancelled).toBe(true);
  });
});
