const names = { pandemic: "Pandemic", sorry: "Sorry!", skyjo: "Skyjo", fivecrowns: "Five Crowns", flip7: "Flip 7", rage: "Rage", stratego: "Stratego" };
const validRoom = room => typeof room === "string" && /^[A-Za-z0-9_-]{1,32}$/.test(room);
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
  // An older server sends no room.
  const room = validRoom(payload.room) ? payload.room : undefined;
  event.waitUntil(self.registration.showNotification(payload.kind === "your_turn" ? "Your turn" : "Time is running out", {
    body: "Open your game to continue.", tag: `accounts:${payload.game}:${payload.match}`,
    data: { game: payload.game, room }, renotify: false
  }));
});
/** The page's current path. Its `url` is only the address it was loaded with. */
const pathOf = page => new Promise(resolve => {
  const { port1, port2 } = new MessageChannel();
  const done = path => { port1.close(); resolve(path); };
  port1.onmessage = event => done(event.data);
  setTimeout(done, 300);
  page.postMessage({ type: "accounts:where" }, [port2]);
});
async function openHome() {
  const open = await clients.matchAll({ type: "window" });
  const page = open.find(client => new URL(client.url).pathname === "/");
  return page ? page.focus() : clients.openWindow("/");
}
async function openRoom(game, room) {
  const url = `/${game}/rooms/${room}`;
  const open = (await clients.matchAll({ type: "window", includeUncontrolled: true }))
    .filter(client => new URL(client.url).pathname.startsWith(`/${game}/`));
  const paths = await Promise.all(open.map(pathOf));
  const page = open[paths.indexOf(url)];
  if (page) try { return await page.focus(); } catch { /* Open it instead. */ }
  return clients.openWindow(url);
}
self.addEventListener("notificationclick", event => {
  event.notification.close();
  const { game, room } = event.notification.data ?? {};
  // The games page lists invites with a Join button, and games in progress.
  event.waitUntil(Object.hasOwn(names, game) && validRoom(room) ? openRoom(game, room) : openHome());
});
