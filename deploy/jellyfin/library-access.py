#!/usr/bin/env python3
"""Gives Core its own access to manage Jellyfin's libraries. Run on the server, as root.

Asks for the Jellyfin administrator's name and password, signs in once on loopback, and keeps only
the token, in a file that Core may read. The password isn't stored or shown. Running it again
replaces the token; --remove takes the access away.
"""
import argparse, getpass, grp, json, os, pathlib, subprocess, sys, tempfile, urllib.error, urllib.request

MANAGER = ('MediaBrowser Client="JadroServer", Device="Library Manager", '
           'DeviceId="jadro-library-manager", Version="1"')
DROP_IN = pathlib.Path("/etc/systemd/system/jadro-core.service.d/97-jadro-media-libraries.conf")


def call(url, path, token=None, body=None):
    header = MANAGER + (f', Token="{token}"' if token else "")
    request = urllib.request.Request(
        url + path, None if body is None else json.dumps(body).encode(),
        {"Authorization": header, "Content-Type": "application/json"},
        method="GET" if body is None else "POST")
    with urllib.request.urlopen(request, timeout=15) as answer:
        text = answer.read()
    return json.loads(text) if text else None


def sign_in(url, name, password):
    try:
        signed = call(url, "/Users/AuthenticateByName", body={"Username": name, "Pw": password})
    except urllib.error.HTTPError as error:
        sys.exit("Jellyfin refused that name or password." if error.code == 401 else f"Jellyfin answered {error.code}.")
    except OSError:
        sys.exit("Jellyfin isn't running on this server.")
    if not signed["User"]["Policy"]["IsAdministrator"]:
        sys.exit(f"{name} isn't an administrator in Jellyfin.")
    return signed["AccessToken"]


def write(path, text, mode, group=None):
    path.parent.mkdir(parents=True, exist_ok=True)
    handle, temporary = tempfile.mkstemp(dir=path.parent)
    with os.fdopen(handle, "w") as file:
        file.write(text)
    if group:
        os.chown(temporary, 0, grp.getgrnam(group).gr_gid)
    os.chmod(temporary, mode)
    os.replace(temporary, path)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--url", default="http://127.0.0.1:18096", help="Jellyfin on this server")
    parser.add_argument("--file", type=pathlib.Path, default=pathlib.Path("/etc/jadro/core/media-admin.json"))
    parser.add_argument("--folders", default="/media", help="folders in Jellyfin that libraries may use, separated by colons")
    parser.add_argument("--group", default="jadro-core")
    parser.add_argument("--no-service", action="store_true", help="only write the file")
    parser.add_argument("--remove", action="store_true", help="take the access away")
    given = parser.parse_args()
    if not given.url.startswith(("http://127.0.0.1:", "http://localhost:")):
        sys.exit("Only a Jellyfin on this server can be used.")
    if not given.no_service and os.geteuid() != 0:
        sys.exit("Run this with sudo.")
    try:
        old = json.loads(given.file.read_text())["token"]
    except (OSError, ValueError, KeyError):
        old = None
    if not given.remove:
        name = input("Name of the Jellyfin administrator: ").strip()
        token = sign_in(given.url, name, getpass.getpass("Password: "))
        write(given.file, json.dumps({"token": token}), 0o640, None if given.no_service else given.group)
    if old:
        # The one before is of no use any more.
        try:
            call(given.url, "/Sessions/Logout", old, {})
        except OSError:
            pass
    if given.remove:
        given.file.unlink(missing_ok=True)
    if not given.no_service:
        if given.remove:
            DROP_IN.unlink(missing_ok=True)
        else:
            write(DROP_IN, f"[Service]\nEnvironment=JADRO_MEDIA_ADMIN_FILE={given.file}\nEnvironment=JADRO_MEDIA_FOLDERS={given.folders}\n", 0o644)
        subprocess.run(["systemctl", "daemon-reload"], check=True)
        subprocess.run(["systemctl", "restart", "jadro-core"], check=True)
    print("Jadro can no longer manage libraries." if given.remove else "Done. Media Libraries is now in Jadro, for administrators.")


if __name__ == "__main__":
    main()
