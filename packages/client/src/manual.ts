/** A seat on a hand-kept score sheet. */
export interface ManualSheetPlayer { seatId: string; name: string }
/**
 * A score sheet as the game page keeps it in `localStorage`. Accounts reads
 * `id`, `game`, `startedAt`, `finishedAt`, `players` and each round's applied
 * `scores` (whole numbers for every seat). Everything else is stored as is.
 */
export interface ManualSheet {
  version: 1; kind: "manual"; game: string; id: string;
  startedAt?: string | null; finishedAt: string | null;
  players: ManualSheetPlayer[];
  rounds: ({ scores: Record<string, number | null> } & Record<string, unknown>)[];
  result?: unknown;
  /** Facts about the whole game, such as the rules it was played with. Codes, numbers and flags, no typed text. */
  details?: Record<string, unknown>;
  [key: string]: unknown;
}
export type ManualSeatStatus = "recorder" | "claimed" | "link_pending" | "open";
export interface ManualGamePlayer {
  seat_id: string; name: string; total: number; place: number; status: ManualSeatStatus;
  account: { id: string; name: string | null } | null;
  link_expires_at: string | null;
}
/** What the recorder sees. `id` is the history id; `client_id` is the sheet's `id`. */
export interface ManualGame {
  id: string; client_id: string; game: string; game_name: string; kind: "manual"; verified: false;
  started_at: string | null; ended_at: string; updated_at: string;
  score_order: "asc" | "desc"; rounds: number; recorder_seat: string | null;
  recorded_by: { id: string; name: string };
  players: ManualGamePlayer[]; winners: string[];
  /** Only from `getManualGame`. */
  record?: ManualSheet;
}
export interface ManualSaveResult { status: "stored" | "updated" | "unchanged"; game: ManualGame }
export interface ManualClaimLink { seat_id: string; name: string; url: string; expires_at: string }
/** What a claim link offers, for its landing page. */
export interface ManualClaimCheck {
  game: string; game_name: string; kind: "manual"; verified: false; ended_at: string;
  score_order: "asc" | "desc"; rounds: number; recorded_by: { name: string };
  /** Null for a link to the whole game: the player picks a seat. */
  seat_id: string | null; players: { seat_id: string; name: string; total: number; place: number; claimed: boolean }[];
  winners: string[]; your_seat: string | null; can_claim: boolean;
  reason: null | "full_account_required" | "already_in_game" | "all_seats_claimed";
}
export interface ManualClaimResult { history_id: string; seat_id: string; history_url: string }
