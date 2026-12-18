# Snooze a manual update reminder

This follow-up extends only the update notice in
[automatic updates](automatic-update.md). It does not participate in download,
eligibility, installation, or startup arbitration.

With **Automatically install updates** off, the existing sidebar update card
offers **Remind me in a month** in addition to the existing manual Install now
action and ×. Choosing the reminder hides this offer for 30 days, including
across process restarts. Store the exact offered version and an absolute UTC
expiration in package-private state. A newer release, an invalid record, or
the exact expiry instant is not suppressed. With automatic installation on,
neither show the snooze action nor honor a saved snooze.

× still dismisses only this process's notice and does not change the stored
reminder. Checking still runs, and a deliberate update action from the
new-tab menu remains available during the snooze. Future install consent
and its confirmation/restore flow are unchanged. The
explicit action requests persistence; if persistence fails, do not claim a
cross-launch snooze. Use the existing compact card and keyboard ordering.

```mermaid
sequenceDiagram
    actor User
    participant Card as Manual update card
    participant State as Package-private reminder
    User->>Card: Remind me in a month (automatic off)
    Card->>State: Save offered version + now + 30 days
    State-->>Card: Hide this offer
    Note over Card: On subsequent checks, compare version and injected UTC now
    User->>Card: × (separate action)
    Note over Card: Only dismiss this process; never write reminder state
```

Add deterministic RED/GREEN tests for restart, expiry (including equality), a
newer release, ordinary ×, and the automatic-on bypass. Prefer a genuine
private-package screenshot if the UI can safely be exercised, and never inject
a fake release through a shipping fixture toggle.
