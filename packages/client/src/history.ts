export type HistoryResult = "win" | "loss" | "draw" | "none";
export type HistorySeatEnd = "completed" | "forfeit" | "opponent_forfeit" | "abandoned";
export interface HistoryPlayer {
  seat: number; kind: "full" | "guest" | "anonymous" | "bot"; account_id: string | null; name: string;
  bot_strategy: string | null; bot_difficulty: string | null; result: HistoryResult; place: number | null;
  end: HistorySeatEnd; score: number | null; scores: Record<string, number>; side: string | null;
}
export interface HistoryReplay { available: boolean | null; format?: number | null; sha256?: string | null; bytes?: number | null }
export interface PerformanceReview {
  seat: number; version: string; decisions: number; rating: number; lower: number; upper: number;
}
export interface HistoryItem {
  review?: PerformanceReview | null;
  id: string; game: string; game_name: string; local_ref: string; ended_at: string;
  result: HistoryResult; end: HistorySeatEnd; game_end: "completed" | "abandoned";
  place: number | null; score: number | null; scores: Record<string, number>; score_order: "asc" | "desc" | null;
  rated: boolean; duration_secs: number; variant: string; facets: Record<string, string | number | boolean>;
  seat: number; players: HistoryPlayer[]; replay_url: string | null; replay: HistoryReplay;
  /** `manual` games were scored by hand: unverified, unrated, never replayable. */
  source: HistorySource;
  /** Who saved a manual game; null for verified games. */
  recorded_by: { id: string; name: string | null } | null;
  /** The page with a manual game's scorecard; null for verified games. */
  scorecard_url: string | null;
  /** This player has a view-only link to a manual game's scorecard. */
  scorecard_shared: boolean;
}
export type HistorySource = "report" | "match" | "manual";
export interface HistoryDetail extends Omit<HistoryItem, "result" | "game_end" | "place" | "score" | "scores" | "facets" | "end"> {
  started_at: string | null; moves: number; end: "completed" | "abandoned"; pool: string;
  rules_version: string; engine_build: string; metadata: Record<string, unknown>;
  /** The sheet's players and rounds, for manual games only. */
  manual: { players: { seatId: string; name: string }[]; rounds: Record<string, unknown>[]; details?: Record<string, unknown> | null } | null;
}
export interface Page<T> { items: T[]; next_cursor: string | null }
export interface HistoryFilter {
  game?: string[]; from?: string; to?: string; result?: HistoryResult[]; end?: HistorySeatEnd[];
  rated?: boolean; vs?: "any" | "human" | "bot"; opponent?: string[]; difficulty?: string[]; bot_strategy?: string[];
  score_min?: number; score_max?: number; duration_min?: number; duration_max?: number; place?: number;
  /** Exact-match per-game facets, e.g. `{ side: "South" }`. */
  facets?: Record<string, string | number | boolean>;
  /** Named score ranges, e.g. `{ outbreaks: { max: 3 } }`. */
  scores?: Record<string, { min?: number; max?: number }>;
  sort?: "ended_at" | "duration" | "score"; order?: "asc" | "desc"; limit?: number; cursor?: string;
}
export interface PerformancePoint extends Pick<PerformanceReview, "rating" | "lower" | "upper" | "decisions"> {
  id: string; ended_at: string; result: HistoryResult; opponents: string[]; replay_url: string | null;
}
export interface HistoryFilters {
  trends?: { game: string; version: string; ratings: number[]; points?: PerformancePoint[] }[];
  games: { id: string; name: string; count: number }[];
  opponents: { id: string; name: string; bot: boolean; count: number }[];
  difficulties: string[]; bot_strategies: string[];
  facets: { game: string; key: string; values: (string | number | boolean)[] }[];
  scores: { game: string; keys: string[] }[];
}
export type ActivityKind =
  | "friend_request_sent" | "friend_request_received" | "friend_accepted" | "friend_declined"
  | "friend_request_canceled" | "friend_removed" | "blocked" | "unblocked" | "game_finished"
  | "name_changed" | "sign_in_method_added" | "sign_in_method_removed" | "account_saved"
  | "skyjo_claimed" | "signed_out_everywhere" | "manual_seat_claimed";
export interface ActivityItem {
  id: number; kind: ActivityKind | string; other: { id: string; name: string | null } | null;
  game: string | null; game_name: string | null; history_id: string | null;
  payload: Record<string, unknown>; created_at: string;
}

/** Serializes a filter to the `/v1/me/history` query string. */
export function historyQuery(filter: HistoryFilter = {}): string {
  const params = new URLSearchParams();
  const many = (key: string, values?: readonly string[]) => values?.forEach(value => params.append(key, value));
  const single = (key: string, value: unknown) => { if (value !== undefined && value !== null && value !== "") params.set(key, String(value)); };
  many("game", filter.game); many("result", filter.result); many("end", filter.end);
  many("opponent", filter.opponent); many("difficulty", filter.difficulty); many("bot_strategy", filter.bot_strategy);
  for (const key of ["from", "to", "rated", "vs", "score_min", "score_max", "duration_min", "duration_max", "place", "sort", "order", "limit", "cursor"] as const) single(key, filter[key]);
  for (const [key, value] of Object.entries(filter.facets ?? {})) params.set(`f.${key}`, String(value));
  for (const [key, range] of Object.entries(filter.scores ?? {})) {
    if (range.min !== undefined) params.set(`smin.${key}`, String(range.min));
    if (range.max !== undefined) params.set(`smax.${key}`, String(range.max));
  }
  return params.toString();
}
