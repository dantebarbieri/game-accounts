const messages = {
    unavailable: "Accounts is temporarily unavailable — try again in a moment.",
    network: "Can't reach accounts — check your connection.",
    unauthorized: "Your session has expired. Sign in again to continue.",
    forbidden: "This account cannot perform that action.",
    not_found: "That account or item could not be found.",
    invalid_name: "Choose a name with 3-20 letters, numbers, underscores or hyphens.",
    invalid_flag: "Choose a flag or symbol from the list, or None.",
    invalid_profile: "Check your display name and flag, then try again.",
    name_taken: "That name is already in use. Please choose another.",
    name_reserved: "That name is temporarily reserved. Please choose another.",
    name_reserved_skyjo: "That name belongs to an old Skyjo account. If it is yours, use the Skyjo claim link below.",
    rename_cooldown: "Names can change once every 30 days. You can still update your flag.",
    legacy_claim_denied: "That old Skyjo username or password was not accepted. Check the exact capitalization and try again.",
    full_account_required: "Save your guest account with a passkey first.",
    reauthentication_required: "Verify with your passkey, then try again within five minutes.",
    last_login_method: "Add another sign-in method before removing your last one.",
    invalid_passkey: "We could not verify that passkey. Try again or choose another device.",
    not_a_guest: "This account is already saved. You can manage passkeys in settings.",
    signed_out: "Sign in to continue.",
    session_changed: "Your session changed in another window. Please try again.",
    passkey_canceled: "The passkey prompt was canceled or timed out. Try again when you are ready.",
    claim_first: "Verify your old Skyjo password first.",
    passkey_unavailable: "Passkeys are unavailable in this browser.",
    unsafe_redirect: "We could not safely open sign-in. Return to account settings and try again.",
    locks_required: "This browser cannot safely coordinate accounts sessions. Try an up-to-date browser.",
    invalid_session: "We could not verify the accounts session. Reload the page to try again.",
    push_unavailable: "Push notifications are not configured.",
    push_games_required: "Choose at least one game for turn reminders.",
    stale_refresh: "Your session changed in another window. Please try again.",
    csrf: "Reload the accounts page before trying again.",
    login_not_found: "No account uses that sign-in yet. Try another way to sign in, or create a new account.",
    login_already_registered: "An account already uses that sign-in. Choose Sign in instead.",
    recovery_link_invalid: "This link has expired, was already used, or was replaced by a newer one. Ask for a new link.",
    recovery_throttled: "Too many tries. Wait an hour, then open your link again.",
    claim_link_invalid: "This link has expired, was already used, or was turned off. Ask whoever kept score for a new one.",
    already_in_game: "You already have a seat in this game.",
    seat_claimed: "Someone has already claimed that seat.",
    invalid_seat: "Pick a player from the list first.",
    all_seats_claimed: "Every seat in this game is already claimed.",
    share_link_invalid: "This link does not work anymore. Ask whoever sent it for a new one.",
    manual_recorder: "You recorded this game. Delete it from the score sheet instead.",
    manual_game_unfinished: "Finish the game before saving it.",
    manual_game_mismatch: "A different game was already saved with this score sheet's ID.",
    invalid_manual_game: "This score sheet could not be read.",
    invalid_manual_score: "Every round needs a whole-number score for every player.",
    invalid_manual_name: "Player names must be 1 to 40 characters.",
    manual_game_players: "A score sheet can have at most 20 players.",
    manual_game_rounds: "A score sheet can have at most 100 rounds.",
    manual_game_too_large: "This score sheet is too large to save.",
    manual_save_limit: "Too many saves. Try again in an hour.",
    manual_link_limit: "Too many links made. Try again in an hour.",
    manual_claim_limit: "Too many tries. Try again in an hour.",
    provider_disabled: "That sign-in provider is not available. Use a passkey instead.",
    credential_in_use: "That sign-in method already belongs to another account.",
    database_error: "Accounts is temporarily unavailable — try again in a moment.",
    game_draining: "This game is restarting. Try matchmaking again in a moment.",
    already_queued: "You are already waiting for a match.",
    already_playing: "Finish your current game before joining another match.",
    queue_cooldown: "Please wait a moment before joining the queue again.",
    legacy_claim_throttled: "Too many claim attempts. Wait a few minutes before trying again.",
    invalid_claim: "Enter your old Skyjo username and password, then try again.",
    legacy_rename_required: "Choose a new display name to finish claiming your Skyjo account.",
    name_unavailable: "That name is not available. Choose another name and try again.",
    reauth_required: "Verify with your passkey, then try again within five minutes.",
    authentication_failed: "We could not verify your sign-in. Please try again.",
    credential_already_registered: "That passkey is already registered. Use it to sign in or choose another passkey.",
    method_not_found: "That sign-in method is no longer available. Reload account settings.",
    invalid_credential_id: "That passkey could not be found. Reload account settings.",
    invalid_label: "Give this passkey a nickname with 1-80 characters.",
    invalid_flow: "This sign-in attempt has expired. Start again from the accounts page.",
    flow_expired: "This sign-in attempt has expired. Start again from the accounts page.",
    invalid_return_to: "Return to account settings and start sign-in again.",
    provider_denied: "Sign-in was canceled by the provider. Try again or use a passkey.",
    notification_permission: "Notifications are blocked. Allow notifications for this site in your browser settings, then try again.",
    notification_unavailable: "Notifications are not available in this browser. Try an up-to-date browser that supports Web Push.",
};
const aliases = { passkey_cancelled: "passkey_canceled" };
export class AccountsError extends Error {
    status;
    code;
    constructor(code, message, status) {
        const safeCode = /^[a-z][a-z0-9_]{0,79}$/.test(code) ? code : "unknown_error";
        super(message ?? messages[aliases[safeCode] ?? safeCode] ?? `We could not complete that request (${safeCode}). Please try again.`);
        this.status = status;
        this.name = "AccountsError";
        this.code = safeCode;
    }
}
export function accountErrorMessage(error) {
    if (error instanceof AccountsError)
        return error.message;
    if (error instanceof Error && error.name === "NotAllowedError")
        return messages.passkey_canceled;
    if (error instanceof Error && error.name === "AbortError")
        return messages.passkey_canceled;
    if (error instanceof Error && error.name === "InvalidStateError")
        return messages.credential_already_registered;
    if (error instanceof Error && ["NotSupportedError", "ConstraintError"].includes(error.name)) {
        return "This device cannot create the required passkey. Try another device or a nearby phone.";
    }
    if (error instanceof Error && error.name === "SecurityError")
        return "Reload the secure accounts page and try again.";
    return "We could not complete that request. Please try again.";
}
export async function notificationOperation(operation) {
    for (let attempt = 0;; attempt++) {
        try {
            return await operation();
        }
        catch (error) {
            if (typeof Notification !== "undefined" && Notification.permission === "denied" ||
                error instanceof Error && error.name === "NotAllowedError") {
                throw new AccountsError("notification_permission");
            }
            const transient = error instanceof Error && ["TypeError", "AbortError", "NetworkError"].includes(error.name) ||
                error instanceof AccountsError && error.code === "unavailable";
            if (transient && attempt === 0) {
                await new Promise(resolve => setTimeout(resolve, 250));
                continue;
            }
            throw new AccountsError(transient ? "unavailable" : "notification_unavailable");
        }
    }
}
export async function responseJson(response) {
    if ([502, 503, 504].includes(response.status))
        throw new AccountsError("unavailable", undefined, response.status);
    if (response.ok && response.status === 204)
        return undefined;
    const contentType = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
    if (contentType !== "application/json" && !contentType?.endsWith("+json")) {
        throw new AccountsError("unavailable", undefined, response.status);
    }
    let value;
    try {
        value = await response.json();
    }
    catch {
        throw new AccountsError("unavailable", undefined, response.status);
    }
    if (!response.ok) {
        const code = value && typeof value === "object" && "error" in value && typeof value.error === "string"
            ? value.error : response.status === 401 ? "unauthorized" : response.status === 403 ? "forbidden" : "unknown_error";
        throw new AccountsError(code, undefined, response.status);
    }
    return value;
}
export async function fetchJson(input, init = {}) {
    const isGet = (init.method ?? "GET").toUpperCase() === "GET";
    for (let attempt = 0;; attempt++) {
        let response;
        try {
            response = await fetch(input, init);
        }
        catch {
            throw new AccountsError("network");
        }
        if (isGet && attempt === 0 && [502, 503].includes(response.status)) {
            await response.body?.cancel();
            await new Promise(resolve => setTimeout(resolve, 250));
            continue;
        }
        return responseJson(response);
    }
}
