"""Run both real binaries with a temporary SQLite database and local TLS."""
import base64
import contextlib
from concurrent.futures import ThreadPoolExecutor
import hashlib
import io
import json
import tarfile
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import zlib
import urllib.request


def local_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait(check, timeout=30):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            result = check()
            if result:
                return result
        except (OSError, urllib.error.URLError) as error:
            last_error = error
        time.sleep(0.2)
    raise AssertionError(f"timed out waiting for {check.__name__}: {last_error}")


def connect_events(stack, port, path, token, tls, cookie=None, expected=101, query=""):
    raw = stack.enter_context(socket.create_connection(("127.0.0.1", port), timeout=10))
    sock = stack.enter_context(tls.wrap_socket(raw, server_hostname="localhost"))
    key = base64.b64encode(secrets.token_bytes(16)).decode()
    auth = f"Authorization: Bearer {token}" if cookie is None else (
        f"Cookie: {cookie}\r\nOrigin: https://localhost:{port}"
    )
    sock.sendall((
        f"GET {path}/events{query} HTTP/1.1\r\nHost: localhost:{port}\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
        f"Sec-WebSocket-Key: {key}\r\n{auth}\r\n\r\n"
    ).encode())
    incoming = stack.enter_context(sock.makefile("rb"))
    assert incoming.readline().startswith(f"HTTP/1.1 {expected} ".encode())
    for line in incoming:
        if line == b"\r\n":
            break
    return incoming


def read_event(incoming):
    opcode, length = incoming.read(2)
    assert opcode == 0x81 and length < 128
    if length == 126:
        length = int.from_bytes(incoming.read(2))
    elif length == 127:
        length = int.from_bytes(incoming.read(8))
    return json.loads(incoming.read(length))


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def start(stack, binaries, name, env, log=None):
    suffix = ".exe" if os.name == "nt" else ""
    process = subprocess.Popen([str(binaries / (name + suffix))], env=env, stdout=log, stderr=log)
    stack.callback(stop, process)
    return process


def make_tls(directory):
    cert, key = directory / "test.pem", directory / "test.key"
    openssl = os.environ.get("JADRO_TEST_OPENSSL", "openssl")
    ca = directory / "ca.pem"
    ca_key = directory / "ca.key"
    csr = directory / "server.csr"
    extensions = directory / "server.ext"
    extensions.write_text("basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\nkeyUsage=critical,digitalSignature,keyEncipherment\nauthorityKeyIdentifier=keyid,issuer\n")
    commands = [
        ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=Jadro Smoke CA", "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", str(ca_key), "-out", str(ca)],
        ["req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost",
         "-keyout", str(key), "-out", str(csr)],
        ["x509", "-req", "-in", str(csr), "-CA", str(ca), "-CAkey", str(ca_key),
         "-CAcreateserial", "-days", "1", "-extfile", str(extensions), "-out", str(cert)],
    ]
    for command in commands:
        subprocess.run([openssl, *command], check=True, capture_output=True)
    return cert, key, ca


