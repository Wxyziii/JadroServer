"""Exercise real Minecraft servers against a disposable stack from scripts/dev.py.

Running it accepts the Minecraft EULA (https://aka.ms/MinecraftEULA) for the servers it makes, so
it asks for --accept-minecraft-eula. They listen on loopback only and are deleted at the end.
Needs JADRO_GAMES_MEMORY_MB, JADRO_GAMES_ROOT and JADRO_GAMES_NETWORKS=lan=127.0.0.2, plus access
to Mojang, PaperMC, Fabric, NeoForged and Modrinth. Parts run on their own:
paper, fabric, neoforge, pack, vanilla, purpur, forge, oldforge.
"""
import hashlib
import io
import json
import re
import sys
import time
import urllib.parse
import zipfile

from live_containers import Api, wait


class Server:
    def __init__(self, api, kind, version, port):
        self.api, self.name, self.port = api, f"Stage {kind} {version}", port
        draft = {"name": self.name, "machine_id": api.machine, "type": kind, "version": version, "memory_bytes": 1280 << 20, "port": port,
                 "world": {"name": "world", "seed": "jadro", "difficulty": "easy", "gamemode": "survival", "hardcore": False},
                 "max_players": 5, "motd": "Grüße §aJadro", "whitelist": True, "online_mode": True, "networks": ["lan"], "accept_eula": True}
        api("POST", "/v1/games/servers", draft | {"accept_eula": False}, expect=422)
        api("POST", "/v1/games/servers", draft | {"memory_bytes": 1 << 50}, expect=422)
        api("POST", "/v1/games/servers", draft | {"networks": ["tailnet"]}, expect=422)
        api("POST", "/v1/games/servers", draft | {"networks": ["lan", "tailnet"]}, expect=422)
        job = api("POST", "/v1/games/servers", draft, expect=202)
        self.id = next(s["id"] for s in api.items("/v1/games/servers") if s["name"] == self.name)
        self.root = f"/v1/games/servers/{self.id}"
        try:
            assert self.get()["state"] == "installing", self.get()
            api("POST", "/v1/games/servers", draft | {"name": "other"}, expect=409)
            job = self.job(job, 400)
            assert job["state"] == "succeeded", job
        except BaseException:
            self.delete()
            raise

    def get(self):
        return self.api("GET", self.root)

    def job(self, job, seconds=300):
        path = f"/v1/machines/{self.api.machine}/workload-jobs/{job['id']}"
        return wait(lambda: (j := self.api("GET", path))["state"] != "running" and j, seconds, "job")

    def do(self, method, tail, body=None, seconds=300, fails=False):
        job = self.job(self.api(method, self.root + tail, body, expect=202), seconds)
        if (job["state"] == "failed") != fails:
            print("\n".join(str(line) for line in self.log()))
            raise AssertionError((method, tail, job))
        return job

    def act(self, action, **more):
        return self.do("POST", "/actions", {"action": action} | more)

    def up(self, seconds=280):
        def running():
            s = self.get()
            assert s["state"] != "crashed", (s, self.log())
            return s["state"] == "running" and s
        return wait(running, seconds, f"{self.name} running")

    def items(self, tail, **query):
        return self.api.items(self.root + tail, **query)

    def log(self):
        socket = self.api.socket(self.root + "/console")
        socket.sock.settimeout(3)
        lines = []
        try:
            while message := socket.read():
                lines.append(json.loads(message[1]).get("line"))
        except OSError:
            pass
        return lines[-25:]

    def upload(self, name, data):
        u = self.api("POST", self.root + "/uploads", {"path": name, "size": len(data)})
        path = f"{self.root}/uploads/{u['id']}"
        step = 4 << 20
        for at in range(0, len(data), step):
            u = json.loads(self.api.raw("PATCH", path + "/bytes", data[at:at + step], {"Upload-Offset": str(at), "Content-Type": "application/octet-stream"}))
        assert u["offset"] == len(data)
        self.api.raw("POST", path + "/complete", b"", {"Jadro-File-SHA256": hashlib.sha256(data).hexdigest()})
        return u["id"]

    def delete(self):
        wait(lambda: self.get()["state"] not in ("installing", "updating", "starting") or None, 200, "quiet before deleting")
        s = self.get()
        query = urllib.parse.urlencode({"revision": s["revision"], "delete_data": "true", "confirm_name": s["name"]})
        self.do("DELETE", "?" + query)


