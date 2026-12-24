# Processes, services and the helper

**Processes.** An Agent on Linux with `JADRO_PROCESSES=1` tells administrators what runs on its machine: processor and memory use, account, start and command line, grouped by game server, container, service or signed-in person. It reads `/proc`, which needs no rights. Parts of the kernel are only counted.

**Services.** The list has the services in `JADRO_MONITORED_UNITS` and those the helper's file names.

**The helper.** The Agent runs without rights, and that stays. Quitting a process, controlling a service and reading its log go through `jadro-helper`, a small program that runs as root:

- It listens on `/run/jadro-helper/socket`, which only the Agent's group can open, and checks that the caller is the Agent's user.
- It knows four operations: tell what is allowed, end a process, start, stop or restart a service, and read a log. It never runs a command it is sent.
- `/etc/jadro/helper.conf` says what is allowed; see `deploy/helper.conf.example`. Installed, it allows nothing. It is read anew for each request. If someone else than root could write it, or one line isn't understood, it allows nothing.
- Whatever the file says, these are refused: Jadro's own services and the terminal, SSH, Docker, Tailscale, the network, systemd and sign-in; and ending processes of the system, of services, of root and of Docker itself.
- A process is named by its number and start, and held while it is checked, so another one that got the same number isn't hit.
- systemd confines it: no network, a read-only system, no home folders, and only the right to end processes.
- What it did and refused is in `journalctl -u jadro-helper`.

**Setting it up**

```bash
sudo install -m 0644 deploy/jadro-helper.service /etc/systemd/system/
sudo install -m 0644 deploy/helper.conf.example /etc/jadro/helper.conf
sudo systemctl enable --now jadro-helper
```

Then give the Agent `JADRO_HELPER_SOCKET=/run/jadro-helper/socket`, uncomment what you want in the file, and restart the Agent once.

Quitting a game server's process loses what isn't saved. Use Stop on the server instead.
