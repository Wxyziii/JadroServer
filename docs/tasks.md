# Scheduled tasks

A task is one action for one target at set times. Core runs it by itself and keeps how it went. Administrators manage tasks under `/v1/tasks`; `GET /v1/actions` says what can be scheduled now.

**Actions** come from a list in `JadroTasks`: starting, stopping, restarting and backing up game servers and ARK maps, a command for a game's console, starting, stopping and restarting containers and Compose projects, updating a project's images, the services a machine lets Jadro control, and the nightly backup. No action takes a program or a command line for the host. New parts of Jadro add theirs to the list and to `JadroCore/src/actions.rs`.

**Times** have cron's five fields and a time zone. Four in the morning stays four in the morning when the clocks change. A time that is skipped in spring is due right after, and one that comes twice in autumn is due the first time only. Times with any hour (`*`) follow the ticking clock.

**Runs** end as `succeeded`, `failed` or `skipped`, the last if there was nothing to do, such as restarting a server that is off. A run is also skipped if the one before still goes on, or if Core was off at that time, unless the task makes up for missed runs; then it runs once. A run cut off by a restart of Core counts as failed. After three failures in a row there is one notification of the kind `task.failed`. The last 100 runs of each task are kept.

**Schedules inside a game server** stay with the server and are listed among the tasks, with `managed_by`. Those without a time zone, from before there was one, follow the clock of Core's computer.
