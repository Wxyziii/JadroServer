# Automation

A rule waits for something and then notifies people or does one typed action, from the same list as [scheduled tasks](tasks.md). Administrators manage rules under `/v1/rules`.

**When.** Core looks at every game server, ARK map and machine every five seconds and compares it with the last look. A rule waits for an *event*, such as a crash or someone joining, or for a *state that lasts*, such as nobody playing for an hour or a processor above 90 % for ten minutes. It can also wait for what Jadro reports itself: a failed or overdue backup, a failing disk, a failed service or a task that keeps failing. A rule is about one server or machine, or about any of them, and can count only between two times of day.

**Then.** A notification, an action for the same server, or an action for something else. With `approve` the rule asks first. It then sends a notification and waits an hour for an administrator's answer.

**What keeps rules from running wild**

- A lasting state counts once and then again only after it ended.
- After it applied, a rule rests for the same server or machine for at least five minutes.
- What happens to a server within three minutes after a rule acted on it is taken for the rule's own doing.
- The same action is never started or asked for twice at once.
- A lost connection to a machine is neither a stop nor a start of its servers. What was already so when Core started is no news.
- After three failures in a row a rule switches itself off and says so.

`POST /v1/rules/preview` tells when a rule would have applied, from the readings of the last day or the reports of the last week. Crashes, starts, stops and joins aren't recorded, and neither is who was on ARK maps, so `known` is false for those.

Notifications have the kinds `rule.notice`, `rule.waiting` and `rule.failed`. Rules never react to these.