def settings(server):
    return {p["key"]: p for p in server.items("/properties")}


def paper(api):
    versions = next(t for t in api("GET", "/v1/games/catalog")["types"] if t["id"] == "paper")["versions"]
    assert len(versions) > 20, versions
    s = Server(api, "paper", "1.21.10", 25701)
    try:
        assert s.get()["update_available"], s.get()
        s.act("start")
        server = s.up()
        assert server["addresses"] == [{"network": "lan", "host": "127.0.0.2", "port": 25701}], server
        assert server["players_online"] == 0 and server["memory_bytes"] > 0 and server["icon"] is None, server
        api("POST", s.root + "/actions", {"action": "start"}, expect=409)

        # Console: history, a command and its answer, and the audit trail.
        console = api.socket(s.root + "/console")
        console.until(lambda l: "Done (" in (l.get("line") or ""))
        console.send(json.dumps({"command": "/say hello-from-jadro"}))
        line = console.until(lambda l: "hello-from-jadro" in (l.get("line") or ""))
        assert line["level"] == "info" and abs(line["time"] - time.time()) < 30, line
        audit = api("GET", "/v1/audit?order=desc&limit=100")
        assert "say hello-from-jadro" in json.dumps(audit), audit

        # Settings: typed, live where possible, kept for the next start otherwise.
        p = settings(s)
        assert p["motd"]["value"] == "Grüße §aJadro" and p["difficulty"]["kind"] == "choice" and p["pvp" if "pvp" in p else "allow-flight"]["kind"] == "boolean", p
        assert not [k for k in p if "rcon" in k or "secret" in k or k == "server-port"], list(p)
        api("PATCH", s.root + "/properties", {"difficulty": "hard", "view-distance": "6", "max-players": "7"}, expect=204)
        console.until(lambda l: "difficulty" in (l.get("line") or "").lower())
        for bad in [{"view-distance": "abc"}, {"rcon.password": "x"}, {"server-port": "1"}, {"difficulty": "extreme"}]:
            api("PATCH", s.root + "/properties", bad, expect=422)

        # Players by name, with Mojang's account.
        api("POST", s.root + "/players", {"name": "jeb_"}, expect=204)
        jeb = next(p for p in s.items("/players") if p["name"] == "jeb_")
        assert jeb["uuid"] == "853c80ef-3c37-49fd-aa49-938b674adae6" and jeb["whitelisted"] and not jeb["online"], jeb
        api("POST", f"{s.root}/players/{jeb['uuid']}/actions", {"action": "op"}, expect=204)
        api("POST", f"{s.root}/players/{jeb['uuid']}/actions", {"action": "ban", "reason": "test"}, expect=204)
        jeb = next(p for p in s.items("/players") if p["name"] == "jeb_")
        assert jeb["operator"] and jeb["banned"], jeb
        api("POST", s.root + "/players", {"name": "x; stop"}, expect=422)

        # A backup while it runs, and what is refused while it runs.
        s.do("POST", "/backups")
        backup = s.items("/backups")[0]
        assert backup["size_bytes"] > 100_000 and backup["reason"] == "manual", backup
        api("POST", f"{s.root}/backups/{backup['id']}/restore", expect=409)
        file = next(c for c in s.items("/config") if c["path"] == "server.properties")
        assert file["read_only"] and file["owner"] == "Minecraft", file
        bukkit = api("GET", s.root + "/config/file?path=bukkit.yml")
        api("GET", s.root + "/config/file?path=ops.json", expect=404)
        api("GET", s.root + "/config/file?path=../etc/passwd", expect=404)
        saved = api("PUT", s.root + "/config/file", {"path": "bukkit.yml", "text": bukkit["text"] + "# mine\n", "revision": bukkit["revision"]})
        api("PUT", s.root + "/config/file", {"path": "bukkit.yml", "text": "x", "revision": bukkit["revision"]}, expect=409)
        assert saved["text"].endswith("# mine\n")

        # A schedule runs on the next minute.
        bad = [{"action": "backup", "cron": "61 * * * *", "enabled": True}]
        api("PUT", s.root + "/schedules", bad, expect=422)
        plan = [{"id": "", "action": "command", "cron": "* * * * *", "command": "say on-schedule", "enabled": True}]
        assert api("PUT", s.root + "/schedules", plan)["items"][0]["id"]
        scheduled = api.socket(s.root + "/console")
        scheduled.until(lambda l: "on-schedule" in (l.get("line") or ""), 75)
        scheduled.close()
        api("PUT", s.root + "/schedules", [], expect=200)

        # Plugins from Modrinth. LuckPerms is a plugin that names its loaders.
        hits = api("GET", s.root + "/addons/search?source=modrinth&kind=plugin&q=luckperms")["items"]
        plugin = next(h for h in hits if h["name"] == "LuckPerms")
        version = s.items("/addons/versions", source="modrinth", project=plugin["id"], kind="plugin")[0]
        s.do("POST", "/addons", {"source": "modrinth", "project": plugin["id"], "version": version["id"]})

        # The console stays connected while the server restarts.
        s.act("restart")
        s.up()
        seen = console.until(lambda l: "LuckPerms" in (l.get("line") or ""), 60)
        console.until(lambda l: "Done (" in (l.get("line") or ""), 60)
        console.close()
        assert seen and settings(s)["view-distance"]["value"] == "6", settings(s)
        assert s.get()["max_players"] == 7
        assert [a["name"] for a in s.items("/addons", kind="plugin")] == ["LuckPerms"]

        # Update, which backs up first, then go back to the first backup.
        s.act("update", version="1.21.11")
        server = s.up()
        assert server["version"] == "1.21.11", server
        api("POST", s.root + "/actions", {"action": "update", "version": "1.21.10"}, expect=409)
        assert s.items("/backups")[0]["reason"] == "update"
        s.act("stop")
        wait(lambda: s.get()["state"] == "stopped", 30, "stopped")
        history = s.items("/telemetry", after=0)
        assert history and history[0]["players_online"] == 0 and history[-1]["memory_bytes"] > 0, history
        # While stopped, players are changed in the files.
        api("POST", f"{s.root}/players/{jeb['uuid']}/actions", {"action": "pardon"}, expect=204)
        assert not next(p for p in s.items("/players") if p["name"] == "jeb_")["banned"]
        s.do("POST", f"/backups/{backup['id']}/restore")
        server = s.get()
        assert server["version"] == "1.21.10" and server["state"] == "stopped", server
        assert "# mine" not in api("GET", s.root + "/config/file?path=bukkit.yml")["text"]
        assert s.items("/addons", kind="plugin") == [], "the plugin came after the backup"
        world = s.items("/worlds")
        assert [w["name"] for w in world] == ["world"] and world[0]["active"] and world[0]["size_bytes"] > 1_000_000, world
        s.act("start")
        s.up()
        # Typing stop in the console ends it for good.
        console = api.socket(s.root + "/console")
        console.send(json.dumps({"command": "stop"}))
        wait(lambda: s.get()["state"] == "stopped", 60, "stopped from the console")
        time.sleep(6)
        assert s.get()["state"] == "stopped", s.get()
        console.close()

        # Removing keeps the world; it can come back.
        s.do("DELETE", f"?revision={s.get()['revision']}")
        assert not any(x["id"] == s.id for x in api.items("/v1/games/servers"))
        assert any(x["id"] == s.id for x in api.items("/v1/games/servers", removed="true"))
        s.api("POST", s.root + "/actions", {"action": "bring_back"}, expect=202)
        s.act("start")
        s.up()
    finally:
        s.delete()
    print("PASS paper")


