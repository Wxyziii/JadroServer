# Project Zomboid

Project Zomboid servers use the installer that [Valheim](valheim.md) brought, and the same switch, networks, containers, files, backups and schedules as [Minecraft's](minecraft.md#servers-made-from-the-app). This page says what differs.

**The game.** A machine keeps one copy of the dedicated server (about 7 GB) in the volume `jadro-steam-zomboid`, and all its servers run from it read-only. It needs an Intel or AMD processor. A server gets at least 4 GB; its Java heap is 1400 MB less than that, because the game needs memory outside the heap too. A start takes two to three minutes, a stop about 45 seconds.

**Settings** are the game's own files, `Server/jadro.ini` (server) and `Server/jadro_SandboxVars.lua` (world). The game writes both at its first start, with an explanation, limits and a default for each setting, and Jadro reads the settings page from them. There is nothing to change before that start. A preset is the starting point of the world's settings. Jadro sets the password, player limit, ports and mods itself, so those aren't in the list. Changes count from the next start.

**The console** is the program's own input. Jadro stops a server with `quit` and saves with `save`, then waits for the game's "Saving finish". The remote console (RCON) stays off.

**Joining.** A server listens on UDP `port` and `port + 1` on one of the machine's private networks. Players add it by address, then make up an account name and password of their own. A server without a password lets in everyone who reaches it. playit isn't offered yet.

**Players** are the accounts in the game's database, `db/jadro.db`; who is online comes from its `user` log. Changes to players are commands, so the server has to run. A ban goes by the Steam account where it is known, so another name doesn't avoid it.

**Mods** are Workshop items, added by address, number, collection or search. Items that a mod requires are added too, because the server doesn't load a mod without them. The server downloads them itself at its next start; Jadro then reads which mods are inside each item and turns on the first. Items with several mods usually hold variants of one, so the others stay off until somebody chooses them. Players get the mods from Steam when they join.

**The world** is one, in `Saves/Multiplayer/jadro`. It can be downloaded, and is locked while the server runs. Starting over backs the server up, removes the world and its settings, and takes a new preset; accounts and mods stay.

**What was checked.** The real server 42.23.0 ran with a preset and three mods, took commands for accounts, admins and bans, and stopped with a saved world. The API was checked with a stand-in for the game. Joining, kicking and taking away admin rights need a real player and remain acceptance tasks.

**From the internet.** An administrator can open the server through playit; [what that needs](minecraft.md#playit-for-the-other-games).
