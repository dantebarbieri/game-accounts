const games = {
  pandemic: "https://pandemic.danteb.com",
  sorry: "https://sorry.danteb.com",
  skyjo: "https://skyjo.danteb.com",
  fivecrowns: "https://fivecrowns.danteb.com",
  flip7: "https://flip7.danteb.com",
  stratego: "https://stratego.danteb.com"
};
self.addEventListener("push", event => {
  let payload;
  try { payload = event.data?.json(); } catch { return; }
  if (!payload || !Object.hasOwn(games, payload.game) || !["your_turn", "time_running_out"].includes(payload.kind) ||
      typeof payload.match !== "string" || !/^[A-Za-z0-9_-]{1,100}$/.test(payload.match)) return;
  const url = `${games[payload.game]}/?match=${encodeURIComponent(payload.match)}`;
  event.waitUntil(self.registration.showNotification(payload.kind === "your_turn" ? "Your turn" : "Time is running out", {
    body: "Open your game to continue.", tag: `accounts:${payload.game}:${payload.match}`,
    data: { url }, renotify: false
  }));
});
self.addEventListener("notificationclick", event => {
  event.notification.close();
  let url;
  try { url = new URL(event.notification.data?.url); } catch { return; }
  if (!Object.values(games).includes(url.origin) || url.pathname !== "/" || url.username || url.password) return;
  event.waitUntil(clients.openWindow(url.href));
});
