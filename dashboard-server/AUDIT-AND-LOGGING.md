# Audit trail and logging

The dashboard keeps two kinds of records.

| Record | Where | Kept for |
| --- | --- | --- |
| Audit trail: who did what, to which device, and the result | `audit` table in the SQLite database | `audit.retention_days` (default 365), then archived |
| Server log: everything printed to the console, including every web request | `logs/dashboard.log` | Rotated by size, `logging.keep` old files |

Settings live in `security.json` (copy the `audit` and `logging` sections from `security.example.json`). The file is read at startup and re-read about once a minute. Settings cannot be changed from the dashboard.

## Defaults

```json
"audit": { "retention_days": 365, "archive_dir": "audit-archive", "max_db_mb": 2048, "reserve_percent": 10, "min_free_mb": 500, "when_full": "block" },
"logging": { "file": true, "dir": "logs", "max_mb": 10, "keep": 10 }
```

- Relative folders are relative to the `dashboard-server` folder. Use absolute paths to put them on another drive.
- The server log is capped at about `max_mb` x (`keep` + 1). Set `"file": false` if the host already rotates console output (a service wrapper, systemd, Docker).
- Audit entries older than `retention_days` are written to compressed monthly files in `archive_dir` (`audit-YYYY-MM.jsonl.gz`) and then removed from the database. They are removed only after the archive write succeeds. Copy the archive folder to storage that the server cannot modify if you need a tamper-resistant record.

## When storage runs low

The server checks every minute.

| Level | Trigger | What happens |
| --- | --- | --- |
| Nearly full | Database over `max_db_mb`, or free disk under twice `min_free_mb` | Orange banner on every page. Old audit entries are archived straight away. |
| Full | Database over `max_db_mb` plus `reserve_percent` (the hard limit), or free disk under `min_free_mb` | Large red banner. Rotated server logs are deleted. If `when_full` is `block`, actions that start sessions or change things are refused. |

Audit entries are never deleted to make room, except through the retention archive above.

Blocked while full (`when_full`: `block`, the default): connection links, terminals, Backstage actions that change a device (read-only Backstage views still work), commands, password changes and viewing, device removal, policy, network, group and admin changes. Viewing devices, tickets and the audit log still works, so an admin can see the banner and fix the problem.

To let work continue when the audit log is full, set `"when_full": "continue"` in `security.json`. The banner still shows, and the change is recorded in the server log. It is not the default on purpose.

## Freeing space

1. Copy `audit-archive` somewhere safe, then lower `audit.retention_days` or raise `audit.max_db_mb` and `min_free_mb` as needed.
2. Free disk space on the drive that holds the database.
3. The level returns to normal within a minute of enough space being available.

SQLite does not shrink its file when rows are removed. The limit counts used pages, so removing entries brings the level down even though the file stays the same size.
