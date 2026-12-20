"""Disposable Ubuntu container only. No host volumes or network interfaces."""
from contextlib import contextmanager
from hashlib import sha256
import os
import pty
import select
from pathlib import Path
import secrets
import subprocess
import time
import runpy

if not Path("/.dockerenv").exists() or os.geteuid() or os.listdir("/sys/class/net") != ["lo"]:
    raise SystemExit("Requires a disposable root container with networking disabled")

renderer = runpy.run_path("/stage/drive-samba-config.py")["render_readonly_share"]
os.umask(0o077)
os.environ["LC_ALL"] = "C.UTF-8"
base = Path("/srv/drive-test")
base.mkdir()
base.chmod(0o711)
workspace = "00000000-0000-4000-8000-000000000092"
mapped_account = "jdsm_" + "1" * 24
files = base / "users" / f"shared-{workspace}" / "files"
files.mkdir(parents=True)
for parent in (files.parent, files.parent.parent):
    parent.chmod(0o711)
config = base / "smb.conf"
global_config = """[global]
server role = standalone server
interfaces = 127.0.0.1/8
bind interfaces only = yes
hosts allow = 127.0.0.1
smb ports = 445
server min protocol = SMB3_00
server signing = mandatory
server smb encrypt = required
map to guest = Never
load printers = no
disable spoolss = yes
printing = bsd
printcap name = /dev/null
"""
generated = renderer("Family", str(base), workspace, [mapped_account])
for bad in ([], ["@everyone"], ["root"], ["bad\nread only = no"]):
    try:
        renderer("Family", str(base), workspace, bad)
    except ValueError:
        continue
    raise AssertionError("unsafe account list accepted")
config.write_text(global_config + generated)
writable_fixture = f"""[Family]
path = {files}
browseable = no
guest ok = no
valid users = jdreader jdwriter
read only = yes
write list = jdwriter
follow symlinks = no
wide links = no
"""
os.chdir(base)
Path("/run/samba").mkdir(exist_ok=True)
Path("/run/samba").chmod(0o755)


def run(*args, **kw):
    return subprocess.run(args, check=True, timeout=45, **kw)


def credential(user, name):
    password = secrets.token_hex(24)
    run("smbpasswd", "-s", "-a", user, input=f"{password}\n{password}\n", text=True,
        stdout=subprocess.DEVNULL)
    Path(name).write_text(f"username = {user}\npassword = {password}\n")


for account in ("jdreader", "jdwriter", "jdother", mapped_account):
    run("useradd", "--no-create-home", "--shell", "/usr/sbin/nologin", account)
    credential(account, account)
run("setfacl", "-m", "u:jdreader:rx,u:jdwriter:rwx,d:u:jdreader:rx,d:u:jdwriter:rwx", files)
run("setfacl", "-m", f"u:{mapped_account}:rwx", files)
run("testparm", "-s", config, stdout=subprocess.DEVNULL)
outside = base / "outside"
outside.write_text("must never be exposed")
outside.chmod(0o644)
(files / "escape").symlink_to(outside)


def smb(account, command, *, denied=False, legacy=False):
    auth = ["-A", account] if account else ["-N", "-U", "guest"]
    protocol = ["-m", "SMB2", "--option=client min protocol=SMB2"] if legacy else [
        "--client-protection=encrypt"]
    p = subprocess.run(["smbclient", "//127.0.0.1/Family", *auth, *protocol, "-c", command],
                       timeout=45, capture_output=True)
    # Some smbclient commands (notably del) return zero on server rejection.
    transcript = p.stdout + p.stderr
    rejected = p.returncode != 0 or b"NT_STATUS_" in transcript
    if rejected != denied or (denied and not legacy and not any(
        reason in transcript for reason in (b"NT_STATUS_ACCESS_DENIED", b"NT_STATUS_LOGON_FAILURE",
            b"NT_STATUS_OBJECT_NAME_NOT_FOUND", b"NT_STATUS_ACCOUNT_DISABLED",
            b"NT_STATUS_OBJECT_PATH_NOT_FOUND", b"NT_STATUS_STOPPED_ON_SYMLINK", b"NT_STATUS_MEDIA_WRITE_PROTECTED")
    )):
        raise RuntimeError(f"Unexpected result for {command}: {p.returncode}, "
                           f"{p.stdout[-300:]!r} {p.stderr[-300:]!r}")


