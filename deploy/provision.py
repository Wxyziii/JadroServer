#!/usr/bin/env python3
"""Provision and verify a Jadro Core/Agent pair on a supported Ubuntu LTS host."""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ETC = Path("/etc/jadro")
DEPLOY = Path(__file__).resolve().parent


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def output(*args):
    return run(*args, stdout=subprocess.PIPE, text=True).stdout.strip()


def atomic(path, contents, mode=0o600, group=None, replace=False):
    if not replace and os.path.lexists(path):
        raise RuntimeError(f"refusing to overwrite {path}")
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        staging = Path(stream.name)
        try:
            os.fchmod(stream.fileno(), mode)
            if group:
                import grp

                os.fchown(stream.fileno(), 0, grp.getgrnam(group).gr_gid)
            stream.write(contents)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(staging, path)
        finally:
            staging.unlink(missing_ok=True)


def verified_mount(path, expected_uuid):
    actual = output("findmnt", "--noheadings", "--raw", "--output", "UUID,OPTIONS,FSTYPE",
                    "--mountpoint", str(path)).split()
    if len(actual) != 3 or actual[0].casefold() != expected_uuid.casefold():
        raise RuntimeError(f"{path} is not mounted with the approved UUID")
    if actual[2] not in {"ext4", "xfs", "btrfs"}:
        raise RuntimeError(f"{path} needs a native Linux filesystem before provisioning")
    if "rw" not in actual[1].split(","):
        raise RuntimeError(f"{path} is read-only")
    if path.is_symlink() or path.resolve() != path:
        raise RuntimeError(f"{path} must be canonical and may not traverse symlinks")


def tls_files(address):
    root = ETC / "ca"
    core = ETC / "core"
    agent = ETC / "agent"
    root.mkdir(mode=0o700, exist_ok=True)
    ca_cert, ca_key = root / "ca.pem", root / "ca.key"
    leaf_key, leaf_cert = core / "server.key", core / "server.pem"
    if ca_cert.exists() != ca_key.exists() or leaf_key.exists() != leaf_cert.exists():
        raise RuntimeError("partial TLS key pair found. Repair from a backup before activation.")
    with tempfile.TemporaryDirectory(dir=root) as directory:
        temp = Path(directory)
        if not ca_cert.exists():
            if leaf_cert.exists():
                raise RuntimeError("the existing server certificate needs its original CA")
            run("openssl", "req", "-x509", "-newkey", "rsa:3072", "-nodes", "-days", "3650",
                "-subj", "/CN=Jadro Local CA", "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", str(temp / "ca.key"),
                "-out", str(temp / "ca.pem"), stderr=subprocess.DEVNULL)
            atomic(ca_key, (temp / "ca.key").read_bytes())
            atomic(ca_cert, (temp / "ca.pem").read_bytes())
        if not leaf_cert.exists():
            alt = "DNS:localhost,IP:127.0.0.1"
            if address != "127.0.0.1":
                alt += f",IP:{address}"
            (temp / "extensions").write_text("basicConstraints=critical,CA:FALSE\n"
                "keyUsage=critical,digitalSignature,keyEncipherment\n"
                f"extendedKeyUsage=serverAuth\nsubjectAltName={alt}\n", encoding="ascii")
            run("openssl", "req", "-new", "-newkey", "rsa:3072", "-nodes", "-subj",
                "/CN=Jadro Core", "-keyout", str(temp / "server.key"), "-out",
                str(temp / "server.csr"), stderr=subprocess.DEVNULL)
            run("openssl", "x509", "-req", "-in", str(temp / "server.csr"), "-CA", str(ca_cert),
                "-CAkey", str(ca_key), "-set_serial", f"0x{secrets.token_hex(16)}", "-days", "365",
                "-extfile", str(temp / "extensions"), "-out", str(temp / "server.pem"),
                stderr=subprocess.DEVNULL)
            atomic(leaf_key, (temp / "server.key").read_bytes(), 0o640, "jadro-core")
            atomic(leaf_cert, (temp / "server.pem").read_bytes(), 0o640, "jadro-core")
    run("openssl", "verify", "-purpose", "sslserver", "-verify_ip", address, "-CAfile",
        str(ca_cert), str(leaf_cert), stdout=subprocess.DEVNULL)
    run("openssl", "verify", "-purpose", "sslserver", "-verify_hostname", "localhost",
        "-CAfile", str(ca_cert), str(leaf_cert), stdout=subprocess.DEVNULL)
    agent_ca = agent / "ca.pem"
    if agent_ca.exists():
        if agent_ca.read_bytes() != ca_cert.read_bytes():
            raise RuntimeError("existing Agent trust root differs from Core trust root")
    else:
        atomic(agent_ca, ca_cert.read_bytes(), 0o640, "jadro-agent")
    return ca_cert


