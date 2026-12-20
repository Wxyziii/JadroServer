"""Render an isolated read-only workspace export from trusted host policy."""
from pathlib import PurePosixPath
import re
import uuid


def render_readonly_share(name, volume_root, workspace, unix_accounts):
    """Return a share stanza. The caller must verify mount and ACL state."""
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,47}", name):
        raise ValueError("Invalid SMB share name")
    if name.lower() in {"global", "homes", "printers", "ipc", "admin", "print", "netlogon", "sysvol"}:
        raise ValueError("Reserved SMB share name")
    if not re.fullmatch(r"/srv/[a-zA-Z0-9_.-]+(?:/[a-zA-Z0-9_.-]+)*", volume_root):
        raise ValueError("Invalid volume root")
    root = PurePosixPath(volume_root)
    if str(root) != volume_root or ".." in root.parts:
        raise ValueError("Volume root must be canonical")
    if str(uuid.UUID(workspace)) != workspace:
        raise ValueError("Workspace must be a canonical UUID")
    if not 1 <= len(unix_accounts) <= 1024 or any(
        not re.fullmatch(r"jdsm_[a-f0-9]{24}", user) for user in unix_accounts
    ):
        raise ValueError("A nonempty list of mapped Samba accounts is required")
    accounts = " ".join(sorted(set(unix_accounts)))
    target = root / "users" / f"shared-{workspace}" / "files"
    return f"""[{name}]
path = {target}
available = yes
browseable = no
guest ok = no
valid users = {accounts}
read only = yes
write list =
admin users =
force user =
force group =
follow symlinks = no
wide links = no
smb encrypt = required
"""
