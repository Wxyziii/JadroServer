"""Exercise official Minecraft runtime images in disposable Docker containers."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("edition", choices=("java", "bedrock"))
parser.add_argument("image", help="Locally built official runtime image")
parser.add_argument("packages", type=Path, help="Directory with protocol client packages")
parser.add_argument("evidence", type=Path)
parser.add_argument("--docker", default="docker")
endpoint = parser.add_mutually_exclusive_group(required=True)
endpoint.add_argument("--context", choices=("orbstack",))
endpoint.add_argument("--socket", type=Path, help="Absolute staging-only Docker socket")
parser.add_argument("--accept-eula", action="store_true", required=True)
args = parser.parse_args()
game_port, transport = (25565, "tcp") if args.edition == "java" else (19132, "udp")
prefix = f"jadro-live-{args.edition}-" + secrets.token_hex(5)
probe = Path(__file__).with_name("probe.cjs").resolve()
args.evidence.mkdir(parents=True, exist_ok=False)
os.umask(0o077)
archive = args.evidence / "world.tar"
names = [prefix + "-original", prefix + "-restored"]
volumes = [name + "-data" for name in names]
if args.socket:
    if not args.socket.is_absolute() or not args.socket.is_socket():
        parser.error("An existing absolute staging socket is required")
    docker = [args.docker, "--host", "unix://" + str(args.socket)]
else:
    docker = [args.docker, "--context", args.context]
fixtures = []


def run(*cmd, **options):
    return subprocess.run([*docker, *cmd], check=True, timeout=options.pop("timeout", 60), **options)


def helper(volume, command, **options):
    return run("run", "--rm", "--network", "none", "--cap-drop", "ALL",
               "--user", "65532:65532", "--security-opt", "no-new-privileges",
               "-v", f"{volume}:/data", "--entrypoint", "/bin/sh", args.image,
               "-eu", "-c", command, **options)


def new_server(name, volume):
    network = name + "-net"
    run("network", "create", "--driver", "bridge", network, stdout=subprocess.DEVNULL)
    fixtures.append(("network", network))
    run("volume", "create", volume, stdout=subprocess.DEVNULL)
    fixtures.append(("volume", volume))
    run("create", "--name", name, "--network", network, "--cap-drop", "ALL",
        "--security-opt", "no-new-privileges", "--read-only",
        "--tmpfs", "/tmp:rw,noexec,nosuid,size=32m", "--user", "65532:65532",
        "--stop-timeout", "35", "--memory", "2g", "--cpus", "2", "--pids-limit", "128",
        "-p", f"127.0.0.1::{game_port}/{transport}", "-e", "EULA=TRUE",
        "-v", f"{volume}:/data", args.image, stdout=subprocess.DEVNULL)
    fixtures.append(("container", name))


def play(name):
    run("start", name, stdout=subprocess.DEVNULL)
    address = run("port", name, f"{game_port}/{transport}", capture_output=True, text=True).stdout.strip()
    assert re.fullmatch(r"127\.0\.0\.1:[0-9]+", address), address
    _, port = address.split(":")
    deadline = time.monotonic() + 200
    while time.monotonic() < deadline:
        result = run("logs", name, capture_output=True, text=True)
        log = result.stdout + result.stderr
        if ("Done (" in log if args.edition == "java" else "Server started" in log):
            break
        time.sleep(2)
    else:
        raise RuntimeError(f"{args.edition} did not signal readiness: {log[-3500:]}")
    try:
        subprocess.run(["node", probe, args.edition, port, args.packages.resolve()], check=True, timeout=35)
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
        log = run("logs", name, capture_output=True, text=True)
        (args.evidence / (name + ".log")).write_text(log.stdout + log.stderr)
        raise
    run("stop", "-t", "35", name, timeout=45, stdout=subprocess.DEVNULL)
    state = json.loads(run("inspect", "--format", "{{json .State}}", name, capture_output=True, text=True).stdout)
    assert state["ExitCode"] in (0, 143) and not state["OOMKilled"], state
    log = run("logs", name, capture_output=True, text=True)
    (args.evidence / (name + ".log")).write_text(log.stdout + log.stderr)
    if args.edition == "java":
        assert "Saving worlds" in log.stdout + log.stderr
        assert "JadroStage joined the game" in log.stdout + log.stderr
    else:
        assert "Quit correctly" in log.stdout + log.stderr or "Server stop requested" in log.stdout + log.stderr


def world_hashes(volume):
    root = "world" if args.edition == "java" else "worlds"
    result = helper(volume, f"test -d {root}; find {root} -type f -exec sha256sum {{}} +",
                    capture_output=True, text=True)
    rows = sorted(result.stdout.splitlines())
    assert rows and any("level.dat" in row for row in rows), "generated world missing"
    return rows


try:
    new_server(names[0], volumes[0])
    helper(volumes[0], """
      [ -f server.properties ] || : > server.properties
      sed -i '/^online-mode=/d; /^allow-list=/d; /^transport=/d' server.properties
      printf '\nonline-mode=false\nallow-list=false\ntransport=raknet\n' >> server.properties
    """)
    play(names[0])
    expected = world_hashes(volumes[0])
    with archive.open("xb") as output:
        helper(volumes[0], "tar -cf - -C /data .", stdout=output)
    new_server(names[1], volumes[1])
    # The archive is created by this run from a stopped fixture volume.
    with archive.open("rb") as source:
        run("run", "--rm", "-i", "--network", "none", "--cap-drop", "ALL",
            "--user", "65532:65532", "-v", f"{volumes[1]}:/data",
            "--entrypoint", "/bin/sh", args.image, "-eu", "-c",
            "tar --no-same-owner -xf - -C /data", stdin=source)
    assert world_hashes(volumes[1]) == expected, "restored world hashes differ"
    play(names[1])
    with archive.open("rb") as source:
        checksum = hashlib.file_digest(source, "sha256").hexdigest()
    print(f"PASS {args.edition} original and restored client joins, "
          f"{len(expected)} matching world files, archive SHA-256 {checksum}")
finally:
    for kind, name in reversed(fixtures):
        if kind == "container":
            subprocess.run([*docker, "stop", "-t", "10", name], check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
        subprocess.run([*docker, kind, "rm", name], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
