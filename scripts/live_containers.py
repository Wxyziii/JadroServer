"""Exercise live container management against a disposable stack from scripts/dev.py.

Start dev.py on a Linux test machine with a rootless Docker daemon and JADRO_DOCKER_MANAGE=1,
JADRO_DOCKER_CONSOLE=1 and JADRO_DOCKER_SOCKET set. Then run this with its client.json.
"""
import base64
import http.client
import json
from pathlib import Path
import secrets
import socket
import ssl
import sys
import time
import urllib.parse
import urllib.request


class Api:
    def __init__(self, client):
        info = json.loads(Path(client).read_text())
        self.url, self.machine = info["url"], info["machine_id"]
        self.tls = ssl.create_default_context(cafile=info["ca_file"])
        self.token = (Path(client).parent / "admin").read_text()
        self.connection = None
        self.docker = f"/v1/machines/{self.machine}/docker"

    def raw(self, method, path, body=None, headers=None, expect=None, timeout=120):
        data = body if isinstance(body, bytes) or body is None else json.dumps(body).encode()
        headers = {"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"} | (headers or {})
        # One connection for all requests, as the apps do; Core limits how many may be opened.
        for attempt in range(2):
            try:
                if not self.connection:
                    host = urllib.parse.urlparse(self.url).netloc
                    self.connection = http.client.HTTPSConnection(host, context=self.tls, timeout=timeout)
                self.connection.request(method, path, data, headers)
                response = self.connection.getresponse()
                status, answer = response.status, response.read()
                break
            except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError):
                # An idle connection was closed meanwhile.
                self.connection = None
                if attempt:
                    raise
        good = status in (expect if isinstance(expect, tuple) else (expect,)) if expect else status < 300
        assert good, f"{method} {path}: {status} {answer[:400]!r}"
        return answer

    def __call__(self, method, path, body=None, expect=None, **options):
        answer = self.raw(method, path, body, expect=expect, **options)
        return json.loads(answer) if answer else None

    def items(self, path, **query):
        out, after = [], None
        while True:
            page = self("GET", path + "?" + urllib.parse.urlencode(query | ({"after": after} if after else {})))
            out += page["items"]
            after = page["next_after"]
            if not after:
                return out

    def socket(self, path, token=None):
        return Socket(self, path, token or self.token)


class Socket:
    """A small WebSocket client, so the test needs nothing but Python."""

    def __init__(self, api, path, token):
        port = urllib.parse.urlparse(api.url).port
        self.sock = api.tls.wrap_socket(socket.create_connection(("127.0.0.1", port), timeout=30), server_hostname="localhost")
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        self.sock.sendall((f"GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                           f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\nAuthorization: Bearer {token}\r\n\r\n").encode())
        self.file = self.sock.makefile("rb")
        self.status = int(self.file.readline().split()[1])
        while self.file.readline() not in (b"\r\n", b""):
            pass

    def read(self):
        """(opcode, data), or None when it closed."""
        while True:
            head = self.file.read(2)
            if len(head) < 2:
                return None
            size = head[1] & 127
            if size > 125:
                size = int.from_bytes(self.file.read(2 if size == 126 else 8), "big")
            data = self.file.read(size)
            if head[0] & 15 == 8:
                return None
            if head[0] & 15 in (1, 2):
                return head[0] & 15, data

    def until(self, test, seconds=30):
        deadline = time.monotonic() + seconds
        while (left := deadline - time.monotonic()) > 0:
            self.sock.settimeout(left)
            message = self.read()
            assert message, "the stream closed early"
            value = json.loads(message[1])
            if test(value):
                return value
        raise AssertionError("the expected message didn't come")

    def send(self, data, opcode=1):
        data = data.encode() if isinstance(data, str) else data
        mask = secrets.token_bytes(4)
        size = bytes([0x80 | len(data)]) if len(data) < 126 else bytes([0x80 | 126]) + len(data).to_bytes(2, "big")
        self.sock.sendall(bytes([0x80 | opcode]) + size + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def close(self):
        self.sock.close()


def page(port, path=""):
    """A page from a container, once its server is up: Docker accepts connections before that."""
    def read():
        try:
            return urllib.request.urlopen(f"http://127.0.0.1:{port}/{path}", timeout=5).read()
        except OSError:
            return None
    return wait(read, 30, f"port {port}")


def wait(check, seconds=60, what="condition"):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.5)
    raise AssertionError(f"timed out: {what}")