def expect(master, marker):
    deadline = time.monotonic() + 8
    received = bytearray()
    while marker not in received:
        wait = deadline - time.monotonic()
        if wait <= 0 or not select.select([master], [], [], wait)[0]:
            raise AssertionError(f"Missing SMB response {marker!r}: {received[-500:]!r}")
        received.extend(os.read(master, 4096))
    return received


def revoke_connected_reader(account):
    probe = files / "revocation-probe"
    probe.write_bytes(b"session fixture")
    probe.chmod(0o644)
    master, slave = pty.openpty()
    with subprocess.Popen(
        ["smbclient", "//127.0.0.1/Family", "-A", account, "--client-protection=encrypt"],
        stdin=slave, stdout=slave, stderr=slave,
    ) as connection:
        try:
            expect(master, b"smb:")
            os.write(master, b"get revocation-probe before-revocation" + bytes([10]))
            expect(master, b"smb:")
            assert Path("before-revocation").read_bytes() == probe.read_bytes()
            run("smbpasswd", "-d", account, stdout=subprocess.DEVNULL)
            run("smbcontrol", "-s", config, "smbd", "close-share", "Family")
            os.write(master, b"get revocation-probe after-revocation" + bytes([10]))
            assert b"NT_STATUS_NETWORK_NAME_DELETED" in expect(master, b"smb:")
            assert not Path("after-revocation").exists()
        finally:
            connection.terminate()
            connection.wait(timeout=10)
            os.close(slave)
            os.close(master)


@contextmanager
def server():
    proc = subprocess.Popen(["smbd", "--foreground", "--debug-stdout", "--no-process-group", "-s", config],
                            stdin=subprocess.PIPE, start_new_session=True)
    try:
        for _ in range(80):
            if proc.poll() is not None:
                raise RuntimeError("smbd exited")
            if any(":01BD " in line and " 0A " in line for line in Path("/proc/net/tcp").read_text().splitlines()):
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("no SMB listener")
        yield
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


Path("probe").write_bytes(b"readonly")
with server():
    smb(mapped_account, "ls")
    smb("jdwriter", "ls", denied=True)
    smb(mapped_account, "put probe compile-denied", denied=True)
    assert not (files / "compile-denied").exists()
    revoke_connected_reader(mapped_account)
    smb(mapped_account, "ls", denied=True)

config.write_text(global_config + writable_fixture)
run("testparm", "-s", config, stdout=subprocess.DEVNULL)
with server():
    smb("jdreader", "ls")
    smb(None, "ls", denied=True)
    smb("jdother", "ls", denied=True)
    smb("jdwriter", "ls", denied=True, legacy=True)
    smb("jdreader", "get escape leak", denied=True)
    assert not Path("leak").exists()
    payload = os.urandom(32 * 1024 * 1024)
    Path("source").write_bytes(payload)
    smb("jdreader", "put source denied", denied=True)
    assert not (files / "denied").exists()
    smb("jdwriter", "mkdir album")
    smb("jdwriter", "put source album/input")
    smb("jdwriter", "rename album/input album/café")
    assert (files / "album/café").read_bytes() == payload
    smb("jdreader", "get album/café received")
    assert sha256(Path("received").read_bytes()).digest() == sha256(payload).digest()
    smb("jdreader", "del album/café", denied=True)
    assert (files / "album/café").exists()
    credential("jdwriter", "rotated")
    smb("jdwriter", "ls", denied=True)
    smb("rotated", "ls")

with server():
    smb("rotated", "del album/café")
    smb("rotated", "rmdir album")
    assert not (files / "album").exists()
    run("smbpasswd", "-d", "jdwriter", stdout=subprocess.DEVNULL)
    smb("rotated", "ls", denied=True)
    smb("jdreader", "ls")
print("SMB3 disposable fixture passed authorization, access modes, link isolation, Unicode, "
      "32 MiB SHA-256, rotation, restart and new-session revocation")