def fabric(api):
    s = Server(api, "fabric", "1.21.1", 25702)
    try:
        assert {x["id"]: x["available"] for x in api("GET", "/v1/games/sources")["items"]} == {"modrinth": True, "curseforge": False}
        api("GET", s.root + "/addons/search?source=curseforge&kind=mod&q=", expect=409)
        find = lambda q, kind="mod": api("GET", s.root + "/addons/search?" + urllib.parse.urlencode({"source": "modrinth", "kind": kind, "q": q}))
        lithium = next(h for h in find("lithium")["items"] if h["name"] == "Lithium")
        picture = api.raw("GET", lithium["icon"])
        assert len(picture) > 500
        api.raw("GET", "/v1/games/icon?key=00000000000000000000", expect=404)

        # One version back, so there is an update; its dependencies come along.
        chosen = next(h for h in find("chunky")["items"] if h["name"] == "Chunky")
        older = s.items("/addons/versions", source="modrinth", project=lithium["id"], kind="mod")[1]
        chunky = s.items("/addons/versions", source="modrinth", project=chosen["id"], kind="mod")[0]
        choice = {"source": "modrinth", "project": chosen["id"], "version": chunky["id"]}
        plan = api("POST", s.root + "/addons/plan", choice)
        assert [i["name"] for i in plan["install"]] == ["Chunky", "Fabric API"] and not plan["problems"], plan
        s.do("POST", "/addons", choice)
        s.do("POST", "/addons", {"source": "modrinth", "project": lithium["id"], "version": older["id"]})
        wrong = s.items("/addons/versions", source="modrinth", project=lithium["id"], kind="modpack")
        wrong = next(v for v in wrong if "1.21.1" not in v["game_versions"])
        api("POST", s.root + "/addons", {"source": "modrinth", "project": lithium["id"], "version": wrong["id"]}, expect=409)
        mods = {a["name"]: a for a in s.items("/addons", kind="mod")}
        assert set(mods) == {"Chunky", "Fabric API", "Lithium"}, mods
        assert mods["Lithium"]["update_available"] and not mods["Chunky"]["update_available"], mods["Lithium"]

        s.act("start")
        s.up()
        loaded = "\n".join(l for l in s.log() + [] if l)
        one = f"{s.root}/addons/{mods['Lithium']['id']}"
        api("PATCH", one, {"pinned": True}, expect=202)
        assert s.do("POST", "/addons/update")["output"]
        mods = {a["name"]: a for a in s.items("/addons", kind="mod")}
        assert mods["Lithium"]["version"] == older["name"] and mods["Lithium"]["pinned"], "a pinned mod stays"
        api("PATCH", one, {"pinned": False}, expect=202)
        s.do("POST", "/addons/update")
        mods = {a["name"]: a for a in s.items("/addons", kind="mod")}
        assert mods["Lithium"]["version"] != older["name"], mods["Lithium"]
        api("PATCH", f"{s.root}/addons/{mods['Chunky']['id']}", {"enabled": False}, expect=202)
        s.act("restart")
        s.up()
        s.do("POST", "/actions", {"action": "stop"})
        wait(lambda: s.get()["state"] == "stopped", 60)

        # An uploaded mod says what it is; one for another loader is refused.
        def jar(files):
            data = io.BytesIO()
            with zipfile.ZipFile(data, "w") as z:
                for name, text in files.items():
                    z.writestr(name, text)
            return data.getvalue()
        own = jar({"fabric.mod.json": json.dumps({"schemaVersion": 1, "id": "jadrostage", "version": "1.5", "name": "Jadro Stage"}), "pad": "x" * 5_000_000})
        s.do("POST", "/addons", {"upload": s.upload("jadro-stage.jar", own)})
        assert next(a for a in s.items("/addons", kind="mod") if a["source"] == "file")["version"] == "1.5"
        error = api("POST", s.root + "/addons", {"upload": s.upload("p.jar", jar({"plugin.yml": "name: P\nversion: 1\n"}))}, expect=422)
        assert "Paper" in error["error"]["message"], error

        # A modpack made here, so its content is known: two mods, one for players only, and files.
        known = {m["name"]: m for m in s.items("/addons", kind="mod")}
        packs = find("", "modpack")
        assert packs["total"] > 1000 and packs["items"][0]["icon"], packs["total"]
        ferrite = next(h for h in find("ferritecore")["items"] if "Ferrite" in h["name"])
        pinned = s.items("/addons/versions", source="modrinth", project=ferrite["id"], kind="mod")
        exported = api.raw("GET", s.root + "/modpack/export?format=mrpack")
        index = json.loads(zipfile.ZipFile(io.BytesIO(exported)).read("modrinth.index.json"))
        assert {f["path"].split("/")[-1][:4].lower() for f in index["files"]} >= {"fabr"}, index
        assert "overrides/mods/jadro-stage.jar" in zipfile.ZipFile(io.BytesIO(exported)).namelist()
        api_file = next(f for f in index["files"] if "fabric-api" in f["path"])
        client = dict(api_file, path="mods/client-only.jar", env={"client": "required", "server": "unsupported"})
        pack = lambda version, config: jar({"modrinth.index.json": json.dumps({"formatVersion": 1, "game": "minecraft", "name": "Stage Pack", "versionId": version,
                "files": [api_file, client], "dependencies": index["dependencies"]}),
            "overrides/config/stage.toml": config, "server-overrides/config/server.toml": "b = 1\n", "overrides/mods/packed.jar": jar({"fabric.mod.json": json.dumps({"schemaVersion": 1, "id": "packed", "version": "2", "name": "Packed"})})})
        s.do("POST", "/modpack", {"upload": s.upload("Stage Pack.mrpack", pack("1", "a = 1\npassword = \"secret\"\n")), "keep_changes": True})
        state = api("GET", s.root + "/modpack")
        assert (state["name"], state["version"], state["loader"], state["game_version"]) == ("Stage Pack", "1", "Fabric", "1.21.1"), state
        # The mods that were here before are the owner's additions.
        assert {c["name"] for c in state["changes"] if c["kind"] == "added"} == {"Chunky", "Lithium", "Jadro Stage"}, state["changes"]
        mods = {a["name"]: a for a in s.items("/addons", kind="mod")}
        assert mods["Packed"]["from_pack"] and not mods["Chunky"]["enabled"] and "client-only.jar" not in json.dumps(mods), mods
        config = api("GET", s.root + "/config/file?path=config/stage.toml")
        assert "secret" not in config["text"] and "a = 1" in config["text"], config
        api("PUT", s.root + "/config/file", {"path": "config/stage.toml", "text": config["text"].replace("a = 1", "a = 5"), "revision": config["revision"]})
        api("DELETE", f"{s.root}/addons/{mods['Packed']['id']}", expect=202)
        s.do("POST", "/modpack", {"upload": s.upload("Stage Pack.mrpack", pack("2", "a = 9\n")), "keep_changes": True})
        state = api("GET", s.root + "/modpack")
        kinds = {(c["kind"], c["name"]): c["id"] for c in state["changes"]}
        assert state["version"] == "2" and {("removed", "Packed"), ("config", "config/stage.toml"), ("added", "Lithium")} <= set(kinds), state
        assert "a = 5" in api("GET", s.root + "/config/file?path=config/stage.toml")["text"], "the owner's settings survive an update"
        s.do("DELETE", "/modpack/changes/" + kinds["config", "config/stage.toml"])
        assert api("GET", s.root + "/config/file?path=config/stage.toml")["text"] == "a = 9\n"
        s.do("DELETE", "/modpack/changes/" + kinds["removed", "Packed"])
        assert any(a["name"] == "Packed" for a in s.items("/addons", kind="mod"))
        evil = jar({"modrinth.index.json": json.dumps({"files": [dict(api_file, path="../../evil.jar")], "dependencies": index["dependencies"]})})
        api("POST", s.root + "/modpack", {"upload": s.upload("evil.mrpack", evil)}, expect=422)
        s.act("start")
        s.up()
        api("POST", s.root + "/modpack", {"upload": "x"}, expect=409)
        s.do("POST", "/actions", {"action": "stop"})
        wait(lambda: s.get()["state"] == "stopped", 60)
        api("DELETE", s.root + "/modpack", expect=204)
        api("GET", s.root + "/modpack", expect=404)
        assert {"Lithium", "Packed"} <= {a["name"] for a in s.items("/addons", kind="mod")}, "the mods stay"
        del known, pinned, loaded
    finally:
        s.delete()
    print("PASS fabric")


