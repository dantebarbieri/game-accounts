// Web Push opt-in, shared by the games page and settings.
import { AccountsError, accountErrorMessage, notificationOperation } from "./errors.js";

const OWNER = "danteb.alerts.account";
const decode = value => Uint8Array.from(atob(value.replace(/-/g, "+").replace(/_/g, "/")), c => c.charCodeAt(0));
const available = key => !!key && "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
// iPads report themselves as Macs, which have no touch screen.
const iphone = () => /iPhone|iPad|iPod/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const remember = id => { try { localStorage.setItem(OWNER, id); } catch { /* the card just keeps offering */ } };
const remembered = () => { try { return localStorage.getItem(OWNER); } catch { return null; } };

/** `choices` are `games` (turn reminders) and `invites`; one left out keeps its value. */
export async function enableAlerts(bearer, key, account, choices) {
  // Safari only asks right after a tap, so ask before anything slow.
  if (Notification.permission === "default") await Notification.requestPermission?.();
  if (Notification.permission === "denied") throw new AccountsError("notification_permission");
  await notificationOperation(() => navigator.serviceWorker.register("/sw.js", { scope: "/" }));
  const registration = await navigator.serviceWorker.ready;
  for (let attempt = 0; ; attempt++) {
    const subscription = await notificationOperation(() => registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: decode(key) }));
    const json = subscription.toJSON();
    try {
      await bearer("/v1/push/subscriptions", { endpoint: json.endpoint, p256dh: json.keys?.p256dh, auth: json.keys?.auth, ...choices }, "POST");
      remember(account.id);
      return;
    } catch (error) {
      await subscription.unsubscribe();
      // This browser was signed in to another account before; start afresh.
      if (attempt || error.code !== "subscription_owned") throw error;
    }
  }
}

export async function mountAlerts(bearer, account, key) {
  const byId = id => document.getElementById(id);
  const text = byId("alerts-text"), button = byId("alerts-enable"), guest = account.kind !== "full";
  if (!available(key)) {
    if (!key || !iphone()) return;
    text.textContent = "Your iPhone or iPad can alert you, even when this page is closed. It takes a few steps, once:";
    byId("alerts-save").hidden = !guest;
    byId("alerts-steps").hidden = false;
    byId("alerts").hidden = false;
    return;
  }
  const on = () => {
    byId("alerts-title").textContent = "Invite alerts are on";
    text.textContent = "We'll tell you on this device when a friend invites you. You can change this in your account.";
    button.hidden = byId("alerts-login").hidden = true;
  };
  text.textContent = "We'll tell you on this device when a friend invites you, even when this page is closed.";
  button.hidden = false;
  if (guest && iphone()) {
    // A Home Screen icon starts as a new guest that nobody is friends with.
    text.textContent = "Sign in first, so friends who invite you reach you here. Then turn on alerts.";
    byId("alerts-login").hidden = false;
    button.classList.remove("primary");
  }
  const registration = await navigator.serviceWorker.getRegistration("/");
  if (Notification.permission === "granted" && remembered() === account.id && await registration?.pushManager.getSubscription()) on();
  button.addEventListener("click", async () => {
    button.disabled = true;
    try { await enableAlerts(bearer, key, account, { invites: true }); on(); }
    catch (error) { text.textContent = accountErrorMessage(error); }
    finally { button.disabled = false; }
  });
  byId("alerts").hidden = false;
}
