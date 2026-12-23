"""Is this PC in the same home as the Jadro server? Reads `tailscale status --json`.

Exit 0 when it is. Arguments: the server's tailnet address, this home's public address.
There the server already carries the public address, and two machines may not announce it."""

import ipaddress
import json
import sys


def same_home(status, server, public):
    for peer in (status.get("Peer") or {}).values():
        if server not in (peer.get("TailscaleIPs") or []):
            continue
        routes = (peer.get("PrimaryRoutes") or []) + (peer.get("AllowedIPs") or [])
        if f"{public}/32" in routes:
            return True
        # How the two reach each other: "192.168.1.10:41641", or empty over a relay.
        near = (peer.get("CurAddr") or "").rsplit(":", 1)[0].strip("[]")
        try:
            near = ipaddress.ip_address(near)
        except ValueError:
            return False
        carrier = near in ipaddress.ip_network("100.64.0.0/10") if near.version == 4 else False
        return str(near) == public or (near.is_private and not carrier)
    return False


if __name__ == "__main__":
    sys.exit(0 if same_home(json.load(sys.stdin), sys.argv[1], sys.argv[2]) else 1)
