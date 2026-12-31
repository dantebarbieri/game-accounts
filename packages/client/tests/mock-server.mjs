import http from "node:http";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
const staticDir = new URL("../../../server/static/", import.meta.url);
const distDir = new URL("../dist/", import.meta.url);
const site = "https://games.danteb.test", port = Number(process.env.ACCOUNTS_MOCK_PORT ?? 4310);
const games = [["stratego","Stratego"],["skyjo","Skyjo"],["sorry","Sorry!"],["pandemic","Pandemic"],["fivecrowns","Five Crowns"],["flip7","Flip 7"],["rage","Rage"]];
const isGame = id => games.some(([game]) => game === id);
let guest = 0, active = 0, maxActive = 0, calls = 0, stale = false, sseConnections = 0;
function jwt(audience, id) { return `e30.${Buffer.from(JSON.stringify({ aud: audience, sub: id, iss: site, exp: Math.floor(Date.now() / 1000) + 600 })).toString("base64url")}.test`; }
const types = { js: "text/javascript", css: "text/css", svg: "image/svg+xml", webmanifest: "application/manifest+json", png: "image/png" };
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://localhost:${port}`);
  const json = (value, status = 200) => { res.writeHead(status, { "Content-Type": "application/json" }); res.end(JSON.stringify(value)); };
  if (url.pathname === "/health") return json({ ok: true });
  if (url.pathname === "/reset") { guest = active = maxActive = calls = sseConnections = 0; stale = url.searchParams.has("stale"); return json({ ok: true }); }
  if (url.pathname === "/metrics") return json({ guest, maxActive, calls, sseConnections });
  // The real alerts worker, asked where the open pages are because a test cannot tap an alert.
  if (url.pathname === "/test-sw.js") { res.writeHead(200, { "Content-Type": types.js }); return res.end(`importScripts("/sw.js");
self.addEventListener("message", event => event.waitUntil(clients.matchAll({ type: "window", includeUncontrolled: true })
  .then(open => Promise.all(open.map(pathOf))).then(paths => event.ports[0].postMessage(paths))));`); }
  const [, first] = url.pathname.split("/");
  // The games are other servers. An empty page is enough to run the client in.
  if (isGame(first)) { res.writeHead(200, { "Content-Type": "text/html" }); return res.end("<!doctype html><title>Game</title><body></body>"); }
  let file = { "/": "index.html", "/sw.js": "sw.js", "/manifest.webmanifest": "manifest.webmanifest" }[url.pathname];
  const path = first === "accounts" ? url.pathname.slice(9) : "";
  if (path === "/v1/config") return json({ providers: [], game_options: games.map(([id, name]) => ({ id, name, url: `${site}/${id}`, matchmaking: id !== "pandemic" })) });
  if (path.startsWith("/v1/") && !/^\/v1\/(session|auth|profiles|parties)/.test(path) && !req.headers.authorization?.startsWith("Bearer ")) return json({ error: "unauthorized" }, 401);
  if (path === "/v1/parties") return json({ id: "p", url: `${site}/skyjo/party/00000000-0000-4000-8000-0000000000aa` });
  if (path === "/v1/me") return json({ id:"guest-1",name:"Guest-test",kind:"guest",flag:null,ratings:[] });
  if (path === "/v1/auth/methods/list") return json({ methods:[] });
  if (["/v1/friends", "/v1/me/invites"].includes(path)) return json([]);
  if (path === "/v1/me/activity") return json({ items:[], next_cursor:null });
  if (path.startsWith("/v1/profiles/")) return json({ id:"player-1",name:"Player",kind:"full",flag:"US",ratings:[{pool:"stratego:1v1",rating:1540,provisional:true}] });
  if (path.startsWith("/v1/session/")) {
    let raw = ""; for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw), action = path.slice(12);
    if (req.headers.origin !== site || req.headers["content-type"] !== "application/json") return json({ error: "csrf" }, 403);
    if (body.scope === "game" && !isGame(body.game)) return json({ error: "unknown_game" }, 400);
    active++; calls++; maxActive = Math.max(active, maxActive);
    await new Promise(resolve => setTimeout(resolve, 75));
    active--;
    if (stale) { stale = false; return json({ error: "stale_refresh" }, 409); }
    let id = /__Host-acct_guest=([^;]+)/.exec(req.headers.cookie ?? "")?.[1];
    const cookie = (value, age) => res.setHeader("Set-Cookie", `__Host-acct_guest=${value}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=${age}`);
    if (action === "logout") { cookie("", 0); return json({ account: null }); }
    if (!id && action === "guest") id = `guest-${++guest}`;
    if (!id) return json({ account: null });
    cookie(id, 600);
    return json({ access_token: jwt(body.scope === "accounts" ? "accounts" : body.game, id), expires_at: Math.floor(Date.now() / 1000) + 600, account: { id, name: "Guest-test", kind: "guest", flag: null } });
  }
  if (path === "/v1/me/games") return json([{ local_ref: "active-1", game: "stratego", url: `${site}/stratego/rooms/ABC`, your_turn: true, deadline: null }]);
  if (path === "/v1/matchmaking/state") return json({ state: "none" });
  if (path === "/v1/events") {
    if (!req.headers.authorization?.startsWith("Bearer ")) return json({}, 401);
    sseConnections++;
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    res.write("id: 1\nevent: your_turn\ndata: {\"match\":\"test\"}\n\n");
    const timer = setInterval(() => res.write(": heartbeat\n\n"), 500);
    req.on("close", () => clearInterval(timer));
    return;
  }
  if (["/claim/skyjo", "/settings", "/login", "/history", "/recover", "/manual/claim"].includes(path) || path.startsWith("/profiles/")) file = "index.html";
  if (/^\/static\/(games\/)?[a-z0-9.-]+$/.test(path)) file = path.slice(8);
  if (file) file = new URL(file, staticDir);
  if (/^\/dist\/[a-z.-]+$/.test(path)) file = new URL(path.slice(6), distDir);
  if (file) {
    try { res.setHeader("Content-Type", types[file.pathname.split(".").pop()] ?? "text/html"); return res.end(await readFile(fileURLToPath(file))); }
    catch { res.writeHead(404); return res.end(); }
  }
  res.writeHead(404); res.end();
});
server.listen(port, "localhost", () => console.log("Mock site ready"));
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => { server.close(); process.exit(0); });
