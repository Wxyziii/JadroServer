"""Run both real binaries with a temporary SQLite database and local TLS."""
import contextlib
import base64
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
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


def connect_events(stack, port, path, token, tls):
    raw = stack.enter_context(socket.create_connection(("127.0.0.1", port), timeout=10))
    sock = stack.enter_context(tls.wrap_socket(raw, server_hostname="localhost"))
    key = base64.b64encode(secrets.token_bytes(16)).decode()
    sock.sendall((
        f"GET {path}/events HTTP/1.1\r\nHost: localhost:{port}\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
        f"Sec-WebSocket-Key: {key}\r\nAuthorization: Bearer {token}\r\n\r\n"
    ).encode())
    incoming = stack.enter_context(sock.makefile("rb"))
    assert incoming.readline().startswith(b"HTTP/1.1 101 ")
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


def smoke(directory, binaries, stack):
    http, grpc = local_port(), local_port()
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
    admin = secrets.token_hex(32)
    (directory / "admin").write_text(admin)
    (directory / "agent").write_text(secrets.token_hex(32))
    database = directory / "test.db"
    env = os.environ | {
        "JADRO_DATABASE_URL": f"sqlite://{database.as_posix()}",
        "JADRO_ADMIN_TOKEN_FILE": str(directory / "admin"), "JADRO_TLS_CERT": str(cert),
        "JADRO_TLS_KEY": str(key), "JADRO_HTTP_BIND": f"127.0.0.1:{http}",
        "JADRO_GRPC_BIND": f"127.0.0.1:{grpc}", "JADRO_GRPC_URL": f"https://localhost:{grpc}",
        "JADRO_TLS_CA": str(ca), "JADRO_AGENT_TOKEN_FILE": str(directory / "agent"),
        "JADRO_ENROLL_TOKEN_FILE": str(directory / "enrollment"),
        "RUST_LOG": "info", "JADRO_MACHINE_NAME": "smoke-agent", "JADRO_SAMPLE_SECONDS": "5",
    }
    tls = ssl.create_default_context(cafile=str(ca))

    def request(path, token=None, body=None, method=None, status=200):
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(f"https://localhost:{http}{path}", data, headers, method=method)
        try:
            result = urllib.request.urlopen(req, context=tls, timeout=3)
        except urllib.error.HTTPError as error:
            result = error
        with result:
            assert result.status == status, (path, result.status, status, result.read())
            payload = result.read()
            return json.loads(payload) if payload else None

    def launch(name):
        log = stack.enter_context((directory / (name + ".log")).open("ab"))
        suffix = ".exe" if os.name == "nt" else ""
        process = subprocess.Popen([str(binaries / (name + suffix))], env=env, stdout=log, stderr=log)
        stack.callback(stop, process)
        return process

    core = launch("jadro-core")
    wait(lambda: request("/readyz"))
    request("/v1/machines", status=401)
    proof = request("/v1/enrollment", admin, {}, status=200)["token"]
    (directory / "enrollment").write_text(proof)
    agent = launch("jadro-agent")
    machine = wait(lambda: request("/v1/machines", admin)["items"])[0]
    assert machine["name"] == "smoke-agent"
    path = "/v1/machines/" + machine["id"]
    wait(lambda: request(path + "/telemetry?limit=1", admin)["items"])

    monitor = request(path + "/grants", admin, {"capability": "monitor", "ttl_seconds": 120})
    operator = request(path + "/grants", admin, {"capability": "diagnostics", "ttl_seconds": 120})
    request(path + "/jobs", monitor["token"], {"action": "system-summary"}, status=403)
    request("/v1/machines/other/telemetry", operator["token"], status=403)
    request(path + "/jobs", operator["token"], {"action": "other"}, status=400)
    request("/v1/grants/" + monitor["grant_id"], admin, method="DELETE", status=204)
    request(path + "/telemetry", monitor["token"], status=403)

    stop(agent)
    incoming = connect_events(stack, http, path, operator["token"], tls)
    queued = request(path + "/jobs", operator["token"], {"action": "system-summary"}, status=202)
    event = read_event(incoming)
    assert event == {"type": "job.updated", "machine_id": machine["id"], "data": queued}
    job_path = path + "/jobs/" + queued["id"]
    stop(core)
    core = launch("jadro-core")
    wait(lambda: request("/readyz"))
    assert request(job_path, operator["token"])["state"] == "queued"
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
    print("TLS, enrollment, telemetry, authorization, revocation, restart persistence, execution, audit and SQLite passed")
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
