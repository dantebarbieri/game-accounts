"""Phase 1 local-stack smoke. No credentials or access tokens are printed."""
import datetime
import http.cookies
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

PUBLIC = os.environ.get("SMOKE_PUBLIC_URL", "http://accounts:8080")
INTERNAL = os.environ.get("SMOKE_INTERNAL_URL", "http://172.30.239.2:8081")
ORIGIN = "https://games.localhost"
BASE = "/accounts"
SECRETS = os.environ.get("SMOKE_SECRETS_DIR", "/secrets")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Browser:
    def __init__(self):
        self.cookies = {}
        self.token = None
        self.account = None
        self.opener = urllib.request.build_opener(NoRedirect)

    def call(self, method, path, body=None, cookie=False, expected=200):
        headers = {"Content-Type": "application/json"}
        if cookie:
            headers["Origin"] = ORIGIN
            headers["Cookie"] = "; ".join(
                f"{key}={value}" for key, value in self.cookies.items()
            )
        elif self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        request = urllib.request.Request(
            PUBLIC + BASE + path,
            method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers=headers,
        )
        try:
            response = self.opener.open(request, timeout=20)
        except urllib.error.HTTPError as error:
            response = error
        for value in response.headers.get_all("Set-Cookie", []):
            parsed = http.cookies.SimpleCookie()
            parsed.load(value)
            for key, morsel in parsed.items():
                self.cookies[key] = morsel.value
        data = response.read()
        assert response.status == expected, (
            method, path.split("?")[0], response.status, data.decode()[:500]
        )
        return json.loads(data) if data.startswith(b"{") or data.startswith(b"[") else response.headers

    def session(self, action):
        result = self.call(
            "POST", "/v1/session/" + action,
            {"game": "stratego", "scope": "accounts"}, cookie=True,
        )
        self.token = result.get("access_token")
        self.account = result["account"]
        return result

    def upgrade(self):
        assert self.session("ensure") == {"account": None}
        self.session("guest")
        original = self.account["id"]
        flow = self.call(
            "POST", "/v1/auth/flows",
            {"op": "upgrade", "provider": "dev-fake", "return_to": "/stratego/",
             "dev_subject": "smoke-" + original},
            cookie=True,
        )
        url = urllib.parse.urlsplit(flow["url"])
        authorization = self.call(
            "GET", url.path.removeprefix(BASE) + "?" + url.query,
            cookie=True, expected=303,
        )
        callback = urllib.parse.urlsplit(authorization["Location"])
        done = self.call(
            "GET", callback.path.removeprefix(BASE) + "?" + callback.query,
            cookie=True, expected=303,
        )
        assert done["Location"] == "/stratego/"
        self.session("refresh")
        assert self.account["id"] == original
        assert self.account["kind"] == "full"
        return self


def internal(method, path, body, game="stratego", expected=200):
    with open(f"{SECRETS}/{game}.credential", encoding="utf-8") as file:
        credential = file.read().strip()
    request = urllib.request.Request(
        INTERNAL + path, method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {credential}", "Content-Type": "application/json"},
    )
    try:
        response = urllib.request.urlopen(request, timeout=20)
    except urllib.error.HTTPError as error:
        response = error
    data = response.read()
    assert response.status == expected, (method, path, response.status, data.decode()[:500])
    return json.loads(data)


