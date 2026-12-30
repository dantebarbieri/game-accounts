import http from "node:http";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
const staticDir = new URL("../../../server/static/", import.meta.url);
const distDir = new URL("../dist/", import.meta.url);
const accounts = "https://accounts.danteb.test";
const origins = { "https://pandemic.danteb.test": "pandemic", "https://skyjo.danteb.test": "skyjo" };
let guest = 0, active = 0, maxActive = 0, calls = 0, generation = 0, stale = false, sseConnections = 0, cookiesSet = 0;
const servers = [];
function jwt(audience, id) { return `e30.${Buffer.from(JSON.stringify({ aud: audience, sub: id, iss: accounts, exp: Math.floor(Date.now() / 1000) + 600 })).toString("base64url")}.test`; }
for (const port of [4310, 4311, 4312, 4313]) {
  const server = http.createServer(async (req, res) => {
    res.setHeader("Access-Control-Allow-Origin", "*");
    res.setHeader("Access-Control-Allow-Headers", "Authorization,Content-Type,Last-Event-ID");
    res.setHeader("Access-Control-Allow-Methods", "GET,POST,PATCH,DELETE,OPTIONS");
    if (req.method === "OPTIONS") { res.writeHead(204); return res.end(); }
    const url = new URL(req.url, `http://localhost:${port}`);
    const json = (value, status = 200) => { res.writeHead(status, { "Content-Type": "application/json" }); res.end(JSON.stringify(value)); };
    if (url.pathname === "/health") return json({ ok: true });
    if (url.pathname === "/reset") { guest = active = maxActive = calls = generation = sseConnections = cookiesSet = 0; stale = url.searchParams.has("stale"); return json({ ok: true }); }
    if (url.pathname === "/metrics") return json({ guest, maxActive, calls, generation, sseConnections, cookiesSet });
    if (url.pathname === "/v1/config") return json({ games: origins, providers: [], game_options: [
      ...[["stratego","Stratego"],["skyjo","Skyjo"],["sorry","Sorry!"],["pandemic","Pandemic"],["fivecrowns","Five Crowns"],["flip7","Flip 7"],["rage","Rage"]].map(([id, name]) => ({ id, name, origin: `https://${id}.danteb.test`, matchmaking: id !== "pandemic" }))
    ] });
    if (url.pathname === "/v1/me") return json({ id:"guest-1",name:"Guest-test",kind:"guest",flag:null,ratings:[] });
    if (url.pathname === "/v1/auth/methods/list") return json({ methods:[] });
    if (["/v1/friends", "/v1/me/invites"].includes(url.pathname)) return json([]);
    if (url.pathname === "/v1/me/activity") return json({ items:[], next_cursor:null });
    if (url.pathname.startsWith("/v1/profiles/")) return json({ id:"player-1",name:"Player",kind:"full",flag:"US",ratings:[{pool:"stratego:1v1",rating:1540,provisional:true}] });
    if (url.pathname.startsWith("/v1/session/")) {
      let raw = ""; for await (const chunk of req) raw += chunk;
      const body = JSON.parse(raw);
      if (![accounts, "http://localhost:4310"].includes(req.headers.origin) || req.headers["content-type"] !== "application/json") return json({ error: "csrf" }, 403);
      active++; calls++; maxActive = Math.max(active, maxActive);
      await new Promise(resolve => setTimeout(resolve, 75));
      if (stale) { stale = false; active--; return json({ error: "stale_refresh" }, 409); }
      const current = /__Host-acct_guest=([^;]+)/.exec(req.headers.cookie ?? "")?.[1];
      let id = current;
      if (!id || url.pathname.endsWith("/logout")) { guest++; id = `guest-${guest}`; }
      generation++; active--;
      const keep = body.unlocked && current === id;
      if (!keep) cookiesSet++;
      if (!keep) res.setHeader("Set-Cookie", `__Host-acct_guest=${id}; HttpOnly; Secure; SameSite=Lax; Path=/`);
      return json({ access_token: jwt(body.scope === "accounts" ? "accounts" : origins[body.embedder_origin], id), expires_at: Math.floor(Date.now() / 1000) + 600, refresh_token: "must-not-cross-frame", account: { id, name: "Guest-test", kind: "guest", login_methods: ["private-provider"] } });
    }
    if (url.pathname === "/v1/me/games") return json([{ local_ref: "active-1", game: "stratego", url: "https://stratego.danteb.test/rooms/ABC", your_turn: true, deadline: null }]);
    if (url.pathname === "/v1/matchmaking/state") return json({ state: "none" });
    if (url.pathname === "/v1/events") {
      if (!req.headers.authorization?.startsWith("Bearer ")) return json({}, 401);
      sseConnections++;
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      res.write("id: 1\nevent: your_turn\ndata: {\"match\":\"test\"}\n\n");
      const timer = setInterval(() => res.write(": heartbeat\n\n"), 500);
      req.on("close", () => clearInterval(timer));
      return;
    }
    if (url.pathname === "/" && port !== 4310) {
      res.writeHead(200, { "Content-Type": "text/html" });
      return res.end(`<!doctype html><body><iframe id="frame" src="${accounts}/frame"></iframe><script>window.messages=[];window.addEventListener("message",e=>messages.push({origin:e.origin,data:e.data}));window.ask=(id,scope="game",extra={})=>document.querySelector("iframe").contentWindow.postMessage({protocol:"danteb.accounts.v1",type:"token",id,scope,...extra},"${accounts}");</script></body>`);
    }
    let file;
    if ((url.pathname === "/" && port === 4310) || ["/claim/skyjo", "/settings", "/login", "/history"].includes(url.pathname) || url.pathname.startsWith("/profiles/")) file = new URL("index.html", staticDir);
    if (url.pathname === "/frame") file = new URL("frame.html", staticDir);
    if (url.pathname.startsWith("/static/") && /^\/static\/(games\/)?[a-z0-9.-]+$/.test(url.pathname)) file = new URL(url.pathname.slice(8), staticDir);
    if (url.pathname.startsWith("/dist/") && /^\/dist\/[a-z.-]+$/.test(url.pathname)) file = new URL(url.pathname.slice(6), distDir);
    if (file) {
      try { res.setHeader("Content-Type", file.pathname.endsWith(".js") ? "text/javascript" : file.pathname.endsWith(".css") ? "text/css" : file.pathname.endsWith(".svg") ? "image/svg+xml" : "text/html"); return res.end(await readFile(fileURLToPath(file))); }
      catch { res.writeHead(404); return res.end(); }
    }
    res.writeHead(404); res.end();
  });
  await new Promise(resolve => server.listen(port, "localhost", resolve));
  servers.push(server);
}
console.log("Mock accounts and three game origins ready");
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => { for (const server of servers) server.close(); process.exit(0); });
