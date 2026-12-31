export interface ServerEvent { type: string; data: unknown; id?: string }
/** Incremental SSE parser: chunk boundaries need not coincide with UTF-8 or lines. */
export async function* readEvents(stream: ReadableStream<Uint8Array>, signal?: AbortSignal): AsyncGenerator<ServerEvent> {
  const reader = stream.getReader();
  const decoder = new TextDecoder();
  let buffer = "", data: string[] = [], type = "message", id: string | undefined;
  const abort = () => { reader.cancel().catch(() => {}); };
  signal?.addEventListener("abort", abort, { once: true });
  try {
    while (!signal?.aborted) {
      const { value, done } = await reader.read();
      buffer += decoder.decode(value, { stream: !done });
      let end: number;
      while ((end = buffer.search(/[\r\n]/)) >= 0) {
        if (buffer[end] === "\r" && end === buffer.length - 1 && !done) break;
        const line = buffer.slice(0, end);
        buffer = buffer.slice(end + (buffer[end] === "\r" && buffer[end + 1] === "\n" ? 2 : 1));
        if (!line) {
          if (data.length) {
            const raw = data.join("\n");
            let parsed: unknown;
            try { parsed = JSON.parse(raw); } catch { parsed = raw; }
            yield { type, data: parsed, ...(id === undefined ? {} : { id }) };
          }
          data = []; type = "message";
        } else if (!line.startsWith(":")) {
          const colon = line.indexOf(":");
          const field = colon < 0 ? line : line.slice(0, colon);
          const val = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");
          if (field === "data") data.push(val);
          if (field === "event") type = val;
          if (field === "id" && !val.includes("\0")) id = val;
        }
      }
      if (buffer.length > 1_048_576 || data.join("").length > 1_048_576) throw new Error("SSE event too large");
      if (done) return;
    }
  } finally {
    signal?.removeEventListener("abort", abort);
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