def main():
    for _ in range(60):
        try:
            with urllib.request.urlopen(PUBLIC + BASE + "/v1/ready", timeout=2) as response:
                assert response.status == 200
            break
        except (OSError, AssertionError):
            time.sleep(2)
    else:
        raise RuntimeError("accounts did not become ready")
    alice = Browser().upgrade()
    bob = Browser().upgrade()
    assert alice.account["id"] != bob.account["id"]
    partition = {
        "game": "stratego", "variant": "stratego", "pool": "stratego:1v1",
        "rated": True, "rules_version": "smoke-1",
    }
    for browser in (alice, bob):
        browser.call("POST", "/v1/matchmaking/queue", partition)
    for _ in range(30):
        status = alice.call("GET", "/v1/matchmaking/state")
        if status["state"] == "reserved":
            break
        time.sleep(0.2)
    else:
        raise RuntimeError("queue did not propose a match")
    request_id = status["request_id"]
    for browser in (alice, bob):
        browser.call("POST", f"/v1/matchmaking/requests/{request_id}/accept", {})
    internal("POST", f"/internal/v1/room-requests/{request_id}",
             {"state": "created", "room_code": "SMOKE"})
    local = str(uuid.uuid4())
    opened = internal("PUT", f"/internal/v1/matches/{local}", {
        **{key: partition[key] for key in ("pool", "variant", "rated", "rules_version")},
        "source": "queue", "request_id": request_id, "room_code": "SMOKE",
        "seats": [{"seat": index, "account_id": browser.account["id"]}
                  for index, browser in enumerate((alice, bob))],
    })
    assert opened["rated_at_open"]
    payload = {
        "placements": [{"seat": 0, "place": 1}, {"seat": 1, "place": 2}],
        "ended_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "duration_secs": 120, "moves": 12,
    }
    result = internal("POST", f"/internal/v1/matches/{local}/result", {"payload": payload})
    assert result["rated"], result
    assert internal("POST", f"/internal/v1/matches/{local}/result", {"payload": payload}) == result
    internal("POST", f"/internal/v1/matches/{local}/result",
             {"payload": {**payload, "moves": 13}}, expected=409)
    internal("POST", f"/internal/v1/matches/{local}/result",
             {"payload": payload}, game="pandemic", expected=404)
    ratings = alice.call("GET", "/v1/me")["ratings"]
    assert any(rating["pool"] == "stratego:1v1" and rating["rating"] > 1500 for rating in ratings)
    assert alice.call("GET", "/v1/matchmaking/state")["state"] == "none"
    history = alice.call("GET", "/v1/me/history")["items"]
    assert len(history) == 1 and history[0]["result"] == "win", history
    report = {
        "schema": 1, "ended_at": payload["ended_at"], "duration_secs": 120, "moves": 12,
        "end": "completed", "rated": True, "pool": "stratego:1v1", "variant": "stratego",
        "rules_version": "smoke-1", "engine_build": "smoke",
        "seats": [
            {"seat": 0, "account_id": alice.account["id"], "kind": "full", "result": "win", "place": 1, "end": "completed", "side": "South"},
            {"seat": 1, "account_id": bob.account["id"], "kind": "full", "result": "loss", "place": 2, "end": "completed", "side": "North"},
        ],
        "metadata": {"end_reason": "flag_captured"}, "replay": {"available": True, "format": 1},
    }
    assert internal("PUT", f"/internal/v1/history/{local}", report)["status"] == "stored"
    assert internal("PUT", f"/internal/v1/history/{local}", report)["status"] == "duplicate"
    internal("PUT", f"/internal/v1/history/{local}", {**report, "moves": 13}, expected=409)
    entry = alice.call("GET", "/v1/me/history?f.side=South")["items"][0]
    detail = alice.call("GET", f"/v1/me/history/{entry['id']}")
    assert detail["source"] == "report" and detail["replay_url"].endswith(f"/replay/{local}"), detail
    assert bob.call("GET", f"/v1/me/history/{entry['id']}")["seat"] == 1
    assert bob.call("GET", "/v1/me/history?result=loss")["items"][0]["id"] == entry["id"]
    kinds = [item["kind"] for item in alice.call("GET", "/v1/me/activity")["items"]]
    assert kinds.count("game_finished") == 1, kinds
    print("PASS signed out -> guest -> fake OAuth upgrade -> reservation -> open -> result -> public rating; idempotency and game isolation")
    print("PASS match-derived history -> game history report (idempotent, conflict-safe) -> owner-only detail and activity")


if __name__ == "__main__":
    main()
