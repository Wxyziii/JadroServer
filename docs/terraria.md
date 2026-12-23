# Terraria

Terraria's servers use the same switch, networks, containers, files, backups and schedules as [Minecraft's](minecraft.md#servers-made-from-the-app). This page says what differs.

**The game.** A machine keeps one copy of Terraria's official dedicated server (about 60 MB to download) in the volume `jadro-steam-terraria`, and all its servers run from it read-only. The Agent takes it from terraria.org, not Steam, in a short-lived container when the first server is made, and compares with the newest file there on an update. The label and volume keep the names of the shared installer in `JadroContainers/src/host_steam.rs`. It needs an Intel or AMD processor. TShock isn't used: it follows the game's versions months later.

**Updates** work as for [Valheim](valheim.md): Core looks for a new version before a start when nobody did in the last 12 hours, and the action `update` does it at once.

**Settings** are the game's own config file. Core writes `.jadro/config` in the server's folder before each start, so the password is in no container setting. `upnp=0` is always there: without it the game asks the router to open ports.

**Joining.** A server listens on one TCP port on one of the machine's private networks. playit isn't offered yet.

**Players** come from the log. The game knows them only by their character's name. Its own ban goes by address, and behind Docker all players share one, so a single ban would shut everybody out. Jadro therefore refuses the console command `ban`, keeps the banned names itself and kicks them as soon as they join. Someone can come back under another name; a password keeps strangers out.

**Worlds** are `.wld` files in `Worlds`. A new world is made at the next start, with its size, difficulty and seeds: about one minute for a small world and three for a large one, which needs 1.3 GB while it is made. A server needs 2 GB for that reason. The game has no world without one being made, so the world of a new server isn't listed before its first start. The one being played is locked while the server runs.

**Stopping and backups.** The game ignores a stop signal and would be killed without saving, so the start script turns it into the console's `exit`, which saves. A backup of a running server first sends `save` and waits until the log says that the world was written.

`python3 scripts/live_games.py` doesn't cover Terraria. The real server was checked by hand with the Agent's own scripts and a small test client that joined; playing with the real game remains an acceptance task.

**From the internet.** An administrator can open the server through playit; [what that needs](minecraft.md#playit-for-the-other-games).
