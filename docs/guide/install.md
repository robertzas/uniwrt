# Install and first start

uniwrt is one program: a controller that runs on a computer in your home, such as a home server, a NAS or a Raspberry Pi, and manages your OpenWrt routers over SSH. You run it as a container, as a single static binary, or as a package on your OpenWrt gateway. The first two need nothing installed on your routers beforehand. This chapter covers installing it, creating the first admin, trusting its certificate and keeping its keys safe.

It runs on any Linux host with an x86_64, x86 (i686), arm32 (armv7) or arm64 CPU. It manages routers running OpenWrt 25.12, and 24.10 on a best-effort basis.

## Run the container

The image is `ghcr.io/robertzas/uniwrt`. It has tags for each release (`X.Y.Z` and `X.Y`, and `X` from 1.0 for the compatibility promise), each release's short-commit tag (`sha-<7>`), and `latest`. It holds the program alone, with no shell or other tools. It runs as user and group 65532, needs no extra capabilities and works with a read-only root filesystem (`--read-only`). Everything it keeps goes into `/data`.

### With host networking (recommended)

```sh
docker run -d --name uniwrt --restart unless-stopped \
  --network host -v uniwrt-data:/data \
  ghcr.io/robertzas/uniwrt:latest
```

Host networking is the simplest setup. The controller sees your LAN directly, which makes device discovery and log collection straightforward. It also follows the host when the network is renumbered.

