# Terminal

An administrator can open a shell on a machine from the website or an app. It is off until the machine's own administrator switches it on.

**Who it is.** The shell runs as `jadro-shell`, an account of its own without rights. The account has no password and counts as expired, so SSH, cron, `su` and `sudo` refuse it: a terminal is the only way to use it, and nothing can be left behind for later.

**How it gets there.**

1. `POST /v1/machines/{id}/terminal` with the account's Jadro password gives a ticket. A device that was left signed in isn't enough. Wrong passwords count as at sign-in, and are audited. The administrator token has no password, so it can't open one.
2. `GET /v1/machines/{id}/terminal/session?ticket=…` is a WebSocket. A ticket works once, within 30 seconds, for the sign-in that asked. Binary messages are the terminal's bytes; the text message `{rows, cols}` changes its size.
3. Core asks the Agent over the live connection, and the Agent opens `/run/jadro-shell/socket`. Only root and the Agent's group can. The Agent can't become another user, and the helper has no part in it.
4. systemd starts `jadro-shell@.service` for the connection: `jadro-shell`, which makes a terminal and runs `bash` in it.

**When it ends.** After `exit`, 15 minutes without a key being pressed, 12 hours, a lost connection, signing out, or losing administrator rights (within 5 seconds). systemd then ends everything that was started in it, also in the background.

**Limits.** Four terminals at once, and for each 2 GB of memory, 512 processes and half the usual share of the processor. It is the first to go when memory runs out.

**What is recorded.** Who opened and closed one, when, on which device, and refused passwords. Never what was typed or shown, because that can contain secrets.

**Setting it up**

```bash
sudo useradd --create-home --shell /bin/bash --expiredate 1970-01-02 --comment 'Jadro Terminal' jadro-shell
sudo install -m 0644 deploy/jadro-shell.socket deploy/jadro-shell@.service /etc/systemd/system/
```

Give the Agent `JADRO_TERMINAL_SOCKET=/run/jadro-shell/socket` and restart it once. From then on this is the switch, and it counts at once:

```bash
sudo systemctl enable --now jadro-shell.socket
sudo systemctl disable --now jadro-shell.socket
```

Switching it off leaves open terminals alone. `sudo systemctl stop 'jadro-shell@*'` ends them.

**Containers.** `…/docker/containers/{id}/console` is older and separate. It needs `JADRO_DOCKER_CONSOLE=1`, asks for no password, and runs with the container's own rights.
