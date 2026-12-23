# Unturned

Unturned servers use the installer that [Valheim](valheim.md) brought, and the same switch, networks, containers, files, backups and schedules as [Minecraft's](minecraft.md#servers-made-from-the-app). This page says what differs.

**The game.** A machine keeps one copy of the dedicated server (about 2 GB) in the volume `jadro-steam-unturned`, and all its servers run from it read-only. It needs an Intel or AMD processor. The game writes beside its program and opens even its maps for writing, so the start script gives each server a folder of links to that copy, `.jadro/tmp/game`, with own copies of the program and the maps' small files. A server gets at least 2 GB; one on PEI used 0.85 GB without players. A start takes about 20 seconds, a stop 3.

**Settings** are in two places. How the server is joined and played (map, mode, view, password) is in `Server/Commands.dat`, commands that the game runs at its start. Core writes its own lines there before each start and leaves all others alone, so an owner can add more. Everything else is in `Config.txt`, which the game writes at its first start with an explanation and a default for each setting; Jadro reads the settings page from it. A setting without a value follows the mode, so Jadro removes the value when somebody chooses the default.

**The console** takes commands only from a terminal, which `script` provides. Mono asks that terminal for its cursor's position and loses commands until it is told, so the filter for the log answers. `Shutdown` is refused, because Docker would start the server again.

**Joining.** Two ways:

- The *server code*, 17 digits, works from anywhere through Steam's relay. It is on the server's overview and changes at every start.
- The address, on UDP `port` and `port + 1` of one of the machine's private networks. The game lets players join by address outside 10/8, 172.16/12 and 192.168/16 only if the server has a login token from Steam. Tailscale's addresses are outside too.

A login token is made by the owner at <https://steamcommunity.com/dev/managegameservers> for the app 304930. It also keeps the server code the same. Core stores it, writes it to `Commands.dat`, and only ever tells whether there is one.

**Players** are the Steam IDs that have joined, from the log, and those in the game's three binary lists in `Server`. Changes to them are commands, so the server has to run, and it saves afterwards, because it writes the lists only then. A ban of a player who is online would also ban the address, and behind Docker players can share one. Jadro therefore kicks first and bans the account after that, and refuses the console command `ban`.

**Mods and maps.** Mods are Workshop items, added by address, number, collection or search. The server downloads them at its start into `.jadro/workshop`, which backups leave out, together with what they require, and players get them when they join. Maps from the Workshop are items too; choosing one of the maps that the game's makers recommend adds its item. Once an item is downloaded, Jadro reads from its folders which maps it holds.

**Worlds.** There is one per map, in `Level/<map>`, and what each player has there is in `Players/<account>/<map>`. Jadro treats both as one world: it can be downloaded, deleted, or started over after a backup. The server doesn't save by itself, so Core sends `Save` every ten minutes.

**What was checked.** The real server 3.26.3.17 ran with the Agent's start script and the files Core writes, took commands for admins, bans and the allowed list, downloaded a Workshop map with the item it requires, saved, and stopped cleanly. The API was checked with a stand-in for the game. Joining, kicking and a login token need a real player and remain acceptance tasks.

**From the internet.** An administrator can open the server through playit; [what that needs](minecraft.md#playit-for-the-other-games).