def update_env(path, values):
    lines = path.read_text().splitlines()
    lines = [line for line in lines if line.partition("=")[0] not in values]
    lines.extend(f"{key}={value}" for key, value in values.items())
    new = ("\n".join(lines) + "\n").encode()
    if path.read_bytes() != new:
        atomic(path, new, replace=True)
        return True
    return False


def retry(callback, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = callback()
            if result:
                return result
        except urllib.error.HTTPError as error:
            if error.code != 503:
                raise
        except urllib.error.URLError as error:
            if isinstance(error.reason, ssl.SSLCertVerificationError):
                raise
        except TimeoutError:
            pass
        time.sleep(1)
    raise RuntimeError("service did not become ready before the timeout")


def request_factory(base, ca_cert, admin):
    context = ssl.create_default_context(cafile=str(ca_cert))
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                         urllib.request.HTTPSHandler(context=context))

    def request(path, method="GET"):
        req = urllib.request.Request(base + path, method=method,
                                     headers={"Authorization": f"Bearer {admin}"})
        with opener.open(req, timeout=3) as response:
            return json.load(response)

    return request


def assert_ubuntu():
    if not hasattr(os, "geteuid") or os.geteuid() != 0:
        raise RuntimeError("run provisioning as root")
    operating_system = Path("/etc/os-release").read_text()
    if not re.search(r"^ID=ubuntu$", operating_system, re.M):
        raise RuntimeError("requires Ubuntu")
    if not re.search(r'^VERSION_ID="?(?:24|26)\.04"?$', operating_system, re.M):
        raise RuntimeError("requires Ubuntu 24.04 or 26.04 LTS")


