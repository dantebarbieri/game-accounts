const names = { pandemic: "Pandemic", sorry: "Sorry!", skyjo: "Skyjo", fivecrowns: "Five Crowns", flip7: "Flip 7", rage: "Rage", stratego: "Stratego" };
// Nothing is cached, so a new version can take over right away.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("push", event => {
  let payload;
  try { payload = event.data?.json(); } catch { return; }
  if (!payload || !Object.hasOwn(names, payload.game) || !["your_turn", "time_running_out", "invite"].includes(payload.kind) ||
      typeof payload.match !== "string" || !/^[A-Za-z0-9_-]{1,100}$/.test(payload.match)) return;
  if (payload.kind === "invite") {
    if (typeof payload.from !== "string" || !/^[A-Za-z0-9_-]{1,40}$/.test(payload.from)) return;
    event.waitUntil(self.registration.showNotification(`${payload.from} invited you to ${names[payload.game]}`, {
      body: "Tap to join.", tag: `accounts:invite:${payload.game}:${payload.from}`, icon: "/accounts/static/icon-192.png",
      data: { invite: true }, renotify: true
    }));
    return;
  }
  const url = `/${payload.game}/?match=${encodeURIComponent(payload.match)}`;
  event.waitUntil(self.registration.showNotification(payload.kind === "your_turn" ? "Your turn" : "Time is running out", {
    body: "Open your game to continue.", tag: `accounts:${payload.game}:${payload.match}`,
    data: { url }, renotify: false
  }));
});
self.addEventListener("notificationclick", event => {
  event.notification.close();
  // The games page lists the invite with a Join button.
  if (event.notification.data?.invite === true) {
    event.waitUntil(clients.matchAll({ type: "window" }).then(open => {
      const page = open.find(client => new URL(client.url).pathname === "/");
      return page ? page.focus() : clients.openWindow("/");
    }));
    return;
  }
  let url;
  try { url = new URL(event.notification.data?.url, location.origin); } catch { return; }
  const [, game, rest] = url.pathname.split("/");
  if (url.origin !== location.origin || !Object.hasOwn(names, game) || rest !== "" || url.username || url.password) return;
  event.waitUntil(clients.openWindow(url.href));
});
