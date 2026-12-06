# Frontend integration

Use HTTPS REST under /v1 with an Authorization bearer header. A bootstrap administrator issues machine-scoped monitor or diagnostics grants with lifetimes up to 24 hours. Store bearer values in OS credential storage. Store the grant ID for revocation.

```sh
curl --cacert ca.pem -H "Authorization: Bearer $TOKEN" https://localhost:8443/v1/machines
curl --cacert ca.pem -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"action":"system-summary"}' "https://localhost:8443/v1/machines/$MACHINE/jobs"
```

Lists use after and limit, up to 100 results. A page's next_after is the final returned row ID and is null on an empty page. Timestamps are Unix seconds. Telemetry uses byte counts and CPU percent. GPU is currently null.

Native clients connect to WSS at /v1/machines/ID/events with the bearer header. Messages carry type, machine_id and data. Types are machine.enrolled, telemetry.sample and job.updated. Job transitions are queued, running, succeeded and failed. Read job output over REST. On reconnect reconcile REST state because the live stream has no replay. Browser WebSocket clients need a compatible credential flow and browser REST needs a same-origin proxy or CORS policy.

Handler errors use an error object with code and message. Read the HTTP status for all failures, including framework-level rejections.
