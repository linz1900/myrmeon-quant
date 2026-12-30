# Restore the local Journal

For an unreachable endpoint, match the host and port in private `<ConfigRoot>/pg.json` to the original PostgreSQL 16 cluster. Keep trading paused. Never initialize a replacement or redirect an existing account to an empty database. For `REINITIALIZE_REQUIRED`, follow [account reset](live-account-upgrades.md).

## Choose how PostgreSQL runs

Keep manual startup or the existing database operator's service if preferred. For automatic startup, first identify the original cluster and its owner. Record the prior settings and explain what will run at boot or login and what will restart after a failure. Ask for explicit approval before making service changes, starting the service, enabling automatic startup or changing recovery. For manual startup, skip the policy changes and use the owner's usual start procedure.

These options concern the database host. The Windows desktop installer does not configure Linux or macOS services.

- **Linux with systemd**. Ask the administrator to identify the cluster's unit and check its status, boot enablement and restart policy. If approved, use the distribution's service procedure to enable that unit at boot and configure bounded retries on failure.
- **macOS with launchd**. Identify the PostgreSQL job and its data directory. A user LaunchAgent starts at login. For startup before login, discuss a system LaunchDaemon with the administrator. Review the job's restart settings and avoid registering a second job for the same cluster.
- **Windows Services**. Follow the steps below for an existing service.
- **Docker Compose**. See the [new deployment example](#optional-new-deployment-for-existing-docker-users).

## Existing Windows service

1. As administrator open `services.msc`. Check the executable and data directory (`-D`) against the installation record. If ambiguous or unregistered, stop and ask the database owner. Record the current settings for rollback.
2. If the operator approves automatic startup and recovery, set [Startup type](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/sc-config) to Automatic. Under [Recovery](https://learn.microsoft.com/en-us/previous-versions/windows/it-pro/windows-server-2012-r2-and-2012/cc742019(v=ws.11)), choose Restart the Service on first and second failure after one minute, Take No Action thereafter, and reset the count after one day. Apply and start if stopped. For repeated failures inspect Event Viewer and PostgreSQL logs before retrying.
## Verify the connection

Check now and after the next planned reboot. Example with client tools on PATH and installation defaults, substitute the configured values.

```powershell
pg_isready -h 127.0.0.1 -p 5432 -U myrmeon_app -d myrmeon
psql -X -W -h 127.0.0.1 -p 5432 -U myrmeon_app -d myrmeon -c "SELECT current_database(), current_user;"
```

[Readiness](https://www.postgresql.org/docs/16/app-pg-isready.html) alone cannot verify login. Confirm the expected Journal history and reconcile exchange state before resuming. Service recovery does not authorize trading.

## Optional new deployment for existing Docker users

For a fresh installation only, save as `compose.yaml`. Set `PG_ADMIN_FILE` to the path of a protected administrator password file outside the project. Use a fresh project and empty volume. The [official image](https://github.com/docker-library/docs/blob/master/postgres/README.md) initializes credentials only on first setup.

```yaml
services:
  journal:
    image: postgres:16
    restart: unless-stopped
    ports: ["127.0.0.1:55432:5432"]
    volumes: ["journal_data:/var/lib/postgresql/data"]
    environment:
      POSTGRES_PASSWORD_FILE: /run/secrets/admin
    secrets: [admin]
volumes:
  journal_data: {}
secrets:
  admin:
    file: "${PG_ADMIN_FILE:?required}"
```

Run `docker compose up -d`. Follow [installation](../INSTALL.md) to create the dedicated application role and database. Use port 55432 in setup, configuration and checks above. Keep the volume and separate backups. [Automatic restart](https://docs.docker.com/engine/containers/start-containers-automatically/) requires Docker running. After a manual stop use `docker compose start`.
