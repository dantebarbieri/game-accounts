// Friends, invites and casual matchmaking on the games portal.
import { accountErrorMessage } from "./errors.js";
import { el, withName } from "./portal.js";
import { formatAccountSymbol } from "./symbol.js";

const PRESENCE = { online: "Online", in_lobby: "Waiting in a game", playing: "Playing", offline: "" };
const byId = id => document.getElementById(id);
const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;

/** Opens the share sheet, or copies where there is none. Returns what to tell the user. */
async function share(url, text) {
  if (navigator.share) {
    try { await navigator.share({ text, url }); return ""; }
    catch (error) { if (error.name === "AbortError") return ""; }
  }
  try { await navigator.clipboard.writeText(url); return "Link copied. Paste it into a message."; }
  catch { return `Copy this link: ${url}`; }
}

export function mountTogether(bearer, account, games) {
  const dialog = byId("play-together"), status = byId("together-status"), page = byId("status");
  let game, friends = [], poll;
  const tell = (message, kind = "success") => { status.textContent = message; status.hidden = !message; status.dataset.kind = kind; };
  const announce = (message, kind = "success") => { page.textContent = message; page.hidden = !message; page.dataset.kind = kind; };
  const show = view => { for (const name of ["choices", "ready", "wait"]) byId(`together-${name}`).hidden = name !== view; };
  const click = (id, callback, report = error => tell(accountErrorMessage(error), "error")) => byId(id).addEventListener("click", async event => {
    const button = event.currentTarget;
    button.disabled = true;
    try { await callback(); } catch (error) { report(error); } finally { button.disabled = false; }
  });

  const chosen = () => [...byId("together-list").querySelectorAll("input:checked")].map(input => input.value);
  const countChosen = () => { byId("together-invite").disabled = !chosen().length; };
  byId("together-list").addEventListener("change", countChosen);

  const open = id => {
    game = games.find(value => value.id === id);
    const accepted = friends.filter(friend => friend.status === "accepted");
    byId("together-title").textContent = `Play ${game.name} with friends`;
    byId("together-friends").hidden = !accepted.length;
    byId("together-list").replaceChildren(byId("together-list").firstElementChild, ...accepted.map(friend => el("label", { className: "game-toggle" },
      el("input", { type: "checkbox", value: friend.id }),
      el("span", { textContent: `${formatAccountSymbol(friend.flag)} ${friend.name}` }),
      el("span", { className: "small", textContent: PRESENCE[friend.presence?.state] ?? "" }))));
    byId("together-match").hidden = !account || !game.matchmaking;
    byId("together-match-help").textContent = game.id === "sorry"
      ? "Sorry! needs four people looking at the same time, so this can take a while."
      : "Waits for someone else who is looking for a game right now.";
    byId("together-solo").href = `${game.url}/`;
    tell(""); countChosen(); show("choices");
    dialog.showModal();
  };
  for (const button of document.querySelectorAll(".together")) {
    button.hidden = false;
    button.addEventListener("click", () => open(button.dataset.game));
  }

  click("together-invite", async () => {
    const party = await bearer("/v1/parties", { game: game.id, to: chosen() }, "POST");
    location.assign(withName(party.url, account.name));
  });
  click("together-link", async () => {
    const party = await bearer("/v1/parties", { game: game.id }, "POST");
    byId("together-url").value = party.url;
    byId("together-open").href = withName(party.url, account?.name);
    show("ready");
  });
  byId("together-url").addEventListener("focus", event => event.target.select());
  click("together-share", async () => tell(await share(byId("together-url").value, `Play ${game.name} with me`)));

  // Leaving the page or closing the dialog stops the search: the server drops
  // anyone who stops asking for about 15 seconds.
  const stop = async () => {
    if (!poll) return;
    clearTimeout(poll); poll = undefined;
    await bearer("/v1/matchmaking/queue", {}, "DELETE").catch(() => {});
  };
  let accepted;
  const search = async () => {
    const state = await bearer("/v1/matchmaking/state");
    if (!poll) return;
    if (state.state === "assigned" || state.state === "playing") { poll = undefined; location.assign(withName(state.url, account.name)); return; }
    if (state.state === "none") {
      poll = undefined; show("choices");
      tell("The search stopped before a game was found. You can try again.", "error");
      return;
    }
    if (state.state === "reserved" && accepted !== state.request_id) {
      accepted = state.request_id;
      await bearer(`/v1/matchmaking/requests/${encodeURIComponent(accepted)}/accept`, {}, "POST");
    }
    byId("together-wait-text").textContent = state.state === "queued" ? `Looking for someone to play ${game.name}. Keep this page open.` : "Found a game. Getting it ready…";
    schedule();
  };
  const schedule = () => {
    poll = setTimeout(() => search().catch(error => { if (poll) { tell(accountErrorMessage(error), "error"); schedule(); } }), 2000);
  };
  click("together-find", async () => {
    await bearer("/v1/matchmaking/casual", { game: game.id }, "POST");
    byId("together-wait-text").textContent = `Looking for someone to play ${game.name}. Keep this page open.`;
    tell(""); show("wait"); schedule();
  });
  click("together-cancel", async () => { await stop(); show("choices"); });
  byId("together-solo").addEventListener("click", () => { void stop(); });
  byId("together-close").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", () => { void stop(); });

  const load = async () => {
    friends = await bearer("/v1/friends");
    byId("friends").hidden = false;
    const order = friend => friend.status !== "accepted" ? friend.requested_by === account.id ? 2 : 0 : 1;
    byId("friend-list").replaceChildren(...friends.sort((a, b) => order(a) - order(b) || a.name.localeCompare(b.name)).map(friend => {
      const incoming = order(friend) === 0;
      const note = incoming ? "wants to be friends" : friend.status !== "accepted" ? "hasn't answered yet" : (PRESENCE[friend.presence?.state] ?? "");
      const act = (label, method, path, className = "") => {
        const button = el("button", { type: "button", textContent: label, className });
        button.setAttribute("aria-label", `${label} ${friend.name}`);
        button.addEventListener("click", async () => {
          if (label === "Remove" && !confirm(`Remove ${friend.name} from your friends?`)) return;
          button.disabled = true;
          try { await bearer(path, method === "POST" ? {} : undefined, method); await load(); }
          catch (error) { announce(accountErrorMessage(error), "error"); button.disabled = false; }
        });
        return button;
      };
      const path = `/v1/friends/${encodeURIComponent(friend.id)}`;
      return el("li", {},
        el("span", {}, el("strong", { textContent: `${formatAccountSymbol(friend.flag)} ${friend.name}` }), " ", el("span", { className: "small", textContent: note })),
        el("span", { className: "friend-actions" },
          incoming && act("Accept", "POST", `${path}/accept`, "primary"),
          act(incoming ? "Decline" : friend.status === "accepted" ? "Remove" : "Cancel", "DELETE", path)));
    }));
  };

  /** Adding someone who already asked accepts their request. */
  const add = async target => {
    const waiting = friends.find(friend => friend.status === "pending" && friend.requested_by !== account.id
      && (friend.id === target.to || friend.name.toLowerCase() === target.name?.toLowerCase()));
    if (waiting) await bearer(`/v1/friends/${encodeURIComponent(waiting.id)}/accept`, {}, "POST");
    else await bearer("/v1/friends", target, "POST");
    await load();
    return waiting ? "You're now friends." : "Friend request sent. They'll see it on their games page.";
  };
  const fail = error => announce(accountErrorMessage(error), "error");
  click("friend-share", async () => announce(await share(`${location.origin}/?friend=${account.id}`, "Add me as a friend for games")), fail);
  byId("friend-add").addEventListener("submit", async event => {
    event.preventDefault();
    const form = event.currentTarget, button = form.querySelector("button");
    button.disabled = true;
    try { announce(await add({ name: form.elements.name.value.trim() })); form.reset(); }
    catch (error) { fail(error); } finally { button.disabled = false; }
  });

  /** Someone opened a friend link: `/?friend=<account id>`. */
  const friendLink = async () => {
    const id = new URLSearchParams(location.search).get("friend");
    if (!id || !UUID.test(id)) return;
    const close = () => { byId("friend-link").hidden = true; history.replaceState(null, "", "/"); };
    if (!account) {
      const person = await bearer(`/v1/profiles/${id}`);
      byId("friend-link-title").textContent = `Sign in to add ${person.name} as a friend`;
      byId("friend-link-login").href = `/accounts/login?return_to=${encodeURIComponent(`/?friend=${id}`)}`;
      byId("friend-link-login").hidden = false;
      byId("friend-link-add").hidden = true;
      byId("friend-link-close").addEventListener("click", close);
      byId("friend-link").hidden = false;
      return;
    }
    if (id === account.id) return close();
    const [person] = await Promise.all([bearer(`/v1/profiles/${id}`), load()]);
    if (person.kind === "bot" || friends.some(friend => friend.id === id && friend.status === "accepted")) return close();
    byId("friend-link-title").textContent = `Add ${person.name} as a friend?`;
    byId("friend-link").hidden = false;
    byId("friend-link-close").addEventListener("click", close);
    click("friend-link-add", async () => { announce(await add({ to: id })); close(); }, fail);
  };
  return { friends: load, friendLink };
}