def main(client):
    api = Api(client)
    d = api.docker
    wait(lambda: "containers.manage" in api("GET", "/v1/account")["capabilities"], what="the Agent's offer")
    tag = secrets.token_hex(3)
    name, project = f"stage-{tag}", f"stage{tag}"
    engine = api("GET", d)
    assert engine["engine_version"] and engine["memory_bytes"] > 0 and engine["disk"]["images_bytes"] is not None, engine

    # Without a session nothing is visible.
    api.raw("GET", d + "/containers", headers={"Authorization": "Bearer " + "0" * 64}, expect=(401, 403))

    events = api.socket(d + "/events")
    assert events.status == 101
    draft = {"name": name, "image": "nginx:1.27-alpine", "ports": [{"host": 18080, "container": 80, "protocol": "tcp"}],
             "mounts": [{"type": "volume", "name": f"data-{tag}", "target": "/data", "read_only": False}],
             "env": [{"name": "APP_PASSWORD", "value": "hidden", "secret": True}, {"name": "TZ", "value": "UTC", "secret": False}],
             "restart_policy": "unless-stopped", "memory_limit_bytes": 64 << 20, "start": True}
    job = api("POST", d + "/containers", draft, expect=202)
    if job["state"] == "running":
        job = wait(lambda: (j := api("GET", f"/v1/machines/{api.machine}/workload-jobs/{job['id']}"))["state"] != "running" and j, 300)
    assert job["state"] == "succeeded", job
    try:
        find = lambda: next((c for c in api.items(d + "/containers") if c["name"] == name), None)
        row = find()
        assert row["state"] == "running" and row["memory_limit_bytes"] == 64 << 20, row
        assert row["ports"] == [{"host_ip": "127.0.0.1", "host": 18080, "container": 80, "protocol": "tcp"}], row["ports"]
        assert b"nginx" in page(18080)
        events.until(lambda e: e["type"] == "container.changed" and e["id"] == row["id"])
        stats = events.until(lambda e: e["type"] == "container.stats" and e["id"] == row["id"] and e["cpu_percent"] is not None)
        assert stats["memory_bytes"] > 0, stats
        c = f"{d}/containers/{row['id']}"
        detail = api("GET", c)
        env = {e["name"]: e for e in detail["env"]}
        assert env["APP_PASSWORD"] == {"name": "APP_PASSWORD", "value": None, "secret": True} and env["TZ"]["value"] == "UTC"
        assert "hidden" not in json.dumps(detail)

        logs = api.socket(c + "/logs?tail=50")
        page(18080, "?seen=" + tag)
        line = logs.until(lambda v: tag in v.get("line", ""))
        assert line["stream"] == "stdout" and abs(line["time"] - time.time()) < 60, line
        logs.close()

        shell = api.socket(c + "/console")
        shell.send(json.dumps({"rows": 30, "cols": 100}))
        shell.send(b"echo con$((40+2))sole\n", opcode=2)
        seen = b""
        while b"con42sole" not in seen:
            seen += shell.read()[1]
        shell.close()

        for action, state in [("pause", "paused"), ("resume", "running"), ("restart", "running"), ("stop", "exited"), ("start", "running")]:
            api("POST", c + "/actions", {"action": action}, expect=202)
            assert find()["state"] == state, (action, find())
        api("POST", c + "/actions", {"action": "explode"}, expect=422)
        error = api("DELETE", f"{d}/volumes/data-{tag}", expect=409)
        assert "in use" in error["error"]["message"], error
        error = api("POST", d + "/containers", draft | {"name": name + "b"}, expect=409)
        assert "18080" in error["error"]["message"] or "port" in error["error"]["message"], error
        assert not any(x["name"] == name + "b" for x in api.items(d + "/containers")), "a failed container stays behind"
        for bad in [{"networks": ["host"]}, {"mounts": [{"type": "bind", "name": "/etc", "target": "/x"}]},
                    {"mounts": [{"type": "volume", "name": "jadro-game-abcd-data", "target": "/x"}]}]:
            api("POST", d + "/containers", draft | {"name": "bad", "ports": []} | bad, expect=422)

        image = next(i for i in api.items(d + "/images") if "nginx:1.27-alpine" in i["tags"])
        assert row["id"] in image["used_by"] and image["size_bytes"] > 0
        assert any(v["name"] == f"data-{tag}" and v["used_by"] == [name] for v in api.items(d + "/volumes"))
        assert any(n["name"] == "bridge" for n in api.items(d + "/networks"))

        good = "services:\n  web:\n    image: nginx:1.27-alpine  # kept\n    ports: ['18081:80']\n  idle:\n    image: nginx:1.27-alpine\n"
        for bad in ["services:\n  a:\n    image: x\n    privileged: true\n", "services: {a: {image: x, volumes: ['/:/host']}}",
                    "services: {a: {image: x, env_file: /etc/passwd}}", "services: {a: {image: x, network_mode: host}}", "nonsense"]:
            api("PUT", f"{d}/projects/{project}", {"compose": bad}, expect=422)
        checked = api("POST", d + "/projects/validate", {"compose": "services:\n  a:\n    imag: x\n"})
        assert checked["problems"], checked
        saved = api("PUT", f"{d}/projects/{project}", {"compose": good})
        api("PUT", f"{d}/projects/{project}", {"compose": good + "#\n"}, expect=409)
        saved = api("PUT", f"{d}/projects/{project}", {"compose": good + "# 2\n", "revision": saved["revision"]})
        api("PUT", f"{d}/projects/{project}", {"compose": good, "revision": "1"}, expect=409)
        assert api("GET", f"{d}/projects/{project}/compose")["text"] == good + "# 2\n"
        api("POST", f"{d}/projects/{project}/actions", {"action": "up"}, expect=202)
        mine = wait(lambda: (p := next(p for p in api.items(d + "/projects") if p["name"] == project))["state"] == "running" and p)
        assert mine["editable"] and sorted(s["name"] for s in mine["services"]) == ["idle", "web"], mine
        assert b"nginx" in page(18081)
        web = next(x for x in api.items(d + "/containers") if x["project"] == project and x["ports"])
        assert web["ports"][0]["host_ip"] == "127.0.0.1", web
        api("DELETE", f"{d}/projects/{project}", expect=409)
        api("POST", f"{d}/projects/{project}/actions", {"action": "down"}, expect=202)
        api("DELETE", f"{d}/projects/{project}", expect=204)

        dry = api("POST", d + "/prune", {"images": True, "build_cache": True, "dry_run": True})
        assert dry["dry_run"] and dry["freed_bytes"] >= 0
        api("POST", c + "/actions", {"action": "stop"}, expect=202)
        api("POST", c + "/actions", {"action": "remove"}, expect=202)
        assert find() is None
        api("DELETE", f"{d}/volumes/data-{tag}", expect=202)
        kinds = [(a["kind"], a["detail"]) for a in api.items(d + "/activity") if a["subject"] in (name, project, f"data-{tag}")]
        assert ("container", "Created") in kinds and ("project", "Taken down") in kinds and ("volume", "Removed") in kinds, kinds
    finally:
        left = find()
        if left:
            api("POST", f"{d}/containers/{left['id']}/actions", {"action": "stop"}, expect=(202, 409))
            api("POST", f"{d}/containers/{left['id']}/actions", {"action": "remove"}, expect=(202, 409))
    events.close()
    print("PASS live containers")


def revoked(client):
    """Ends the stack's usefulness: a machine whose credential was revoked gets no more requests."""
    api = Api(client)
    assert api.items(api.docker + "/networks")
    api("DELETE", f"/v1/machines/{api.machine}/credential")
    api("GET", api.docker + "/networks", expect=(404, 503))
    print("PASS revoked machine")


if __name__ == "__main__":
    revoked(sys.argv[1]) if "--revoke" in sys.argv else main(sys.argv[1])
