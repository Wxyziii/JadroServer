"""Start a disposable, loopback-only backend and provision a native test operator."""
import contextlib
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import tempfile
import urllib.request

from smoke import local_port, make_tls, start, wait


def run(directory, binaries, processes):
    http, grpc = local_port(), local_port()
    origin = f"https://localhost:{http}"
    cert, key, ca = make_tls(directory)
    drive_root = directory / "drive"
    drive_root.mkdir()
    admin = secrets.token_hex(32)
    password = secrets.token_urlsafe(24)
    paths = {name: directory / name for name in ("admin", "agent", "enrollment")}
    paths["admin"].write_text(admin)
    paths["agent"].write_text(secrets.token_hex(32))
    env = os.environ | {
        "JADRO_DATABASE_URL": f"sqlite://{(directory / 'dev.db').as_posix()}",
        "JADRO_ADMIN_TOKEN_FILE": str(paths["admin"]),
        "JADRO_TLS_CERT": str(cert), "JADRO_TLS_KEY": str(key), "JADRO_TLS_CA": str(ca),
        "JADRO_HTTP_BIND": f"127.0.0.1:{http}", "JADRO_GRPC_BIND": f"127.0.0.1:{grpc}",
        "JADRO_GRPC_URL": f"https://localhost:{grpc}",
        "JADRO_AGENT_TOKEN_FILE": str(paths["agent"]), "JADRO_ENROLL_TOKEN_FILE": str(paths["enrollment"]),
        "JADRO_DRIVE_DEV_ROOT": str(drive_root),
        "JADRO_MACHINE_NAME": "dev-machine", "JADRO_BROWSER_ORIGIN": origin, "RUST_LOG": "info",
    }
    tls = ssl.create_default_context(cafile=str(ca))

    def request(path, method=None, payload=None):
        headers = {"Authorization": f"Bearer {admin}", "Content-Type": "application/json"}
        body = json.dumps(payload).encode() if payload is not None else None
        request = urllib.request.Request(origin + path, body, headers, method=method)
        with urllib.request.urlopen(request, context=tls, timeout=3) as response:
            return json.load(response) if response.status != 204 else None

    core = start(processes, binaries, "jadro-core", env)
    wait(lambda: request("/readyz"))
    paths["enrollment"].write_text(request("/v1/enrollment", "POST")["token"])
    agent = start(processes, binaries, "jadro-agent", env)
    machine = wait(lambda: request("/v1/machines")["items"])[0]
    account = request("/v1/operators", "POST", {"username": "local-dev", "password": password, "role": "member"})
    request(f"/v1/operators/{account['id']}/machines/{machine['id']}", "PUT", {"capability": "diagnostics"})
    credentials = directory / "client.json"
    credentials.write_text(json.dumps({"url": origin, "ca_file": str(ca), "username": account["username"],
                                       "password": password, "machine_id": machine["id"]}, indent=2))
    print(f"Backend listening at {origin}. Test account and CA reference: {credentials}", flush=True)
    print("Press Ctrl+C to shut down the backend and remove its temporary data.", flush=True)
    while core.poll() is None and agent.poll() is None:
        try:
            core.wait(timeout=1)
        except subprocess.TimeoutExpired:
            continue
    raise RuntimeError("A backend service exited")


if __name__ == "__main__":
    os.umask(0o077)
    binaries = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release").resolve()
    try:
        with tempfile.TemporaryDirectory(prefix="jadro-dev-") as temp, contextlib.ExitStack() as processes:
            run(Path(temp), binaries, processes)
    except KeyboardInterrupt:
        pass