def neoforge(api):
    s = Server(api, "neoforge", "1.21.1", 25703)
    try:
        s.act("start")
        s.up()
        s.act("kill")
        wait(lambda: s.get()["state"] == "stopped", 30)
        # A real pack from Modrinth's search, installed by its version.
        # A broken configuration makes it crash; Jadro gives up after a few tries and says so.
        files = [c["path"] for c in s.items("/config")]
        assert any(re.match(r"config/.*\.toml", f) for f in files), files
        broken = io.BytesIO()
        with zipfile.ZipFile(broken, "w") as z:
            z.writestr("META-INF/neoforge.mods.toml", 'modLoader="javafml"\nloaderVersion="[1,)"\nlicense="x"\n[[mods]]\nmodId="broken"\nversion="1"\ndisplayName="Broken"\n[[dependencies.broken]]\nmodId="missingmod"\ntype="required"\nversionRange="[1,)"\nordering="NONE"\nside="BOTH"\n')
        s.do("POST", "/addons", {"upload": s.upload("broken.jar", broken.getvalue())})
        s.act("start")
        crashed = wait(lambda: (x := s.get())["state"] == "crashed" and x["detail"] and "several times" in x["detail"] and x, 200, "giving up")
        assert crashed["players_online"] is None, crashed
        assert any("missingmod" in (l or "") for l in s.log()), s.log()
        mod = next(a for a in s.items("/addons", kind="mod") if a["name"] == "Broken")
        s.do("DELETE", f"/addons/{mod['id']}")
        s.act("start")
        s.up()
    finally:
        s.delete()
    print("PASS neoforge")