Then open `https://<host>:8443` and [create the admin account](#create-the-admin-account).

### With bridge networking

Publish the ports, and name the host's address for the certificate on the first run:

```sh
docker run -d --name uniwrt --restart unless-stopped \
  -p 8443:8443 -p 8080:8080 -p 5514:5514/tcp -p 5514:5514/udp \
  -e UNIWRT_TLS_NAMES=192.168.1.10 \
  -v uniwrt-data:/data \
  ghcr.io/robertzas/uniwrt:latest
```

Replace `192.168.1.10` with the address (or a DNS name) you use to reach the host. Inside a bridged container the controller can't see the host's address, so without this setting the certificate doesn't cover it. Set it before the first start: see [Names the certificate covers](#names-the-certificate-covers).

- Publish 8443 as 8443. The HTTP listener redirects to the HTTPS listener's own port, so a different outside port breaks the redirect.
- Throughput tests against the controller also need port 5201 (`-p 5201:5201`). See [Ports](#ports).

### With Docker Compose

```yaml
services:
  uniwrt:
    image: ghcr.io/robertzas/uniwrt:latest
    restart: unless-stopped
    network_mode: host
    volumes:
      - uniwrt-data:/data
volumes:
  uniwrt-data:
```

Add an `environment:` list for any of the [settings](#settings-reference).

Keep a restart policy (`--restart unless-stopped`, or `restart:` in Compose). Restoring a backup from the web UI stops the controller, and the restart policy starts it again.

### Ports

| Port | Used for |
|---|---|
| 8443/tcp | The web UI and the API, over HTTPS. Your devices also reach the controller here (new devices calling home, and the offline package mirror). |
| 8080/tcp | Plain HTTP. It redirects to HTTPS, except for the health check and for [reverse proxies](#behind-a-reverse-proxy) you trust. |
| 5514/tcp and udp | The syslog receiver, for routers and other devices that send their logs. |
| 5201/tcp | The controller's iperf3 server. It listens only while a throughput test with the controller runs, and only for that device. |

If the host has a firewall, let your routers reach 8443, 5514 and 5201.

### The data volume

`/data` holds the database, the vault's master key, the backups, the firmware cache and the package mirror. A new named volume (as above) gets the right owner and mode by itself.

To keep the data in a host directory instead, make it writable by UID 65532 first:

```sh
mkdir -p /srv/uniwrt && chown 65532:65532 /srv/uniwrt && chmod 700 /srv/uniwrt
docker run ... -v /srv/uniwrt:/data ...
```

Every file the controller writes is readable by its own user only. It warns in its log if others can open the data directory.

> [!WARNING]
> `/data/master.key` opens every secret the controller keeps: device passwords, Wi-Fi passphrases, VPN keys. Anyone with a copy of the volume has them. See [The master key](#the-master-key).

## Run the static binary

Each [GitHub release](https://github.com/robertzas/uniwrt/releases) has a tarball for each CPU, `uniwrt-<version>-<target>.tar.gz`, and a `SHA256SUMS` file:

| CPU | Target |
|---|---|
| x86_64 | `x86_64-unknown-linux-musl` |
| x86 (32-bit) | `i686-unknown-linux-musl` |
| arm32 | `armv7-unknown-linux-musleabihf` |
| arm64 | `aarch64-unknown-linux-musl` |

The binary is fully static: the web UI, the CA roots, the time zones and the SSH client are built in.

1. Download the tarball for your CPU and `SHA256SUMS`, and [verify them](#verify-a-release).
2. Unpack it: `tar xzf uniwrt-<version>-<target>.tar.gz`.
3. Start it with a data directory: `./uniwrt serve --data-dir /var/lib/uniwrt`.

Without `--data-dir`, the binary uses `./data` in the current directory. It needs no root: its default ports are above 1024.

### Run it as a service

An example systemd unit, for a `uniwrt` user that owns `/var/lib/uniwrt`:

```ini
[Unit]
Description=uniwrt controller
After=network-online.target
Wants=network-online.target

[Service]
User=uniwrt
ExecStart=/usr/local/bin/uniwrt serve --data-dir /var/lib/uniwrt
Restart=always

[Install]
WantedBy=multi-user.target
```

`Restart=always` matters for the same reason as a container's restart policy: a restore stops the controller and expects to be started again.

The controller can update itself from its GitHub releases. It keeps the newer binary in `<data dir>/bin`, so the data directory must allow running programs (not mounted `noexec`). If a package manager owns the binary, start it with `--self-upgrade off`. See [Updates](updates.md).

## Run it on your OpenWrt gateway

The controller can also run on the gateway it manages, installed from uniwrt's signed package feed. The gateway needs:

- OpenWrt 25.12 (apk) or 24.10 (opkg),
- an arm64, armv7 (with hardware floating point) or x86_64 CPU,
- at least 256 MB of RAM, and about 100 MB free for the program and its data.

The install refuses a gateway that falls short. To install anyway, create the marker first as root: `mkdir -p /var/run/uniwrt && touch /var/run/uniwrt/force`.

### Add the feed and install

Sign in to the gateway over SSH. The feed has one directory per CPU family, so find yours first:

```sh
. /etc/openwrt_release
case $DISTRIB_ARCH in aarch64_*) F=aarch64 ;; arm_*) F=armv7 ;; x86_64) F=x86_64 ;; *) echo "no package for $DISTRIB_ARCH" ;; esac
```

On OpenWrt 25.12:

```sh
wget -O /etc/apk/keys/uniwrt.pem https://robertzas.github.io/uniwrt/openwrt/keys/uniwrt.pem
echo "https://robertzas.github.io/uniwrt/openwrt/apk/$F/packages.adb" >>/etc/apk/repositories.d/customfeeds.list
apk update
apk add uniwrt
```

On OpenWrt 24.10:

```sh
wget -O /tmp/uniwrt.pub https://robertzas.github.io/uniwrt/openwrt/keys/uniwrt.usign.pub
opkg-key add /tmp/uniwrt.pub
echo "src/gz uniwrt https://robertzas.github.io/uniwrt/openwrt/ipk/$F" >>/etc/opkg/customfeeds.conf
opkg update
opkg install uniwrt
```

The key signs the feed's index, and the index holds each package's hash, so the package manager refuses any package uniwrt didn't publish. Check the key you downloaded against the one in the repository (`packaging/openwrt/keys/`):

- 25.12: `sha256sum /etc/apk/keys/uniwrt.pem` prints `9433f1bd7ce6192b47d4f610200fa7cdedcd57baba2044cc4d9167d470180730`.
- 24.10: `opkg-key add` stores the key as `/etc/opkg/keys/ca9a2e4c2f1219dc`, its fingerprint.

### On the gateway

The controller starts as soon as it is installed and at every boot. Open `https://<gateway>:8443` and [create the admin account](#create-the-admin-account). Its log is in the system log: `logread -e uniwrt`.

Its settings are in `/etc/config/uniwrt`: the data directory (`/opt/uniwrt`), the listen addresses of the [ports](#ports), the log level, self-upgrade, extra names for its certificate, and UCI options for retention limits, the backup directory and the feed-mirror budget (see [Settings reference](#settings-reference)). After a change, run `uci commit uniwrt && /etc/init.d/uniwrt reload`. Your changes survive an upgrade of the package. The same overrides can be put in an optional root-owned `/etc/default/uniwrt` (one `NAME=value` per line, kept by sysupgrade) using the supported `UNIWRT_*` variables from [Settings reference](#settings-reference), such as the retention and size limits, `UNIWRT_BACKUP_DIR`, `UNIWRT_FEEDS_BUDGET_BYTES`, `UNIWRT_MASTER_KEY_FILE`, `UNIWRT_TRUSTED_PROXIES` or `UNIWRT_TLS_NAMES`; options in `/etc/config/uniwrt` take precedence over the same setting, any variable left unset keeps the binary's default, and after editing the file restart the service (`/etc/init.d/uniwrt restart`).

- **Upgrade:** the controller updates itself from the **Updates** page, as anywhere else (see [Updates](updates.md)), or the package manager does: `apk upgrade uniwrt`, or `opkg update && opkg upgrade uniwrt`. The feed holds the last three releases. Whichever is newer runs: a package as new as the release the controller installed replaces it. To leave upgrades to the package manager, set `option self_upgrade 'off'`; a release the controller installed before keeps running until the package catches up.
- **Room:** a self-update needs about 80 MB free in `/opt/uniwrt` (the download, the new binary and a copy of the database, plus 16 MB to spare). With less, the install stops before it changes anything and says how much is missing: free some room, or point `data_dir` at a USB disk (copy `/opt/uniwrt` there first, with the controller stopped).
- **Remove:** `apk del uniwrt` or `opkg remove uniwrt` stops the controller and keeps its data. Delete `/opt/uniwrt` as well to remove the data.

The controller adopts the gateway it runs on in one step: the setup wizard offers it first (*Runs this controller*), and so does the **Devices** page until it is adopted. It logs in over loopback with its own key, so there is no password to type and no host key to compare. If dropbear answers only on one network (its `Interface` or `DirectInterface` option) or on a port from 1024 up, the controller says so; change that in `/etc/config/dropbear` first.

It starts in observe mode, like every device; turn management on from its Config tab. Over loopback the controller always reaches its own router, so each apply that changes the gateway proves your LAN still works: it logs in to your other adopted devices again, or, with none, pings your browser's address or another host on the LAN that answered before the change, and rolls back if nothing answers. With no access point adopted and nothing on the LAN answering pings, the review refuses the change and says so. Restarting the gateway works from the controller too: the controller stops with it, and when both are back it finishes the restart (the page reconnects by itself). Restoring one of the gateway's backups proves the LAN the same way an apply does. Upgrading its firmware works from the controller too, alone or last in a rollout: the controller stops for the flash (the page loses its connection for several minutes), and when the gateway is back on its new firmware it starts again, puts its own package back from the feed if the image lacks it (the gateway needs internet then), and finishes the upgrade. It checks first that sysupgrade keeps its files: with a data directory other than `/opt/uniwrt`, add its `uniwrt.db`, `master.key` and `bin/` files to `/etc/sysupgrade.conf`.

### Upgrade the gateway's firmware by hand

The controller upgrades the gateway it runs on by itself (above). To flash it yourself instead, stop the controller first: sysupgrade copies the controller's database into its backup, and only a stopped controller leaves it whole.

- **With sysupgrade:**

  ```sh
  /etc/init.d/uniwrt stop
  sysupgrade /tmp/<image>.bin
  ```

- **With owut** (an image with your packages, built by ASU): no OpenWrt feed carries `uniwrt`, so leave it out of the build. The controller stays stopped while ASU builds the image, a few minutes.

  ```sh
  /etc/init.d/uniwrt stop
  owut upgrade --remove uniwrt
  ```

If either stops before it flashes, start the controller again: `/etc/init.d/uniwrt start`.

sysupgrade keeps the controller's program, settings and data (including the launcher's state, staged releases and rollback snapshot while a trial is pending), and the feed's key and line, so the controller starts again with the new firmware. Then put its package back, so that the package manager knows it again and upgrades it:

- 25.12: `apk update && apk add uniwrt`
- 24.10: `opkg update && opkg install --force-overwrite uniwrt` (without `--force-overwrite`, opkg won't write over the kept files)

Moving from 24.10 to 25.12, add the feed for apk first, as in [Add the feed and install](#add-the-feed-and-install). sysupgrade's backup sits in RAM and holds the controller's database and program (about 40 MB each): `df -h /tmp` should show room for the image and half of what `sysupgrade -l` lists.

## Create the admin account

uniwrt has no default password. A controller that starts with no users opens a setup window for 10 minutes. Its log says so: `no users yet: create the admin in the web UI within 10 minutes`.

1. Open `https://<host>:8443`. Your browser warns about the certificate until you [trust the local CA](#trust-the-controllers-certificate); you can continue past the warning this once.
2. On **Create the admin account**, keep or change the **Username** (`admin` by default).
3. Type a **Password** of at least 12 characters, and type it again in **Confirm password**. A long passphrase works best.
4. Click **Create account**. You are signed in, and the first-run wizard starts. [Getting started](getting-started.md) continues from there.

The form shows how many minutes setup stays open. If the window closes first, you see **Setup is closed**: restart the controller (`docker restart uniwrt`), then click **Check again**. The window exists so that nobody else on your network can claim a forgotten controller.

Moving from another controller? Under the form, **Moving a controller? Restore a backup instead.** restores a backup in place of creating an account. See [Backups](settings.md#backups).

## Trust the controller's certificate

On its first start the controller creates its own small certificate authority (the local CA) and uses it to issue its HTTPS certificate. Browsers don't know this CA, so they warn until you trust it on each device you use. Once you do, the warnings are gone for good, and the certificate renews itself.

The CA is limited: it can sign only local names (`localhost`, and names under `lan`, `home.arpa`, `local` and `internal`), private and link-local addresses, and the names configured on the first start. A device that trusts it can't be fooled about any other site, even by someone who stole the CA's key. The controller also replaces the CA and certificate when the CA's validity is empty or over, or it has less than enough lifetime left to issue a usable certificate; the log then says clients must download and trust `/api/v1/tls/ca.crt` again. If the controller starts with its clock before the CA's validity (for example a router without a battery-backed clock, booted before NTP), it keeps the stored CA and certificate and logs a warning until the clock steps.

### Download and check the CA

1. Download it: on the sign-in page, select **Trust this controller's certificate**, then **Download the CA**. Once signed in, **Settings** › **Site** › **HTTPS certificate** has **Download the CA** too. The file is also at `https://<host>:8443/api/v1/tls/ca.crt`.
2. Compare its SHA-256 fingerprint with the one the controller shows. Both places above show it (**CA fingerprint (SHA-256)** in Settings, with the names the certificate covers and when it expires). The log line `HTTPS certificate` at each start shows it as `ca_sha256`, and `https://<host>:8443/api/v1/tls` shows it too.
3. On a computer, `openssl x509 -in ca.crt -noout -fingerprint -sha256` prints the fingerprint in the same format.

### Install it on your devices

Import `ca.crt` as a trusted root (CA) certificate:

- Windows: open the file, choose Install Certificate, and put it in Trusted Root Certification Authorities.
- macOS: add it to the System keychain in Keychain Access, then set it to Always Trust.
- iPhone and iPad: open the file to install the profile, then turn on full trust for it under Settings, General, About, Certificate Trust Settings.
- Android: install it as a CA certificate under the security settings.
- Linux: add it to the system store (for example `/usr/local/share/ca-certificates/`, then `update-ca-certificates`). Firefox keeps its own store: import it under its certificate settings.

### Names the certificate covers

The certificate covers `localhost`, `uniwrt.lan`, the host's name and `<host name>.lan`, the loopback addresses, the HTTPS listen address, and the host's private addresses. It is checked once a day and reissued when the host's addresses change, 30 days before it expires, or at a restart.

For any other name or address that you type in the browser, add it with `UNIWRT_TLS_NAMES` (comma-separated, no wildcards). Do this before the first start: the CA is created then, and it can't sign other names later. Names under `lan`, `home.arpa`, `local` or `internal` and private addresses work at any time. A name the CA can't sign is left out of the certificate, with a warning in the log.

> [!TIP]
> If your gateway's DNS knows the host (OpenWrt's local domain is `lan`), open the controller as `https://<host name>.lan:8443`. That name keeps working when the network is renumbered.

## The master key

Secrets (device root passwords, the controller's SSH key, Wi-Fi passphrases, VPN keys, notification credentials) are stored encrypted. The key that opens them is created on the first start in `<data dir>/master.key`. The log says `generated the vault's master key; back it up apart from the database`.

- Back up `master.key` separately from the data. Without it, the secrets are lost, and the controller refuses to start with a database whose secrets it can't open.
- To keep the key out of the data volume, so that a copy of the volume alone opens nothing, put it in a file elsewhere and point `UNIWRT_MASTER_KEY_FILE` (or `--master-key-file`) at it, for example a Docker secret at `/run/secrets/master.key`.
- The key is 64 hexadecimal digits. To make one yourself: `openssl rand -hex 32 > master.key`, then `chmod 600 master.key`.
- `UNIWRT_MASTER_KEY` can hold the key itself. Prefer the file: anyone with access to Docker can read a container's environment with `docker inspect`.

If the file is missing on a start, a new key is created only while nothing is stored under the old one. Otherwise the start fails with `the master key … is missing`: put the file back, or set `UNIWRT_MASTER_KEY`.

## Backups

Once an admin sets a backup passphrase, the controller backs itself up every night into `<data dir>/backups` and keeps the newest 7. Each file (`uniwrt-backup-….tar.gz.age`) is encrypted with the passphrase and holds the database and the master key, so it alone restores everything. Set the passphrase, take, download and restore backups under [Settings, Backups](settings.md#backups).

- To copy each backup off the host (to a NAS mount, say), add another volume and set `UNIWRT_BACKUP_DIR`, for example `-v /mnt/nas/uniwrt:/backups -e UNIWRT_BACKUP_DIR=/backups`. The last 7 are kept there too.
- To restore from the command line, run `uniwrt restore FILE` with the same data directory and master-key setting (`--master-key-file` / `UNIWRT_MASTER_KEY_FILE` or `UNIWRT_MASTER_KEY` when the controller uses one; otherwise `<data dir>/master.key`), then start the controller: the next start puts the backup in place. The passphrase comes from `UNIWRT_BACKUP_PASSPHRASE` or is asked for. With Docker, while the controller is stopped:

```sh
docker run --rm -i -v uniwrt-data:/data -v "$PWD":/in:ro \
  ghcr.io/robertzas/uniwrt:latest restore /in/uniwrt-backup-<time>.tar.gz.age
```

A restore keeps what it replaces in `<data dir>/restore/previous` until the next restore; an interrupted restore is completed or safely retried at the next start, and the previous database and key stay until the restored one is in place.

## Behind a reverse proxy

A reverse proxy that terminates TLS (Caddy, nginx, Traefik) should forward to the HTTP port, 8080, not to 8443.

1. Point the proxy at `http://<host>:8080`. Let it pass WebSocket upgrades: the live views and the terminal use them.
2. Have it send `X-Forwarded-For`, `X-Forwarded-Proto` (`https`) and `X-Forwarded-Host` (or the original `Host`).
3. Start the controller with the proxy's address in `UNIWRT_TRUSTED_PROXIES`, as networks, comma-separated: `-e UNIWRT_TRUSTED_PROXIES=127.0.0.1/32`, or `172.16.0.0/12` for a proxy in another container.

Only requests from those networks reach the application over plain HTTP; everyone else is redirected to HTTPS. The forwarded headers count only from them, so sign-in limits and the audit log see the real client.

## Settings reference

Every flag of `uniwrt serve` has an environment variable. Lists are comma-separated.

| Flag | Environment variable | Default | What it does |
|---|---|---|---|
| `--https-listen` | `UNIWRT_HTTPS_LISTEN` | `0.0.0.0:8443` | Address and port of the web UI and API. |
| `--http-listen` | `UNIWRT_HTTP_LISTEN` | `0.0.0.0:8080` | Address and port of plain HTTP (redirects, health check, trusted proxies). |
| `--tls-names` | `UNIWRT_TLS_NAMES` | none | More DNS names and IP addresses for the certificate. Set before the first start. |
| `--trusted-proxies` | `UNIWRT_TRUSTED_PROXIES` | none | Networks of reverse proxies that forward to the HTTP port. |
| `--syslog-listen` | `UNIWRT_SYSLOG_LISTEN` | `0.0.0.0:5514` | The syslog receiver (UDP and TCP), or `off`. |
| `--iperf3-listen` | `UNIWRT_IPERF3_LISTEN` | `[::]:5201` | The iperf3 server for throughput tests with the controller, or `off`. Port `0` picks a free port for each test. |
| `--asu-url` | `UNIWRT_ASU_URL` | `https://sysupgrade.openwrt.org` | The Attended Sysupgrade service that builds images for new devices, or `off`. Nothing secret is sent to it. |
| `--data-dir` | `UNIWRT_DATA_DIR` | `./data` (`/data` in the image) | Database, keys, backups, firmware and package cache. |
| `--backup-dir` | `UNIWRT_BACKUP_DIR` | none | Another directory each controller backup is copied to. |
| `--master-key-file` | `UNIWRT_MASTER_KEY_FILE` | `<data dir>/master.key` | Where the master key file is. |
| none | `UNIWRT_MASTER_KEY` | none | The master key itself (64 hex digits), instead of the file. |
| `--self-upgrade` | `UNIWRT_SELF_UPGRADE` | `on` | Whether the controller may update itself. `off` when a package manager owns the binary. |
| `--log` | `UNIWRT_LOG` | `info` | Log level, for example `debug` or `info,uniwrt=debug`. Logs go to standard error (`docker logs uniwrt`). |
| `--log-retention-days` | `UNIWRT_LOG_RETENTION_DAYS` | `14` | Days of logs kept (1–3650). |
| `--log-max-bytes` | `UNIWRT_LOG_MAX_BYTES` | `1GiB` | Estimated byte cap of stored logs (`512MiB`, `1GiB`, or bytes). |
| `--event-retention-days` | `UNIWRT_EVENT_RETENTION_DAYS` | `60` | Days events are kept (1–3650). |
| `--event-max-events` | `UNIWRT_EVENT_MAX_EVENTS` | `200000` | Most events kept. |
| `--metrics-raw-hours` | `UNIWRT_METRICS_RAW_HOURS` | `48` | Hours of raw metric windows kept. |
| `--metrics-minute-days` | `UNIWRT_METRICS_MINUTE_DAYS` | `14` | Days of minute-resolution metric rollups kept. |
| `--metrics-hour-days` | `UNIWRT_METRICS_HOUR_DAYS` | `400` | Days of hourly metric rollups kept. |
| `--client-retention-days` | `UNIWRT_CLIENT_RETENTION_DAYS` | `30` | Days a client record or session is kept after it was last seen. |
| `--demo` | `UNIWRT_DEMO` | off | [Demo mode](#try-the-demo). |
| `--demo-seed` | `UNIWRT_DEMO_SEED` | fixed | The demo's seed: the same seed gives the same fleet. |
| `--demo-access-points` | `UNIWRT_DEMO_ACCESS_POINTS` | 3 | Access points in the demo (1 to 250). |
| `--demo-clients` | `UNIWRT_DEMO_CLIENTS` | 30 | Clients in the demo (0 to 10,000; 12 with `--demo-factory`). |
| `--demo-factory` | `UNIWRT_DEMO_FACTORY` | off | The demo as a brand-new network. |

`UNIWRT_FEEDS_BUDGET_BYTES` sets the feed mirror's total budget for all kept packages, whole-feed ones included (3 GiB by default; a byte count or a binary suffix such as `512MiB` or `2GiB`); raise it to keep a whole set over 3 GiB or several sets. When running the binary or container, `UNIWRT_DB_CHECK` chooses the startup database check (`quick` by default, `full`, or `off`). `UNIWRT_BACKUP_PASSPHRASE` gives `uniwrt restore` its passphrase. `TOKIO_WORKER_THREADS` overrides the number of worker threads (one per core, at most 4).

On a small controller host (such as a 256 MB OpenWrt gateway, the minimum, or a small server), keep less history with, for example:

```sh
UNIWRT_LOG_RETENTION_DAYS=3 UNIWRT_LOG_MAX_BYTES=256MiB \
UNIWRT_EVENT_RETENTION_DAYS=14 UNIWRT_EVENT_MAX_EVENTS=50000 \
UNIWRT_METRICS_RAW_HOURS=24 UNIWRT_METRICS_MINUTE_DAYS=7 UNIWRT_METRICS_HOUR_DAYS=90 \
UNIWRT_CLIENT_RETENTION_DAYS=14 ./uniwrt serve --data-dir /opt/uniwrt
```

With Docker, pass the same values as `-e NAME=value`. On the OpenWrt gateway package, uncomment the matching options in `/etc/config/uniwrt` (`log_retention_days`, `log_max_bytes`, `event_retention_days`, `event_max_events`, `metrics_raw_hours`, `metrics_minute_days`, `metrics_hour_days`, `client_retention_days`, `backup_dir`, `feeds_budget_bytes`) and run `uci commit uniwrt && /etc/init.d/uniwrt reload`, or put the matching supported `UNIWRT_*` variables in an optional `/etc/default/uniwrt` (one `NAME=value` per line; UCI options take precedence, and unset variables keep the binary's defaults) and restart the service (`/etc/init.d/uniwrt restart`). For example, with `/etc/default/uniwrt`:

```sh
cat >/etc/default/uniwrt <<'EOF'
UNIWRT_LOG_RETENTION_DAYS=3
UNIWRT_LOG_MAX_BYTES=256MiB
UNIWRT_EVENT_RETENTION_DAYS=14
UNIWRT_EVENT_MAX_EVENTS=50000
UNIWRT_METRICS_RAW_HOURS=24
UNIWRT_METRICS_MINUTE_DAYS=7
UNIWRT_METRICS_HOUR_DAYS=90
UNIWRT_CLIENT_RETENTION_DAYS=14
EOF
chmod 600 /etc/default/uniwrt
/etc/init.d/uniwrt restart
```

The controller watches its data directory's free space every minute and, when less than 100 MiB or less than 10 % of the filesystem is free, raises an event, **The controller is running out of disk space**, and the built-in **Controller storage nearly full** alert. It records **The controller has disk space again** when space returns. Low space is a warning in the health response, not a readiness failure, so Docker and the self-upgrade trial do not treat a serving controller as unhealthy.

### Commands

- `uniwrt serve` (or `uniwrt` alone) runs the controller.
- `uniwrt healthcheck` exits 0 when the controller answers its health check and reports itself ready (`ready` not false, `status` `ok`); a failing store probe, a storage read failure or a dead background task makes it exit 1. Low space is reported as a warning in the health response's `storage` status and does not fail the check. The image's Docker health check runs it.
- `uniwrt version` prints the version and build (`--json` for scripts).
- `uniwrt restore FILE` stages a controller backup for the next start.
- `uniwrt reset-admin [USERNAME]` gives the admin (the only one, or the one named) a random password, prints it once and ends their sessions. Run it on the controller's host beside a running controller (`docker exec uniwrt /uniwrt reset-admin`); it opens the database without a restart and refuses (with an error) a `--data-dir` (`UNIWRT_DATA_DIR`) that doesn't hold one.

## Try the demo

Demo mode simulates a gateway, 3 mesh access points and 30 clients that roam, come and go, and now and then restart an access point. It never touches your real data: it keeps its own database in a temporary directory and deletes it at exit.

```sh
docker run --rm -p 8443:8443 -e UNIWRT_DEMO=1 ghcr.io/robertzas/uniwrt:latest
```

With the binary: `uniwrt serve --demo`.

- Sign in as `demo`, password `demo`.
- The last access point waits under **Devices** for you to adopt it; its root password is `demo`. A factory-default access point also shows up on the gateway's adoption port a little after the start.
- `--demo-factory` (`-e UNIWRT_DEMO_FACTORY=1`) simulates a factory-default router alone, with no user. Create the admin, and the first-run wizard sets the router up as on a new network.
- The demo's syslog receiver is off unless you set `--syslog-listen`, and it never updates itself.

## Verify a release

Every image is signed with cosign (keyless) and carries SBOM and provenance attestations; its digest is recorded in the release notes, and the tags are assigned only after the release succeeds. Verify it with cosign v3 or later (v2 reports "no signatures found"):

```sh
cosign verify ghcr.io/robertzas/uniwrt:<version> \
  --certificate-identity https://github.com/robertzas/uniwrt/.github/workflows/ci.yml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Every tarball, OpenWrt package and SBOM has a build provenance attestation and a line in `SHA256SUMS` (which is attested too):

```sh
gh attestation verify uniwrt-<version>-<target>.tar.gz --repo robertzas/uniwrt \
  --signer-workflow robertzas/uniwrt/.github/workflows/ci.yml --source-ref refs/heads/main
sha256sum -c --ignore-missing SHA256SUMS
```

The OpenWrt packages are release files too (`uniwrt-<version>-openwrt-<family>.apk` and `.ipk`) for all three CPU families and both formats, with the same attestation and checksums. Installed from the feed, they are checked against its signed index. The release assets also include `SBOM-ui.spdx.json` and `SBOM-openwrt-packages.spdx.json`.

## Uninstall or start over

Before you remove the controller, decide what happens to your routers. They keep running with the last configuration it applied, but they also keep its SSH key, and a device that had no root password at adoption has a random one that only the controller's vault knows.

1. For each device you want to keep using without uniwrt, open it under **Devices**, then its **Config** tab, and click **Decommission…** on the **Replace or remove** card. uniwrt removes itself from the device; note down the root password it shows first, or tick **Also reset it to its defaults**.
2. Stop and remove the container: `docker rm -f uniwrt`.
3. Delete its data: `docker volume rm uniwrt-data` (or the host directory). This deletes the database, the master key and the backups in it, for good.

To start over with an empty controller instead, do steps 2 and 3, then [run the container](#run-the-container) again. A new controller can adopt devices again only with their current root passwords, so reset them or note the passwords first. Keep a [backup](#backups) if you might want the old state back.