def smoke(directory, binaries, stack):
    http, grpc = local_port(), local_port()
    cert, key, ca = make_tls(directory)
    admin = secrets.token_hex(32)
    (directory / "admin").write_text(admin)
    (directory / "agent").write_text(secrets.token_hex(32))
    drive_root = directory / "drive"
    drive_root.mkdir()
    database = directory / "test.db"
    env = os.environ | {
        "JADRO_DATABASE_URL": f"sqlite://{database.as_posix()}",
        "JADRO_ADMIN_TOKEN_FILE": str(directory / "admin"), "JADRO_TLS_CERT": str(cert),
        "JADRO_TLS_KEY": str(key), "JADRO_HTTP_BIND": f"127.0.0.1:{http}",
        "JADRO_GRPC_BIND": f"127.0.0.1:{grpc}", "JADRO_GRPC_URL": f"https://localhost:{grpc}",
        "JADRO_TLS_CA": str(ca), "JADRO_AGENT_TOKEN_FILE": str(directory / "agent"),
        "JADRO_ENROLL_TOKEN_FILE": str(directory / "enrollment"),
        "JADRO_DRIVE_DEV_ROOT": str(drive_root),
        "JADRO_DRIVE_QUOTA_BYTES": "32768",
        "JADRO_BROWSER_ORIGIN": f"https://localhost:{http}",
        "RUST_LOG": "info", "JADRO_MACHINE_NAME": "smoke-agent", "JADRO_SAMPLE_SECONDS": "5",
    }
    docker_image = os.environ.get("JADRO_TEST_DOCKER_IMAGE")
    if docker_image:
        templates = directory / "docker-templates.json"
        approved = {"image": docker_image, "memory_mb": 64, "milli_cpus": 200, "persistent_data": True}
        definitions = {"test-pause": approved, "test-compose": approved | {"engine": "compose"}}
        if os.environ.get("JADRO_TEST_MINECRAFT_PROFILE") == "1":
            for edition, port in (("java", 25576), ("bedrock", 19142)):
                definitions[f"test-{edition}"] = approved | {
                    "memory_mb": 512,
                    "minecraft": {"edition": edition, "host_port": port, "eula_accepted": True},
                }
        templates.write_text(json.dumps(definitions))
        env["JADRO_DOCKER_TEMPLATES"] = str(templates)
    tls = ssl.create_default_context(cafile=str(ca))
    next_connection = 0.0

    def request(path, token=None, body=None, method=None, status=200, extra=None, with_headers=False, raw=False):
        # urllib opens a TLS connection for every call. Leave room for the other
        # smoke clients under Core's budget of 100 connections per peer per 10 seconds.
        nonlocal next_connection
        delay = next_connection - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        next_connection = time.monotonic() + 0.12
        headers = {"Content-Type": "application/json"} | (extra or {})
        if token:
            headers["Authorization"] = "Bearer " + token
        data = body if isinstance(body, bytes) else (json.dumps(body).encode() if body is not None else None)
        req = urllib.request.Request(f"https://localhost:{http}{path}", data, headers, method=method)
        try:
            result = urllib.request.urlopen(req, context=tls, timeout=3)
        except urllib.error.HTTPError as error:
            result = error
        with result:
            expected = status if isinstance(status, tuple) else (status,)
            assert result.status in expected, (path, result.status, status)
            payload = result.read()
            data = payload if raw else (json.loads(payload) if payload else None)
            if isinstance(status, tuple):
                return result.status
            return (data, result.headers) if with_headers else data

    def launch(name):
        log = stack.enter_context((directory / (name + ".log")).open("ab"))
        return start(stack, binaries, name, env, log)

    core = launch("jadro-core")
    wait(lambda: request("/readyz"))
    request("/v1/machines", status=401)
    request("/v1/backups/status", status=401)
    assert request("/v1/backups/status", admin)["state"] == "never_run"
    proof = request("/v1/enrollment", admin, {}, status=200)["token"]
    (directory / "enrollment").write_text(proof)
    agent = launch("jadro-agent")
    machine = wait(lambda: request("/v1/machines", admin)["items"])[0]
    assert machine["name"] == "smoke-agent"
    path = "/v1/machines/" + machine["id"]
    wait(lambda: request(path + "/telemetry?limit=1", admin)["items"])

    monitor = request(path + "/grants", admin, {"capability": "monitor", "ttl_seconds": 120})
    # The diagnostic grant is reused after restarting both processes later in the smoke test.
    operator = request(path + "/grants", admin, {"capability": "diagnostics", "ttl_seconds": 300})
    request(path + "/jobs", monitor["token"], {"action": "system-summary"}, status=403)
    request("/v1/machines/other/telemetry", operator["token"], status=403)
    request(path + "/jobs", operator["token"], {"action": "other"}, status=400)
    request("/v1/grants/" + monitor["grant_id"], admin, method="DELETE", status=204)
    request(path + "/telemetry", monitor["token"], status=403)
    sample_page = request(path + "/telemetry?order=desc&limit=1", admin)
    sample = sample_page["items"][0]
    assert sample_page["next_before"] == sample["id"]
    at = sample["recorded_at"]
    filtered = request(path + f"/telemetry?since={at}&until={at}", admin)
    assert sample["id"] in [record["id"] for record in filtered["items"]]
    assert "next_after" in filtered
    data = sample["sample"]
    assert data["uptime_seconds"] >= 0 and data["sampled_at"] > 0
    cpus = data["cpu_cores"]
    assert cpus and [cpu["index"] for cpu in cpus] == list(range(len(cpus)))
    assert all(0 <= cpu["utilization_percent"] <= 100 for cpu in cpus)
    assert all(cpu["frequency_mhz"] is None or cpu["frequency_mhz"] > 0 for cpu in cpus)
    samples = connect_events(stack, http, path, admin, tls)
    event = read_event(samples)
    assert event["type"] == "telemetry.sample"
    recorded = event["data"]["recorded_at"]
    history = request(path + f"/telemetry?since={recorded}&until={recorded}", admin)["items"]
    assert any(item["sample"]["sampled_at"] == event["data"]["sampled_at"] for item in history)
    request(path + "/telemetry?order=desc&after=1", admin, status=400)
    request("/v1/audit?since=20&until=10", admin, status=400)
    audit_page = request("/v1/audit?order=desc&limit=1", admin)
    newest = audit_page["items"][0]
    older = request(f'/v1/audit?order=desc&before={audit_page["next_before"]}&limit=1', admin)
    assert older["items"][0]["id"] < newest["id"]

    password = secrets.token_urlsafe(24)
    member = request("/v1/operators", admin, {"username": "smoke-member", "password": password, "role": "member"}, status=201)
    credentials = {"username": member["username"], "password": password}
    request("/v1/session", body=credentials | {"password": secrets.token_urlsafe(24)}, status=401)
    lifetime = 180 * 24 * 60 * 60
    signed_in = request("/v1/session", body=credentials)
    assert signed_in["expires_in_seconds"] == lifetime
    native = signed_in["token"]
    assert request("/v1/machines", native)["items"] == []
    request("/v1/backups/status", native, status=403)
    request("/v1/backups/status", operator["token"], status=403)
    scope = f"/v1/operators/{member['id']}/machines/{machine['id']}"
    request(scope, admin, {"capability": "monitor"}, method="PUT", status=204)
    assert request("/v1/machines", native)["items"][0]["id"] == machine["id"]
    assignments = f"/v1/operators/{member['id']}/machines"
    assert request(assignments, admin)["items"] == [{"machine_id": machine["id"], "capability": "monitor"}]
    request(assignments, native, status=403)
    assert request(path + "/telemetry", native)["items"]
    request(path + "/jobs", native, {"action": "system-summary"}, status=403)
    request("/v1/session", body=credentials | {"browser": True}, status=403)
    origin = f"https://localhost:{http}"
    signed_in, headers = request("/v1/session", body=credentials | {"browser": True},
                                 extra={"Origin": origin}, with_headers=True)
    assert "token" not in signed_in
    assert signed_in["expires_in_seconds"] == lifetime
    assert f"Max-Age={lifetime}" in headers["Set-Cookie"].split("; ")
    cookie = headers["Set-Cookie"].split(";")[0]
    assert all(flag in headers["Set-Cookie"] for flag in ("__Host-", "Secure", "HttpOnly", "SameSite=Strict"))
    request(path + "/telemetry", extra={"Cookie": cookie})
    request("/v1/session", extra={"Cookie": cookie, "Origin": "https://other.example"}, method="DELETE", status=403)

    drive = "/v1/drive"
    drive_user = request("/v1/operators", admin, {"username": "drive-user", "password": password, "role": "member", "account_template": "family"}, status=201)
    drive_token = request("/v1/session", body={"username": drive_user["username"], "password": password})["token"]
    request("/v1/operators", native, status=403)
    operators = request("/v1/operators?limit=1", admin)
    assert len(operators["items"]) == 1 and operators["next_after"]
    next_operators = request("/v1/operators?after=" + operators["next_after"], admin)
    assert operators["items"][0]["username"] != next_operators["items"][0]["username"]
    device_login = credentials | {"device": {"name": "Smoke PC"}}
    request("/v1/session", body=device_login | {"browser": True}, status=400)
    trusted = request("/v1/session", body=device_login)
    assert trusted["expires_in_seconds"] == 28800
    assert trusted["refresh_expires_in_seconds"] == lifetime
    assert [item["id"] for item in request("/v1/devices", native)["items"]] == [trusted["device_id"]]
    request("/v1/devices", operator["token"], status=403)
    assert request("/v1/devices", drive_token)["items"] == []
    assert len(request("/v1/devices", admin)["items"]) == 1
    device_path = "/v1/devices/" + trusted["device_id"]
    request(device_path, drive_token, method="DELETE", status=404)
    refresh_payload = {"refresh_token": trusted["refresh_token"]}
    request("/v1/session/refresh", body=refresh_payload, extra={"Origin": origin}, status=403)
    renewed = request("/v1/session/refresh", body=refresh_payload)
    assert renewed["device_id"] == trusted["device_id"]
    assert renewed["refresh_token"] != trusted["refresh_token"]
    request(path + "/telemetry", trusted["token"], status=403)
    request(path + "/telemetry", renewed["token"])
    # A repeat right after a rotation is a lost reply: the device rotates once more.
    retried = request("/v1/session/refresh", body=refresh_payload)
    assert retried["device_id"] == trusted["device_id"]
    assert retried["refresh_token"] not in (trusted["refresh_token"], renewed["refresh_token"])
    request(path + "/telemetry", renewed["token"], status=403)
    request(path + "/telemetry", retried["token"])
    # Once the retry window has passed, any spent token means the device was copied.
    with contextlib.closing(sqlite3.connect(database)) as connection:
        connection.execute("UPDATE identity_spent_refresh SET spent_at=spent_at-61")
        connection.commit()
    request("/v1/session/refresh", body=refresh_payload, status=401)
    request(path + "/telemetry", retried["token"], status=403)
    request("/v1/session/refresh", body={"refresh_token": retried["refresh_token"]}, status=401)
    assert request("/v1/devices", native)["items"] == []
    assert any(item["action"] == "device.refresh_reused" and item["target"] == trusted["device_id"]
               for item in request("/v1/audit?order=desc&limit=10", admin)["items"])

    revoked = request("/v1/session", body=device_login)
    request("/v1/devices/" + revoked["device_id"], native, method="DELETE", status=204)
    request("/v1/session/refresh", body={"refresh_token": revoked["refresh_token"]}, status=401)
    disabled_device = request("/v1/session", body=device_login)
    invites = "/v1/device-invitations"
    request(invites, admin, {"name":"Test phone"}, status=403)
    invite = request(invites, native, {"name":"Test phone"}, status=201)
    redeem = invites + "/redeem"
    payload = {"invitation_token": invite["invitation_token"]}
    request(invites + "/" + invite["id"], drive_token, method="DELETE", status=404)
    request(redeem, body=payload, extra={"Origin": origin}, status=403)
    paired = request(redeem, body=payload)
    assert paired["operator_id"] == member["id"] and paired["role"] == "member"
    request(redeem, body=payload, status=401)
    request("/v1/session", paired["token"], method="DELETE", status=204)
    concurrent = request(invites, native, {"name":"Concurrent phone"}, status=201)
    concurrent_payload = {"invitation_token": concurrent["invitation_token"]}
    with ThreadPoolExecutor(max_workers=2) as tasks:
        attempts = [tasks.submit(request, redeem, body=concurrent_payload, status=(200, 401)) for _ in range(2)]
        assert sorted(attempt.result() for attempt in attempts) == [200, 401]
    pending = request(invites, native, {"name":"Pending phone"}, status=201)
    request(invites + "/" + pending["id"], native, method="DELETE", status=204)
    request(redeem, body={"invitation_token": pending["invitation_token"]}, status=401)
    expired = request(invites, native, {"name":"Expired phone"}, status=201)
    with contextlib.closing(sqlite3.connect(database)) as connection:
        connection.execute("UPDATE identity_device_invitations SET expires_at=0 WHERE id=?", (expired["id"],))
        connection.commit()
    request(redeem, body={"invitation_token": expired["invitation_token"]}, status=401)
    password_invite = request(invites, native, {"name":"Password reset fixture"}, status=201)


    request(drive + "/entries", token=admin, status=403)
    request(drive + "/directories", drive_token, {"path": "docs"}, status=201)
    request(drive + "/directories", drive_token, {"path": "../outside"}, status=400)
    transfer_events = connect_events(stack, http, drive, drive_token, tls)
    request(drive + "/uploads", drive_token, {"path":"oversized.bin","size":32769}, status=507)
    upload = request(drive + "/uploads", drive_token, {"path": "docs/report.txt", "size": 12}, status=201)
    request(drive + "/uploads", token=admin, status=403)
    staged = request(drive + "/uploads", drive_token)["items"]
    assert [(item["id"], item["path"], item["size"], item["offset"]) for item in staged] == [
        (upload["id"], "docs/report.txt", 12, 0)
    ]
    upload_path = drive + "/uploads/" + upload["id"]
    request(upload_path, native, status=404)
    request(upload_path + "/complete", drive_token, {}, status=409)

    def first_chunk():
        return request(upload_path + "/bytes", drive_token, b"hello ", method="PATCH",
                       extra={"Upload-Offset": "0", "Content-Type": "application/octet-stream"}, status=(204,409))

    with ThreadPoolExecutor(max_workers=2) as tasks:
        assert sorted(tasks.map(lambda _: first_chunk(), range(2))) == [204,409]
    assert request(upload_path, drive_token)["offset"] == 6
    progress = read_event(transfer_events)
    assert progress == {"type": "drive.upload_progress",
                        "data": {"id": upload["id"], "offset": 6, "size": 12}}
    stop(agent)
    browser_events = connect_events(stack, http, path, None, tls, cookie=cookie)
    incoming = connect_events(stack, http, path, operator["token"], tls)
    queued = request(path + "/jobs", operator["token"], {"action": "system-summary"}, status=202)
    event = read_event(incoming)
    assert event == {"type": "job.updated", "machine_id": machine["id"], "data": queued}
    assert read_event(browser_events) == event
    request("/v1/session", extra={"Cookie": cookie, "Origin": origin}, method="DELETE", status=204)
    request(path + "/telemetry", extra={"Cookie": cookie}, status=403)
    request(scope, admin, method="DELETE", status=204)
    request(path + "/telemetry", native, status=403)
    password_url = "/v1/operators/me/password"
    next_password = secrets.token_urlsafe(24)
    password_change = {"current_password": password, "new_password": next_password}
    request(password_url, admin, password_change, method="PUT", status=403)
    request(password_url, native, password_change | {"current_password": secrets.token_urlsafe(24)}, method="PUT", status=401)
    request(password_url, native, password_change, method="PUT", status=204)
    request("/v1/devices", native, status=403)
    request(redeem, body={"invitation_token": password_invite["invitation_token"]}, status=401)
    request("/v1/session", body=credentials, status=401)
    request("/v1/session/refresh", body={"refresh_token": disabled_device["refresh_token"]}, status=401)
    disabled_device = request("/v1/session", body=device_login | {"password": next_password})
    request(f"/v1/operators/{member['id']}", admin, method="DELETE", status=204)
    request("/v1/session", body=credentials | {"password": next_password}, status=401)
    request("/v1/session/refresh", body={"refresh_token": disabled_device["refresh_token"]}, status=401)
    job_path = path + "/jobs/" + queued["id"]
    stop(core)
    core = launch("jadro-core")
    wait(lambda: request("/readyz"))
    assert request(job_path, operator["token"])["state"] == "queued"
    # Check the family policy after Core restarts, within the normal connection budget.
    assert drive_user["account_template"] == "family"
    family_access = request("/v1/identity/capabilities", drive_token)
    assert family_access == {"operator_id": drive_user["id"], "account_template": "family",
                             "permissions": {"drive": True, "media": False, "infrastructure": False, "administration": False}}
    family_scope = f"/v1/operators/{drive_user['id']}/machines/{machine['id']}"
    request(family_scope, admin, {"capability": "diagnostics"}, method="PUT", status=404)
    with contextlib.closing(sqlite3.connect(database)) as connection:
        connection.execute("INSERT INTO operator_machines(operator_id,machine_id,capability) VALUES(?,?,'diagnostics')",
                           (drive_user["id"], machine["id"]))
        connection.commit()
    assert request("/v1/machines", drive_token)["items"] == []
    for protected in (path + "/telemetry", path + "/notifications", path + "/workloads",
                      path + "/capabilities", "/v1/audit", "/v1/backups/status"):
        request(protected, drive_token, status=403)
    request(path + "/jobs", drive_token, {"action": "system-summary"}, status=403)
    assert request("/v1/identity/capabilities", admin)["account_template"] == "owner"

    assert request(upload_path, drive_token)["offset"] == 6
    request(upload_path + "/bytes", drive_token, b"world!", method="PATCH", status=204,
            extra={"Upload-Offset": "6", "Content-Type": "application/octet-stream"})
    workspace = drive_root / "users" / drive_user["id"] / "files"
    connect_events(stack, http, drive, drive_token, tls, expected=400, query="?watch=../outside")
    external = connect_events(stack, http, drive, drive_token, tls, query="?watch=docs")
    external_file = workspace / "docs" / "outside-client.txt"
    external_file.write_bytes(b"external")
    assert read_event(external) == {"type":"drive.directory_changed","data":{}}
    external_file.unlink()
    collision = workspace / "docs" / "report.txt"
    collision.write_text("external writer")
    request(upload_path + "/complete", drive_token, {}, status=409)
    assert collision.read_text() == "external writer"
    collision.unlink()
    checksum = hashlib.sha256(b"hello world!").hexdigest()
    request(upload_path + "/complete", drive_token, {}, status=409, extra={"Jadro-File-SHA256": "0"*64})
    assert request(upload_path, drive_token)["offset"] == 12
    _, completed = request(upload_path + "/complete", drive_token, {}, status=201,
                           extra={"Jadro-File-SHA256": checksum}, with_headers=True)
    assert completed["Jadro-File-SHA256"] == checksum
    data = request(drive + "/files?path=docs/report.txt", drive_token, raw=True)
    assert data == b"hello world!"
    archive_url = drive + "/archive?path=docs"
    request(archive_url, status=401)
    request(drive + "/archive?path=../outside", drive_token, status=400)
    request(drive + "/archive?path=missing-folder", drive_token, status=404)
    request(drive + "/directories", drive_token, {"path":"docs/empty"}, status=201)
    archive, archive_headers = request(archive_url, drive_token, raw=True, with_headers=True)
    assert archive_headers["Content-Type"] == "application/x-tar"
    assert archive_headers["Content-Disposition"] == 'attachment; filename="folder.tar"'
    assert archive_headers["Cache-Control"] == "no-store"
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:") as decoded:
        assert decoded.getnames() == ["empty","report.txt"]
        assert decoded.getmember("empty").isdir()
        assert decoded.extractfile("report.txt").read() == b"hello world!"
    large_fixture = directory / "drive" / "users" / drive_user["id"] / "files" / "docs" / "oversized.fixture"
    with large_fixture.open("wb") as large:
        large.truncate(32 * 1024 * 1024 + 1)
    try:
        # Archives stream, so a folder past the former 32 MiB limit downloads whole.
        streamed = request(archive_url, drive_token, raw=True)
        with tarfile.open(fileobj=io.BytesIO(streamed), mode="r:") as decoded:
            assert decoded.getmember("oversized.fixture").size == 32 * 1024 * 1024 + 1
    finally:
        large_fixture.unlink()

    data, range_headers = request(drive + "/files?path=docs/report.txt&sha256=true", drive_token,
                                  extra={"Range": "bytes=6-10"}, status=206, raw=True, with_headers=True)
    assert data == b"world" and range_headers["Content-Range"] == "bytes 6-10/12"
    assert range_headers["Jadro-File-SHA256"] == checksum
    assert request(drive + "/preview?path=docs/report.txt", drive_token)["text"] == "hello world!"
    request(drive + "/thumbnail?path=docs/report.txt", drive_token, status=415)
    def png_chunk(kind, contents):
        return struct.pack(">I", len(contents)) + kind + contents + struct.pack(">I", zlib.crc32(kind + contents))
    signature = bytes.fromhex("89504e470d0a1a0a")
    image_fixture = workspace / "thumbnail-fixture.png"
    capture_exif = b"II" + struct.pack("<HI", 42, 8)
    capture_exif += struct.pack("<HHHII", 1, 0x8769, 4, 1, 26) + struct.pack("<I", 0)
    capture_exif += struct.pack("<H", 2)
    capture_exif += struct.pack("<HHII", 0x9003, 2, 20, 56)
    capture_exif += struct.pack("<HHII", 0x9011, 2, 7, 76)
    capture_exif += struct.pack("<I", 0) + b"2024:01:02 03:04:05\0+02:00\0"
    image_fixture.write_bytes(signature + png_chunk(b"IHDR", struct.pack(">IIBBBBB", 512, 2, 8, 2, 0, 0, 0)) +
        png_chunk(b"eXIf", capture_exif) +
        png_chunk(b"IDAT", zlib.compress((b"\0" + b"\x40\x50\x60" * 512) * 2)) + png_chunk(b"IEND", b""))
    scaled, png_headers = request(drive + "/thumbnail?path=thumbnail-fixture.png", drive_token, raw=True, with_headers=True)
    assert scaled.startswith(signature) and struct.unpack(">II", scaled[16:24]) == (256, 1)
    assert png_headers["Content-Type"] == "image/png" and png_headers["Cache-Control"] == "no-store"
    indexed_image_bytes = image_fixture.read_bytes()
    image_fixture.unlink()
    assert request(drive + "/entries?path=docs&contains=report", drive_token)["items"][0]["name"] == "report.txt"
    request(drive + "/copy", drive_token, {"source":"docs/report.txt","destination":"copy.txt"}, status=201)
    assert request(drive + "/usage", drive_token)["files_bytes"] == 24
    larger = request(drive + "/uploads", drive_token, {"path": "pending.bin", "size": 16384}, status=201)
    larger_path = drive + "/uploads/" + larger["id"]
    request(larger_path + "/bytes", drive_token, b"x" * 16384, method="PATCH", status=204,
            extra={"Upload-Offset": "0", "Content-Type": "application/octet-stream"})
    request(larger_path, drive_token, method="DELETE", status=204)
    if sys.platform.startswith("linux"):
        files = drive_root / "users" / drive_user["id"] / "files"
        outside = directory / "outside.txt"
        outside.write_text("outside fixture")
        (files / "outside-link").symlink_to(outside)
        request(drive + "/files?path=outside-link", drive_token, status=403)
        (files / "outside-dir").symlink_to(directory, target_is_directory=True)
        request(drive + "/files?path=outside-dir/outside.txt", drive_token, status=(400,403))
        request(drive + "/move", drive_token, {"source":"copy.txt","destination":"moved.txt"}, status=204)
        trashed = request(drive + "/trash", drive_token, {"path":"moved.txt"}, status=201)
        listed = request(drive + "/trash", drive_token)["items"]
        assert len(listed) == 1 and all(listed[0][key] == value for key, value in trashed.items())
        assert isinstance(listed[0]["size_bytes"], int)
        request(drive + "/trash/" + trashed["id"] + "/restore", drive_token, {}, status=204)
        assert request(drive + "/files?path=moved.txt", drive_token, raw=True) == b"hello world!"
    (directory / "enrollment").unlink()
    agent = launch("jadro-agent")

    def completed():
        job = request(job_path, operator["token"])
        return job if job["state"] == "succeeded" else None

    assert json.loads(wait(completed)["output"])["logical_cores"] > 0
    operations = {row["action"] for row in request("/v1/audit", admin)["items"]}
    assert {"machine.enrolled", "grant.revoked", "job.queued", "job.leased", "job.succeeded"} <= operations
    with contextlib.closing(sqlite3.connect(database)) as db:
        assert db.execute("PRAGMA journal_mode").fetchone() == ("wal",)
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
    request(path + "/credential", admin, method="DELETE", status=204)
    wait(lambda: agent.poll() is not None)
    rotation = request(path + "/credential", admin, {}, method="POST")
    (directory / "agent").write_text(rotation["token"])
    latest = request(path + "/telemetry", admin)["next_after"]
    agent = launch("jadro-agent")
    wait(lambda: request(path + f"/telemetry?after={latest}", admin)["items"])
    muted_credentials = {"username":"muted-member","password":password}
    muted_member = request("/v1/operators", admin, muted_credentials | {"role":"member"}, status=201)
    muted = request("/v1/session", body=muted_credentials)["token"]
    request(f"/v1/operators/{muted_member['id']}/machines/{machine['id']}", admin,
            {"capability":"monitor"}, method="PUT", status=204)
    preferences = "/v1/identity/notification-preferences"
    assert request(preferences, muted) == {"infrastructure_enabled":True}
    request(preferences, operator["token"], status=403)
    muted_events = connect_events(stack, http, path, muted, tls)
    request(preferences, muted, {"infrastructure_enabled":False}, method="PUT", status=204)
    assert request(preferences, muted) == {"infrastructure_enabled":False}
    with contextlib.closing(sqlite3.connect(database)) as db:
        db.execute("UPDATE machines SET last_seen=unixepoch()-720 WHERE id=?", (machine["id"],))
        db.commit()
    stop(agent)
    def offline():
        records = request(path + "/notifications", admin)["items"]
        return any(record["kind"] == "machine.offline" for record in records)

    wait(offline)
    agent = launch("jadro-agent")
    wait(lambda: any(record["kind"] == "machine.online" for record in request(path + "/notifications", admin)["items"]))
    latest = request(path + "/notifications?order=desc&limit=1", admin)
    event = latest["items"][0]
    assert latest["next_before"] == event["id"]
    assert event["kind"] == "machine.online"
    assert request(path + "/notifications", muted)["items"] == []
    request(path + "/notifications", drive_token, status=403)
    marker_job = request(path + "/jobs", admin, {"action":"system-summary"}, status=202)
    for _ in range(35):
        frame = read_event(muted_events)
        assert frame["type"] != "notification.created"
        if frame["type"] == "job.updated" and frame["data"]["id"] == marker_job["id"]:
            break
    else:
        raise AssertionError("Muted event stream did not deliver the marker job")
    request(preferences, muted, {"infrastructure_enabled":True}, method="PUT", status=204)
    assert request(path + "/notifications", muted)["items"]
    groups = "/v1/groups"
    request(groups, drive_token, status=403)
    group = request(groups, admin, {"name":"Household","members":[drive_user["id"]]}, status=201)
    group_url = groups + "/" + group["id"]
    account = request("/v1/account", drive_token)
    assert account == {"id":drive_user["id"],"username":"drive-user","display_name":"drive-user",
                       "account_type":"family","capabilities":["devices.self","media.request","drive.personal","drive.shared","photos.favorites","photos.albums","photos.heic","photos.changes","drive.archive","drive.sharedEvents","drive.directoryWatch"] + (["drive.sharedPurge"] if sys.platform.startswith("linux") else []),
                       "groups":[group["id"]]}
    request("/v1/account", operator["token"], status=403)
    assert request("/v1/account", admin)["account_type"] == "owner"
    shared = "/v1/drive/shared"
    workspace_spec = {"name":"Managed fixture","owner":drive_user["id"],"volume":"primary","quota_bytes":32,
                      "membership":[{"kind":"user","principal":muted_member["id"],"access":"read"}]}
    request(shared, drive_token, workspace_spec, status=403)
    managed = request(shared, admin, workspace_spec, status=201)
    managed_id = managed["workspace"]["id"]
    managed_url = shared + "/" + managed_id
    shares = "/v1/shares"
    spec = {"workspace":managed_id, "name":"Family_Photos", "read_only":True}
    assert "shares.definitions" in request("/v1/account", admin)["capabilities"]
    request(shares, status=401)
    request(shares, drive_token, status=403)
    request(shares, muted, spec, status=403)
    request(shares, admin, spec | {"name":"../unsafe"}, status=400)
    request(shares, admin, spec | {"path":"/"}, status=422, raw=True)
    request(shares, admin, spec | {"password":"invalid"}, status=422, raw=True)
    definition = request(shares, admin, spec, status=201)
    share_url = shares + "/" + definition["id"]
    assert definition["state"] == "disabled" and definition["quota_bytes"] == 32
    assert request(share_url, admin) == definition
    preview_url = share_url + "/access-preview"
    request(preview_url, status=401)
    request(preview_url, muted, status=403)
    def access_preview():
        result = request(preview_url, admin)
        return {entry["operator"]: entry["requested_access"] for entry in result["principals"]}
    assert access_preview() == {drive_user["id"]: "read", muted_member["id"]: "read"}
    inventory = request(shares, admin)
    assert inventory["shares"] == [definition] and not inventory["capabilities"]["apply"]
    request(shares, admin, spec, status=409)
    request(share_url, drive_token, {"revision":1,"name":"bad"}, method="PATCH", status=403)
    changed = request(share_url, admin, {"revision":1,"read_only":False}, method="PATCH")
    assert access_preview() == {drive_user["id"]: "write", muted_member["id"]: "read"}
    assert changed["revision"] == 2 and not changed["read_only"] and changed["state"] == "disabled"
    request(share_url, admin, {"revision":1,"name":"stale"}, method="PATCH", status=409)
    request(share_url+"?revision=1", admin, method="DELETE", status=409)
    request(share_url+"?revision=2", muted, method="DELETE", status=403)
    assert request(managed_url, admin) == managed
    assert request(shared+"/admin", admin)["items"] == [managed["workspace"]]
    assert request(shared, drive_token)["items"][0]["owned"] is True
    assert request(shared, muted)["items"][0]["access"] == "read"
    request(managed_url+"/directories", muted, {"path":"denied"}, status=403)
    shared_events = connect_events(stack, http, managed_url, muted, tls)
    connect_events(stack, http, managed_url, admin, tls, expected=403)
    request(managed_url+"/directories", drive_token, {"path":"event-fixture"}, status=201)
    assert read_event(shared_events) == {"type":"drive.shared_changed","data":{"workspace":managed_id}}

    watched = connect_events(stack, http, managed_url, muted, tls, query="?watch=event-fixture")
    external_file = drive_root/"users"/("shared-"+managed_id)/"files"/"event-fixture"/"external.txt"
    external_file.write_bytes(b"external")
    assert read_event(watched) == {"type":"drive.shared_changed","data":{"workspace":managed_id}}
    external_file.unlink()
    renamed = request(managed_url, admin, {"revision":1,"name":" Renamed workspace ","membership":[]}, method="PATCH")
    assert renamed["workspace"]["name"] == "Renamed workspace" and renamed["workspace"]["revision"] == 2
    request(managed_url+"/entries", muted, status=404)
    assert shared_events.read(1) == b""
    request(managed_url, admin, {"revision":2,"membership":[
        {"kind":"group","principal":group["id"],"access":"write"}]}, method="PATCH")
    request(group_url, admin, {"members":[drive_user["id"],muted_member["id"]]}, method="PATCH")
    assert access_preview() == {drive_user["id"]: "write", muted_member["id"]: "write"}
    request(managed_url+"/directories", muted, {"path":"preserved"}, status=201)
    request(group_url, admin, {"members":[drive_user["id"]]}, method="PATCH")
    request(managed_url+"/entries", muted, status=404)
    assert access_preview() == {drive_user["id"]: "write"}
    request(managed_url+"?revision=2", admin, status=409, method="DELETE")
    request(managed_url+"?revision=3", admin, status=204, method="DELETE")
    assert request(share_url, admin)["state"] == "archived"
    assert request(preview_url, admin) == {"revision":2,"state":"archived","principals":[]}
    request(share_url, admin, {"revision":2,"name":"revive"}, method="PATCH", status=409)
    request(share_url+"?revision=2", admin, method="DELETE", status=204)
    request(share_url, admin, status=404)
    request(shares, admin, spec, status=409)
    assert {"drive.share.created","drive.share.updated","drive.share.deleted"} <= {
        row["action"] for row in request("/v1/audit?order=desc&limit=50", admin)["items"]}
    assert (drive_root/"users"/("shared-"+managed_id)/"files"/"preserved").is_dir()
    assert request(managed_url, admin)["workspace"]["archived_at"] is not None
    assert request(shared, drive_token)["items"] == []


    assert request(groups, admin)["items"] == [group]
    request(groups, admin, {"name":"household"}, status=409)
    request(group_url, drive_token, {"members":[]}, method="PATCH", status=403)
    request(group_url, admin, {"members":[member["id"]],"name":"Must roll back"}, method="PATCH", status=400)
    assert request(groups, admin)["items"] == [group]
    assert request(group_url, admin, {"members":[],"name":"Renamed"}, method="PATCH") == {
        "id":group["id"],"members":[],"name":"Renamed"}
    assert request("/v1/account", drive_token)["groups"] == []
    request(group_url, admin, method="DELETE", status=204)
    assert request(groups, admin)["items"] == []
    photos = "/v1/photos/folders"
    request(photos, status=401)
    request(photos, admin, status=403)
    assert request(photos, drive_token) == {"revision":0,"folders":[]}
    photo_volume = request("/v1/drive/volumes", drive_token)["items"][0]["id"]
    selection = {"revision":0,"folders":[{"volume":photo_volume,"path":""}]}
    expected_photos = selection | {"revision":1}
    image_fixture.write_bytes(indexed_image_bytes)
    heic_fixture = workspace / "thumbnail-fixture.heic"
    heic_fixture.write_bytes(Path(__file__).with_name("fixtures").joinpath(heic_fixture.name).read_bytes())
    assert request(photos, drive_token, selection, method="PUT") == expected_photos
    request(photos, drive_token, selection, method="PUT", status=409)
    request(photos, drive_token, {"revision":1,"folders":[{"volume":photo_volume,"path":"../other"}]}, method="PUT", status=400)
    assert request(photos, drive_token) == expected_photos
    assert request(photos, muted) == {"revision":0,"folders":[]}
    changes = "/v1/photos/changes"
    request(changes, status=401)
    request(changes, admin, status=403)
    request(changes + "?after=-1", drive_token, status=400)
    request(changes + "?limit=0", drive_token, status=400)
    assert request(changes + "?after=0", drive_token)["reset_required"]
    baseline = request(changes, drive_token)
    assert baseline["reset_required"] and not baseline["has_more"] and baseline["changes"] == []
    assert request(changes + "?after=0", muted) == {
        "next_cursor":0,"reset_required":False,"has_more":False,"changes":[]
    }
    catalogue = "/v1/photos/items"
    request(catalogue, status=401)
    request(catalogue, admin, status=403)
    request(catalogue + "?before_modified=0", drive_token, status=400)
    def indexed_image():
        page = request(catalogue, drive_token)
        return next((item for item in page["items"] if item["path"] == "thumbnail-fixture.png"), None)
    heic_url = drive + "/thumbnail?path=" + heic_fixture.name
    request(heic_url, status=401)
    heic_png = request(heic_url, drive_token, raw=True)
    assert heic_png.startswith(b"\x89PNG\r\n\x1a\n")
    assert struct.unpack(">II", heic_png[16:24]) == (256,144)
    def indexed_heic():
        return next((entry for entry in request(catalogue, drive_token)["items"] if entry["path"] == heic_fixture.name), None)
    indexed_heic_photo = wait(indexed_heic)
    assert (indexed_heic_photo["width"], indexed_heic_photo["height"]) == (640,360)
    assert indexed_heic_photo["size"] == heic_fixture.stat().st_size
    assert indexed_heic_photo["taken"] is None and not indexed_heic_photo["favorite"]
    heic_fixture.unlink()
    assert indexed_heic() is None

    picture = wait(indexed_image)
    assert picture["width"] == 512 and picture["height"] == 2
    assert picture["taken"] == 1704157445 and picture["capture"]["taken_local"] == "2024-01-02T03:04:05"
    assert request(catalogue + "?order=captured", drive_token)["items"] == [picture]
    assert request(catalogue + "?order=captured&before_time=1704157445&before_id=" + picture["id"], drive_token)["items"] == []
    request(catalogue + "?order=captured&before_modified=1704157445&before_id=" + picture["id"], drive_token, status=400)
    assert picture["size"] == image_fixture.stat().st_size and picture["volume"] == photo_volume
    assert request(catalogue, muted)["items"] == []
    favorite = "/v1/photos/favorites/" + picture["id"]
    request(favorite, method="PUT", status=401)
    request(favorite, muted, method="PUT", status=404)
    baseline = request(changes, drive_token)["next_cursor"]
    assert picture["favorite"] is False
    assert request(catalogue + "?favorites=true", drive_token)["items"] == []
    request(favorite, drive_token, method="PUT", status=204)
    request(favorite, drive_token, method="PUT", status=204)
    assert request(catalogue + "?favorites=true", drive_token)["items"] == [picture | {"favorite": True}]
    request(favorite, muted, method="DELETE", status=204)
    assert indexed_image()["favorite"] is True
    request(favorite, drive_token, method="DELETE", status=204)
    assert indexed_image()["favorite"] is False
    page = request(f"{changes}?after={baseline}&limit=1", drive_token)
    assert page["has_more"] and not page["reset_required"]
    assert page["next_cursor"] == baseline + 1
    events = list(page["changes"])
    while page["has_more"]:
        previous = page["next_cursor"]
        page = request(f"{changes}?after={previous}", drive_token)
        assert page["next_cursor"] > previous and not page["reset_required"]
        events.extend(page["changes"])
    # The scanner may also observe the earlier HEIC deletion during the test.
    matching = [event for event in events if event["id"] == picture["id"]]
    assert matching == [{"kind":"photo","id":picture["id"],"photo":picture}] * 2
    request(favorite, drive_token, method="PUT", status=204)
    albums = "/v1/photos/albums"
    request(albums, status=401)
    assert request(albums, drive_token) == {"items": []}
    request(albums, drive_token, {"name":" "}, status=400)
    album_before = request(changes, drive_token)["next_cursor"]
    album = request(albums, drive_token, {"name":"Trip"}, status=201)
    assert {"kind":"album","id":album["id"]} in request(f"{changes}?after={album_before}", drive_token)["changes"]
    album_url = albums + "/" + album["id"]
    member_url = album_url + "/items/" + picture["id"]
    album_items = catalogue + "?album_id=" + album["id"]
    assert request(albums, muted) == {"items": []}
    request(album_items, muted, status=404)
    request(album_url, muted, {"name":"Unowned"}, method="PATCH", status=404)
    request(member_url, muted, method="PUT", status=404)
    request(member_url, muted, method="DELETE", status=404)
    request(album_url, muted, method="DELETE", status=404)
    assert request(album_items, drive_token)["items"] == []
    request(member_url, drive_token, method="PUT", status=204)
    request(member_url, drive_token, method="PUT", status=204)
    assert request(album_items, drive_token)["items"] == [picture | {"favorite": True}]
    renamed_album = request(album_url, drive_token, {"name":" Vacation "}, method="PATCH")
    assert renamed_album == album | {"name":"Vacation"}
    assert request(albums, drive_token) == {"items":[renamed_album]}
    request(member_url, drive_token, method="DELETE", status=204)
    request(member_url, drive_token, method="DELETE", status=204)
    assert request(album_items, drive_token)["items"] == []
    assert indexed_image()["favorite"] is True
    request(member_url, drive_token, method="PUT", status=204)
    request(album_url, drive_token, method="DELETE", status=204)
    request(album_items, drive_token, status=404)
    assert indexed_image()["favorite"] is True
    assert image_fixture.is_file()
    image_fixture.unlink()
    assert request(catalogue + "?favorites=true", drive_token)["items"] == []
    request(favorite, drive_token, method="PUT", status=404)
    assert "thumbnail-fixture.png" not in [item["path"] for item in request(catalogue, drive_token)["items"]]

    permission = f"/v1/operators/{drive_user['id']}/permissions/drive"
    request(permission, drive_token, {"enabled":False}, method="PUT", status=403)
    assert request(permission, admin) == {"enabled":True}
    request(permission, admin, {"enabled":False}, method="PUT", status=204)
    request("/v1/drive/entries", drive_token, status=403)
    request("/v1/drive/shared", drive_token, status=403)
    request(photos, drive_token, status=403)
    request(catalogue, drive_token, status=403)
    request(favorite, drive_token, method="DELETE", status=403)
    request(albums, drive_token, status=403)
    request(changes, drive_token, status=403)
    capabilities = request("/v1/account", drive_token)["capabilities"]
    assert "drive.personal" not in capabilities and "photos.favorites" not in capabilities
    request(permission, admin, {"enabled":True}, method="PUT", status=204)
    assert request("/v1/drive/entries", drive_token)["items"]
    assert request(photos, drive_token) == expected_photos
    inventory_url = path + "/workloads/inventory"
    request(inventory_url, operator["token"], status=403)
    if not docker_image:
        assert request(inventory_url, admin) == {"status":"unsupported","observed_at":None,"items":[]}
    if docker_image:
        workloads = path + "/workloads"
        def advertised():
            return request(workloads, admin)["templates"] == sorted(definitions)

        wait(advertised)
        def inventory_contains(template, state):
            response = request(inventory_url, admin)
            return (response["status"] == "ready" and response["observed_at"] is not None
                    and any(row["template"] == template and row["state"] == state
                            for row in response["items"]))
        wait(lambda: inventory_contains("test-pause", "absent"))
        request(workloads, operator["token"], status=403)
        request(workloads + "/missing/jobs", admin, {"operation": "create"}, status=404)
        def docker_job(operation, template="test-pause"):
            response = request(workloads + f"/{template}/jobs", admin, {"operation": operation}, status=202)
            job_url = path + "/workload-jobs/" + response["id"]
            request(job_url, operator["token"], status=403)
            def finished():
                job = request(job_url, admin)
                return job if job["state"] in ("succeeded", "failed") else None

            result = wait(finished)
            assert result["state"] == "succeeded", (operation, result["output"])
            return result["output"]

        docker_job("create")
        docker_job("start")
        assert json.loads(docker_job("inspect"))["Running"]
        assert {"pause", "resume"} <= set(request(workloads, admin)["operations"])
        for _ in range(2):
            assert json.loads(docker_job("pause")) == {"paused": True}
        assert json.loads(docker_job("inspect"))["Paused"]
        wait(lambda: inventory_contains("test-pause", "paused"))
        for _ in range(2):
            assert json.loads(docker_job("resume")) == {"paused": False}
        assert not json.loads(docker_job("inspect"))["Paused"]
        wait(lambda: inventory_contains("test-pause", "running"))
        docker_job("stats")
        docker_job("logs")
        docker_job("restart")
        docker_job("stop")
        assert not json.loads(docker_job("inspect"))["Running"]
        docker_job("remove")
        host = "unix://" + os.environ["JADRO_DOCKER_SOCKET"]
        volume = subprocess.check_output(["/usr/bin/docker", "--host", host, "volume", "inspect",
                                          "jadro-test-pause-data"])
        assert json.loads(volume)[0]["Labels"]["org.jadro.template"] == "test-pause"
        print("Rootless Docker create, start, inspect, stats, logs, restart, stop and remove passed")
        if os.environ.get("JADRO_TEST_MINECRAFT_PROFILE") == "1":
            for edition, inner, outside in (("java", "25565/tcp", "25576"), ("bedrock", "19132/udp", "19142")):
                template = f"test-{edition}"
                name = f"jadro-{template}"
                docker_job("create", template)
                docker_job("start", template)
                assert json.loads(docker_job("inspect", template))["Running"]
                wait(lambda: inventory_contains(template, "running"))
                row = next(row for row in request(inventory_url, admin)["items"]
                           if row["template"] == template)
                assert row["game"] == {
                    "edition": edition, "host_port": int(outside),
                    "transport": inner.split("/")[1], "bind": "loopback",
                }
                config = subprocess.check_output(
                    ["docker", "--host", "unix://" + os.environ["JADRO_DOCKER_SOCKET"],
                     "inspect", name], text=True, timeout=10)
                container = json.loads(config)[0]
                assert container["HostConfig"]["PortBindings"] == {
                    inner: [{"HostIp": "127.0.0.1", "HostPort": outside}]}
                assert container["Config"]["User"] == "65532:65532"
                assert container["HostConfig"]["ReadonlyRootfs"]
                assert sorted(container["NetworkSettings"]["Networks"]) == [name + "-network"]
                assert any(mount["Name"] == name + "-data" and mount["Destination"] == "/data"
                           for mount in container["Mounts"])
                docker_job("stop", template)
                docker_job("remove", template)
                subprocess.run(["docker", "--host", "unix://" + os.environ["JADRO_DOCKER_SOCKET"],
                                "volume", "inspect", name + "-data"],
                               check=True, stdout=subprocess.DEVNULL, timeout=10)
            print("Minecraft template wiring passed using a synthetic container image")
        docker_job("create", "test-compose")
        definition = json.loads(subprocess.check_output(
            ["/usr/bin/docker", "--host", host, "container", "inspect", "jadro-test-compose"]))[0]
        limits = definition["HostConfig"]
        assert definition["Config"]["Labels"]["com.docker.compose.project"] == "jadro-test-compose"
        assert limits["NetworkMode"] == "none" and limits["ReadonlyRootfs"]
        assert limits["Memory"] == limits["MemorySwap"] == 64 * 1024 * 1024
        assert limits["NanoCpus"] == 200_000_000 and limits["PidsLimit"] == 128
        assert [(entry["Name"], entry["Destination"]) for entry in definition["Mounts"] if entry["Type"] == "volume"] == [
            ("jadro-test-compose-data", "/data")]
        docker_job("start", "test-compose")
        assert json.loads(docker_job("inspect", "test-compose"))["Running"]
        assert json.loads(docker_job("pause", "test-compose"))["paused"]
        assert not json.loads(docker_job("resume", "test-compose"))["paused"]
        docker_job("stop", "test-compose")
        docker_job("remove", "test-compose")
        docker_job("create", "test-compose")
        docker_job("remove", "test-compose")
        volume = json.loads(subprocess.check_output(
            ["/usr/bin/docker", "--host", host, "volume", "inspect", "jadro-test-compose-data"]))[0]
        assert volume["Labels"]["org.jadro.template"] == "test-compose"
        print("Rootless Compose template lifecycle, isolation, limits and persistent volume passed")
    print("Enrollment, bearer and browser sessions, WebSocket delivery, scoped jobs, restart persistence, credential rotation, connectivity notifications, Drive transfers and SQLite passed")
    if os.name == "nt":
        ids = f"@({core.pid},{agent.pid})"
        sample = f"Get-Process -Id {ids}"
        subprocess.run(["powershell", "-NoProfile", "-Command",
                        f"$a={sample}; Start-Sleep 15; $b={sample}; "
                        "$cpu=(($b | Measure-Object CPU -Sum).Sum - ($a | Measure-Object CPU -Sum).Sum); "
                        '$rss=[math]::Round(($b | Measure-Object WorkingSet64 -Sum).Sum / 1MB,2); '
                        'Write-Output "Windows combined working set: $rss MiB, CPU-seconds over 15s: $cpu"'], check=True)


if __name__ == "__main__":
    binaries = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release").resolve()
    with tempfile.TemporaryDirectory(prefix="jadro-smoke-") as temp:
        directory = Path(temp)
        try:
            with contextlib.ExitStack() as stack:
                smoke(directory, binaries, stack)
        except BaseException:
            for log in directory.glob("*.log"):
                print(log.name, log.read_text(errors="replace")[-5000:], file=sys.stderr)
            raise
