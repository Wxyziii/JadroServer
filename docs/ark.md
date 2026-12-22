# ARK: Survival Evolved

Maps belong to a cluster and may run on several machines. All routes are for administrators and below `/v1/games/ark`; friends' PCs are below `/v1/hosts`.

**A map** is a container on its machine, from the machine's one copy of the game (`jadro-ark-game`, installed by SteamCMD). Game ports go to one chosen address, RCON only to loopback. Each machine has 64 ports of its own from 7777, because every map of a home is listed at the same public address.

**Travel.** ARK passes characters through files in the cluster's folder. With maps on several machines Core compares the folders every two seconds and copies what changed. Nothing is deleted when a machine doesn't answer, a file seen for the first time on two machines keeps the fuller version, and what is replaced stays in `.jadro-kept` for two weeks.

**Chat.** `!map NAME` starts any map of the game and adds it when the cluster lacks it. `!maps`, `!keep 3h REASON` and `!release` do the rest. When a map starts, the machine's other maps close: empty ones at once, the rest three minutes after the last player left. Home maps and kept maps stay.

**Settings.** `rules` (cluster) and `config` (map) list the game's settings and those of the cluster's mods. A mod's setting is named `Section::Name`, or `Game.ini::Section::Name` in the second file. They come from Jadro's own list (`ark_settings.rs`), from what the mod's Workshop page names, and from what the files already hold; any other can be set by its name. `area` says which mod a setting belongs to, and `unknown_mods` lists mods nothing is known about. An empty `default` means it isn't known.

**Joining a map that is off.** The Agent answers Steam's queries for it as asleep and starts it when a client connects to its game port twice within ten seconds.

**Mods** come from the Steam Workshop without a key and belong to the cluster. **Rules** are edited in a wanted copy beside each configuration file, put in place at every start; a locked file is also read-only for the game.

**Backups** of `SavedArks` are kept in `JADRO_GAMES_ROOT/ark-backups` on Core's machine: every six hours while a map runs and at each stop, the newest ten and one a day for two weeks. The nightly backup takes these copies and each map's `jadro-ark-*-saved` volume on the server itself, so a world is covered before its first copy exists.

## Friends' PCs

`JadroHost/` is a Windows app. It makes a Linux of its own in WSL 2, joins the tailnet as `tag:jadro-host`, and installs rootless Docker and the Agent. The PC announces its home's public address in the tailnet, so players on Tailscale reach its maps and nothing is opened on its router.

Each time it opens, the app checks every part and downloads or repairs what is missing: WSL, Linux, its packages, Tailscale, Docker, the Agent. That starts before an invite is pasted (`host-setup.sh prepare`); the invite is only needed to join. A PC that has joined is mended without one (`host-setup.sh repair`), and running maps stay up unless Docker itself is broken. `host-check.sh` names the missing parts.

Core needs `JADRO_HOST_SERVER` (its Tailscale address) and `JADRO_HOST_CA` (a readable copy of its CA certificate). An invite holds an enrollment token and a Tailscale key, both good once and for seven days; whoever has it can add one PC. The suggested rules let hosts reach only Core's Agent port. They also approve every route a host announces, so an invited PC could announce addresses that aren't its own: invite only people you trust.