def provision(args):
    assert_ubuntu()
    ip = ipaddress.IPv4Address(args.listen)
    if not (ip.is_loopback or ip in ipaddress.IPv4Network("10.0.0.0/8")
            or ip in ipaddress.IPv4Network("172.16.0.0/12")
            or ip in ipaddress.IPv4Network("192.168.0.0/16")
            or ip in ipaddress.IPv4Network("100.64.0.0/10")):
        raise RuntimeError("use an explicitly assigned private IPv4 address")
    if not any(record["local"] == str(ip)
               for interface in json.loads(output("ip", "-json", "-4", "address", "show"))
               for record in interface.get("addr_info", [])):
        raise RuntimeError("listen address is not assigned to this host")
    if str(ip) != "127.0.0.1" and not args.private_access_verified:
        raise RuntimeError("configure and verify the private firewall before binding a LAN address")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}", args.machine):
        raise RuntimeError("invalid machine name")
    if args.drive:
        mount, uuid = args.drive
        if not re.fullmatch(r"/srv/[A-Za-z0-9._/-]+", mount) or not re.fullmatch(r"[0-9a-fA-F-]+", uuid):
            raise RuntimeError("invalid Drive mount or UUID")
        verified_mount(Path(mount), uuid)
    if args.install_packages:
        run("apt-get", "update", "-qq")
        run("apt-get", "install", "-y", "--no-install-recommends", "ca-certificates", "curl",
            "openssl", "python3", "sqlite3", "restic", "smartmontools", "lm-sensors")
    run("bash", str(DEPLOY / "install.sh"), "--fresh-host", args.release, str(args.binaries))
    current = Path("/opt/jadro/current")
    if current.resolve() != Path("/opt/jadro/releases") / args.release:
        raise RuntimeError("new release staged. Verify a fresh backup and use deploy/activate.sh for upgrades")
    ca = tls_files(str(ip))
    admin_path = ETC / "core/admin-token"
    agent_token = ETC / "agent/agent-token"
    for path, group in ((admin_path, "jadro-core"), (agent_token, "jadro-agent")):
        if not path.exists():
            atomic(path, (secrets.token_hex(32) + "\n").encode(), 0o640, group)
    core_values = {"JADRO_HTTP_BIND": f"{ip}:8443", "JADRO_GRPC_BIND": "127.0.0.1:8444"}
    if args.drive:
        mount, uuid = args.drive
        verified_mount(Path(mount), uuid)
        users = Path(mount) / "users"
        if not users.exists() and not users.is_symlink():
            run("install", "-d", "-m", "0700", "-o", "jadro-core", "-g", "jadro-core", str(users))
        if users.is_symlink() or not users.is_dir():
            raise RuntimeError("Drive users directory is not a regular directory")
        run("runuser", "-u", "jadro-core", "--", "test", "-w", str(users))
        core_values.update(JADRO_DRIVE_MOUNT=mount, JADRO_DRIVE_UUID=uuid)
        drop_in = Path("/etc/systemd/system/jadro-core.service.d")
        drop_in.mkdir(mode=0o755, exist_ok=True)
        drop = drop_in / "20-jadro-drive.conf"
        data = f"[Unit]\nRequiresMountsFor={mount}\n[Service]\nReadWritePaths={users}\n".encode()
        if not drop.exists() or drop.read_bytes() != data:
            atomic(drop, data, 0o644, replace=True)
            run("systemctl", "daemon-reload")
    core_changed = update_env(ETC / "core.env", core_values)
    agent_changed = update_env(ETC / "agent.env", {"JADRO_MACHINE_NAME": args.machine})
    old = output("systemctl", "show", "--property=MainPID", "--value", "jadro-core")
    if core_changed and old != "0":
        run("systemctl", "restart", "jadro-core")
    else:
        run("systemctl", "start", "jadro-core")
    base = f"https://{ip}:8443"
    request = request_factory(base, ca, admin_path.read_text().strip())
    retry(lambda: request("/readyz"))
    machines = request("/v1/machines?limit=100")["items"]
    matching = [item for item in machines if item["name"] == args.machine]
    if len(matching) > 1:
        raise RuntimeError("multiple enrolled machines have the configured Agent name")
    enroll = ETC / "agent/enroll-token"
    if not matching:
        if len(machines) == 100:
            raise RuntimeError("inventory page full. Verify the existing Agent identity before enrollment")
        token = request("/v1/enrollment", "POST")["token"]
        atomic(enroll, (token + "\n").encode(), 0o640, "jadro-agent", replace=True)
    before = matching[0]["last_seen"] if matching else None
    existing_pid = output("systemctl", "show", "--property=MainPID", "--value", "jadro-agent")
    if existing_pid != "0" and (agent_changed or not matching):
        run("systemctl", "restart", "jadro-agent")
    else:
        run("systemctl", "start", "jadro-agent")

    def recent_agent():
        for machine in request("/v1/machines?limit=100")["items"]:
            if machine["name"] == args.machine and machine["last_seen"] is not None:
                if before is None or machine["last_seen"] > before:
                    return True
        return False

    retry(recent_agent)
    enroll.unlink(missing_ok=True)
    run("systemctl", "enable", "jadro-core", "jadro-agent")
    print(f"Core ready and Agent telemetry received. HTTPS: {base}. Public CA file: {ca}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release")
    parser.add_argument("binaries", type=Path)
    parser.add_argument("--listen", default="127.0.0.1")
    parser.add_argument("--private-access-verified", action="store_true")
    parser.add_argument("--machine", default="local-agent")
    parser.add_argument("--drive", nargs=2, metavar=("MOUNT", "UUID"))
    parser.add_argument("--install-packages", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        assert_ubuntu()
        import fcntl
        fd = os.open("/run/lock/jadro-bootstrap.lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
        with os.fdopen(fd, "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            provision(args)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"Provisioning stopped: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
