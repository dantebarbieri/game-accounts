/** Public links to finished replays: docs/replay-links.md. Safe to import without the rest of the client. */

/** An absolute link, or null while this player is not sharing the game. */
export type ReplayLink = string | null;

export interface ReplayLinkRequest {
  /** The game's registry id, such as `skyjo`. It is also the game's path on the site. */
  game: string;
  localRef: string;
  /** From `getToken("game")`. */
  token: string;
  method?: "GET" | "POST" | "DELETE";
}

export class ReplayShareError extends Error {
  constructor(readonly status: number) {
    super(status === 0
      ? "The server cannot be reached. Check your connection and try again."
      : status === 429
        ? "Too many tries. Please wait a few minutes."
        : "Sharing did not work. Please try again.");
    this.name = "ReplayShareError";
  }
}

/**
 * Reads (GET), turns on (POST) or turns off (DELETE) this player's link.
 * The game's server answers with its own path, without the `/{game}` the proxy removed.
 * `undefined` means this player cannot share this game, so show no button.
 */
export async function replayLink({ game, localRef, token, method = "GET" }: ReplayLinkRequest): Promise<ReplayLink | undefined> {
  let response: Response;
  try {
    response = await fetch(`/${game}/api/replays/${encodeURIComponent(localRef)}/share`, {
      method, cache: "no-store", headers: { Authorization: `Bearer ${token}` }
    });
  } catch { throw new ReplayShareError(0); }
  if (response.status === 404) return undefined;
  if (!response.ok) throw new ReplayShareError(response.status);
  let state: { url?: unknown };
  try { state = await response.json() as { url?: unknown }; }
  catch { throw new ReplayShareError(response.status); }
  return typeof state.url === "string" ? `${window.location.origin}/${game}${state.url}` : null;
}

/**
 * All of this player's links in one game, by `local_ref`, in one request.
 * `undefined` means this game cannot share replays, so show no button.
 */
export async function sharedReplays({ game, token }: { game: string; token: string }): Promise<Map<string, string> | undefined> {
  let response: Response;
  try {
    response = await fetch(`/${game}/api/shares`, {
      cache: "no-store", headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(10_000)
    });
  } catch { throw new ReplayShareError(0); }
  if (response.status === 404) return undefined;
  if (!response.ok) throw new ReplayShareError(response.status);
  // A web server that does not know the address may answer with the game's page.
  const list = await response.json().catch(() => null) as { shares?: unknown } | null;
  if (!list?.shares || typeof list.shares !== "object") return undefined;
  return new Map(Object.entries(list.shares).map(([localRef, path]) => [localRef, `${window.location.origin}/${game}${path}`]));
}

/** Phones and tablets have a share sheet worth offering. */
export const hasShareSheet = (): boolean =>
  typeof navigator.share === "function" && window.matchMedia("(pointer: coarse)").matches;

/**
 * Opens the share sheet. Call it straight from a tap, with a link that is there
 * already: iPhones refuse once anything was awaited. False if it did not open.
 */
export async function openShareSheet(url: string, title: string): Promise<boolean> {
  try { await navigator.share({ title, url }); return true; }
  catch (error) { return error instanceof Error && error.name === "AbortError"; }
}

/** Copies the link, also straight from a tap. If the browser refuses, selects it in `field` and returns false. */
export async function copyLink(url: string, field?: HTMLInputElement | null): Promise<boolean> {
  try { await navigator.clipboard.writeText(url); return true; }
  catch {
    field?.focus();
    field?.setSelectionRange(0, field.value.length);
    return false;
  }
}

/** Keeps a shared page out of search engines and its address out of referrers. Undo it when leaving the page. */
export function hideFromSearch(): () => void {
  const tags = [["robots", "noindex, nofollow, noarchive"], ["referrer", "no-referrer"]].map(([name, content]) => {
    const tag = document.createElement("meta");
    tag.name = name; tag.content = content;
    document.head.append(tag);
    return tag;
  });
  return () => tags.forEach(tag => tag.remove());
}
