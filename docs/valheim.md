# Valheim

Valheim is the first game that comes from Steam and isn't ARK. Its servers use the same switch, networks, containers, files, backups and schedules as [Minecraft's](minecraft.md#servers-made-from-the-app). This page says what differs.

**The game.** A machine keeps one copy of Valheim's dedicated server (about 2 GB) in the volume `jadro-steam-valheim`, and all its servers run from it read-only. The Agent installs it with Valve's SteamCMD in a short-lived container, anonymously, when the first server is made. It needs an Intel or AMD processor. `jadro-steam-valheim-system` is the containers' `/etc`: Ubuntu's own, plus certificates and a name for UID 65532, without which crossplay crashes. A later game from Steam is one entry in `TITLES` in `JadroContainers/src/host_steam.rs`.

**Updates.** Players' games update by themselves and then can't join an older server. Core therefore compares with Steam before a start when nobody did in the last 12 hours and no other Valheim server runs on the machine. If Steam can't be reached, the server starts with the copy it has. The action `update` does it at once: it stops the machine's Valheim servers, updates, and starts them again, also when the update fails.

**Settings** are arguments of the program. Core writes them to `.jadro/arguments` in the server's folder before each start, so the password is in no container setting. The world remembers its modifiers, and only a preset clears them, so a preset always comes first.

**Joining.** A server listens on UDP `port` and `port + 1` on one of the machine's private networks, and isn't in the public list. With crossplay it takes no address: players enter the join code from the log, which changes at every start, and their traffic goes through the game makers' relay. The password then is what keeps strangers out. playit isn't offered yet.

**Players** come from the log, because a server that isn't public answers no questions. With crossplay the game doesn't always log who left, so the count can be too high until everybody has gone. Admins, bans and the allow list are the game's own `adminlist.txt`, `bannedlist.txt` and `permittedlist.txt`, which it reads again while it runs. One player in the last one keeps everybody else out. The server takes no commands, so Jadro can't kick, warn players or send commands.

**Worlds** are folders in `worlds_local`, or a `.db` and `.fwl` file each from before version 1.0. The one being played is locked while the server runs.

**Backups.** The game saves every ten minutes and when it stops (Ctrl-C). It can't be asked to pause, so a backup of a running server holds the last complete save.

`python3 scripts/live_games.py` doesn't cover Valheim. The real server was checked by hand with the Agent's own scripts; joining with a real player remains an acceptance task.

**From the internet.** An administrator can open the server through playit; [what that needs](minecraft.md#playit-for-the-other-games).