def kinds(api, kind, version, port):
    """The other server types: they install, run, take a command and stop."""
    s = Server(api, kind, version, port)
    try:
        s.act("start")
        s.up()
        console = api.socket(s.root + "/console")
        console.send(json.dumps({"command": "say hello"}))
        console.until(lambda l: "hello" in (l.get("line") or ""))
        s.act("stop")
        wait(lambda: s.get()["state"] == "stopped", 60)
        assert s.items("/worlds")[0]["size_bytes"] > 100_000
    finally:
        s.delete()
    print("PASS", kind, version)


def pack(api):
    """A real modpack from Modrinth, then an update of it that keeps the owner's changes."""
    s = Server(api, "fabric", "1.21.1", 25707)
    try:
        hits = api("GET", s.root + "/addons/search?source=modrinth&kind=modpack&q=adrenaline")["items"]
        found = next(h for h in hits if h["name"] == "Adrenaline")
        versions = [v for v in s.items("/addons/versions", source="modrinth", project=found["id"], kind="modpack") if "fabric" in v["loaders"]]
        fits = [v for v in versions if v["channel"] == "release" and v["game_versions"] == ["1.21.1"]]
        new, old = fits[:2]
        choice = lambda v: {"source": "modrinth", "project": found["id"], "version": v["id"], "keep_changes": True}
        s.do("POST", "/modpack", choice(old))
        state = api("GET", s.root + "/modpack")
        assert state["name"] == "Adrenaline" and state["update_available"] == new["name"] and state["icon"] and not state["changes"], state
        mods = s.items("/addons", kind="mod")
        assert len(mods) == state["mods"] > 3 and all(m["from_pack"] and m["source"] == "modrinth" for m in mods), mods
        s.act("start")
        s.up()
        s.act("stop")
        wait(lambda: s.get()["state"] == "stopped", 60)
        off, gone = [m for m in mods if "fabric" not in m["name"].lower()][:2]
        api("PATCH", f"{s.root}/addons/{off['id']}", {"enabled": False}, expect=202)
        api("DELETE", f"{s.root}/addons/{gone['id']}", expect=202)
        s.do("POST", "/modpack", choice(new))
        state = api("GET", s.root + "/modpack")
        assert state["version"] == new["name"], state
        assert {("disabled", off["name"]), ("removed", gone["name"])} <= {(c["kind"], c["name"]) for c in state["changes"]}, state
        index = json.loads(zipfile.ZipFile(io.BytesIO(api.raw("GET", s.root + "/modpack/export"))).read("modrinth.index.json"))
        assert index["dependencies"]["fabric-loader"] and index["files"], index
        assert s.get()["icon"], "the server shows its modpack's picture"
        s.act("start")
        s.up()
    finally:
        s.delete()
    print("PASS pack", old["name"], "→", new["name"])


if __name__ == "__main__":
    if "--accept-minecraft-eula" not in sys.argv:
        raise SystemExit("read https://aka.ms/MinecraftEULA and pass --accept-minecraft-eula")
    target = Api(sys.argv[1])
    wait(lambda: "games.manage" in target("GET", "/v1/account")["capabilities"], what="the Agent's offer")
    {"paper": paper, "fabric": fabric, "neoforge": neoforge, "pack": pack,
     "vanilla": lambda a: kinds(a, "vanilla", a("GET", "/v1/games/catalog")["types"][0]["versions"][0]["id"], 25704),
     "purpur": lambda a: kinds(a, "purpur", "1.21.11", 25705),
     "forge": lambda a: kinds(a, "forge", "1.20.1", 25706),
     "oldforge": lambda a: kinds(a, "forge", "1.16.5", 25708)}[sys.argv[2]](target)
