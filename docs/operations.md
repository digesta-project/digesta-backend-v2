# Operations

How to run the backend locally, seed it, keep its data and publish its image.
Nothing here is a production deployment: there is no production database
topology, key management, monitoring or recovery policy yet.

## Run with Compose

Compose runs PostgreSQL, the API on a fork of Kreivo and an nginx gateway. The
gateway publishes only `127.0.0.1:8088` and serves `/api/`; it answers 404
elsewhere and blocks `/health`, `/ready` and `/internal`. A frontend runs
separately (see [A frontend](#a-frontend)).

Use Linux, Docker Compose 2.24.4 or newer and a Docker daemon your user can
reach. The API image builds its own toolchain. Getting the snapshot of Kreivo
(about 25 MB) needs `gh`, Python 3 and Rust 1.96.1 on the host; the snapshot's
release is named in [Contributing](../CONTRIBUTING.md#on-a-fork-of-kreivo).
Shortly before the first start, bring the snapshot's clock to today with the
`catch_up` example of `kreivo`. The API also needs two secrets:

```sh
export LOCAL_UID="$(id -u)" LOCAL_GID="$(id -g)"
export DIGESTA_LOCAL_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/digesta-local"   # private, persistent, outside the repository
install -d -m 700 "$DIGESTA_LOCAL_DIR" "$DIGESTA_LOCAL_DIR/secrets" "$DIGESTA_LOCAL_DIR/data/chain"
gh release download kreivo-snapshot-41144847 --pattern kreivo-41144847.snap --dir "$DIGESTA_LOCAL_DIR"
cargo run -p kreivo --all-features --release --locked --example catch_up -- \
  "$DIGESTA_LOCAL_DIR/kreivo-41144847.snap" "$DIGESTA_LOCAL_DIR/kreivo.snap"
export KREIVO_SNAPSHOT="$DIGESTA_LOCAL_DIR/kreivo.snap"
# noclobber: a second run fails instead of replacing the secrets, which would lock every account.
(umask 077; set -C
 python3 -c 'import secrets; print(secrets.token_urlsafe(24))' > "$DIGESTA_LOCAL_DIR/secrets/bootstrap-admin-password"
 python3 -c 'import secrets; print(secrets.token_hex(32))' > "$DIGESTA_LOCAL_DIR/secrets/derivation-secret")
docker compose -f tools/compose.yaml up --build -d --wait   # or: just up
```

Never generate new secrets over an existing environment, and never put these
files in the repository or a build context. `LOCAL_UID` and `LOCAL_GID` must
own the secrets and `data/chain`; the API does not run as root.

The API answers under `http://localhost:8088/api/`, for example
<http://localhost:8088/api/openapi.json>. The administrator is `admin`, with
the password in `secrets/bootstrap-admin-password`; type it into a frontend's
login form, and never paste it into logs, issues or chat.

Each start brings the fork's clock to today, at 16 to 24 seconds per day it is
behind. The first start forks `KREIVO_SNAPSHOT` and deploys the contracts;
later starts resume the fork saved under `data/chain`. A start must finish
within the health check's 600 seconds, so make a new caught-up copy when yours
is more than about three weeks behind. The snapshot file must stay at
`KREIVO_SNAPSHOT` even when the API resumes from `data/chain`.

- **Keep the three together.** The PostgreSQL volume `adapter-postgres-data`,
  `data/chain` and the derivation secret describe one marketplace, and so do
  `KREIVO_COMMUNITY` (4242 unless set) and `KREIVO_COMMUNITY_GOVERNANCE`. Losing the secret locks every account;
  resetting one store without the others leaves an API that refuses to start
  or accounts that cannot log in. For a fresh environment, use a new directory
  **and** remove the volume (`docker compose -f tools/compose.yaml down -v`),
  or choose another project name than `digesta-kreivo-local` with `-p`.
- **Sessions last 15 minutes** and end when the API restarts.
- **The networks:** `edge` (gateway, API) and `backend` (API, PostgreSQL),
  which is internal; PostgreSQL publishes no port. The API and the gateway run
  without root, with read-only root filesystems; the API sees only the secret
  files it needs.
- **The database password** is a local-only default. If you set
  `ADAPTER_POSTGRES_PASSWORD`, set `ADAPTER_DATABASE_URL` with the same
  password.

`docker compose -f tools/compose.yaml down` (`just down`) stops the stack and keeps the
volume and `data/chain`. `ps`, `logs --tail=100` and `exec gateway nginx -t`
inspect it. Image tags are local development tags, not release digests.

### A frontend

A frontend is built and served on its own and uses the
[documented API](../crates/protocol/API.md). By default Compose allows a
frontend at `http://localhost:5173` (Vite's development server) and accepts
passkeys made on that page. For another origin, set its **exact** value and
recreate the API:

```sh
export ALLOWED_ORIGINS=http://localhost:3000 WEBAUTHN_ORIGIN=http://localhost:3000
docker compose -f tools/compose.yaml up -d --no-deps api
```

`ALLOWED_ORIGINS` takes a comma-separated list; passkeys work only on the page
at `WEBAUTHN_ORIGIN`, whose host must be `WEBAUTHN_RP_ID` (`localhost` by
default), and a non-local origin must use HTTPS. `http://127.0.0.1:5173` is a different origin from
`http://localhost:5173`. A page on `localhost` and the API on `localhost:8088`
are the same site, so the session cookie works over local HTTP; unrelated
sites need their own TLS and cookie policy. Use credentialed requests and the
session's CSRF token; wildcard credentialed CORS is not supported.

A top-up's checkout is a page of the API, which the browser opens at
`PUBLIC_BASE_URL`: the gateway, `http://localhost:8088`, by default. When the
browser reaches the API at another origin, set `PUBLIC_BASE_URL` to it. Compose
allows it beside `ALLOWED_ORIGINS`, so it must be an exact origin too: with a
path or a trailing slash the API does not start.

## Development accounts

These disposable accounts are for local development only. Each starts with at
least 1000 simulated payment units. Workers have 40 hours a week, every seeded
skill and every non-coordinator role; coordinators also have coordinator
eligibility and mode. Their passwords are not secrets.

| View | Usernames | Password |
|---|---|---|
| Worker | `worker1` … `worker10` | `Worker <n> 1234!` |
| Coordinator | `coordinator1` … `coordinator3` | `Coordinator <n> 1234!` |
| Client | `client1` … `client3` | `Client <n> 1234!` |

The display name is the password without ` 1234!`, for example `Worker 1`.
Create or check them through the API once the stack is up:

```sh
python3 tools/seed-dev-users.py --base-url http://localhost:8088 \
  --admin-password-file "$DIGESTA_LOCAL_DIR/secrets/bootstrap-admin-password"
```

The script reuses existing accounts, checks their profiles and modes, and tops
up balances below 1000 units at the fake payment provider. It never resets a
database. Its requests carry `Origin: http://localhost:5173`; pass `--origin`
when the API allows another.

## When something goes wrong

- **Startup fails:** check file permissions, data directory ownership, the
  environment variables, the snapshot path and the health checks. The API
  refuses a fork and a database that do not belong together, a saved fork
  started with another `KREIVO_COMMUNITY`, another `KREIVO_COMMUNITY_GOVERNANCE`
  or other bundles, and a snapshot that
  is not Kreivo's (see [chain-provider](../crates/chain-provider/README.md#what-it-does)).
- **An operation stays `OutcomeUnknown`:** the API is sending the same call
  again until it gets a receipt or a refusal, and later work for that account
  waits. With `provider_instance_changed` it stays unresolved, because the fork
  and the database no longer belong together. Do not create another operation
  or edit nonce and receipt rows by hand.
- **The log says "the provider stopped":** the fork may hold a write it did not
  save. The API exits and its restart resumes the last save. If it keeps
  stopping, fix the data directory: a full or read-only volume stops every
  command. The restart ends every session; an operation whose session ended is
  rejected rather than run.
- **A damaged data directory or database:** restore both from the same backup,
  with the original secrets. SSE clients resume from their notification cursor.

## Backup and recovery

A recoverable environment is the PostgreSQL database, the data directory
(`KREIVO_DATA_DIR`: the fork, the chain provider's records and the onboarding
key) and the derivation secret, together. Names, project text, proposals and
task content live only in PostgreSQL; the fork cannot rebuild them. Keep the
snapshot file too, or download the pinned release again.

To back up, stop writes and the API, dump PostgreSQL or copy its stopped
volume, and copy the data directory and secrets to protected storage. Files
copied from a running API, or `DIGESTA_LOCAL_DIR` alone, are not a backup.
Restore the matching stores and configuration before restarting. Restoring
only one store leaves an API that refuses to start or accounts that cannot log
in. There is no RPO, RTO, retention, encryption or restore drill, and the
derivation secret cannot be rotated.

## Logs and health

`/health` and `/ready` are probes on the API's own port; the gateway does not
expose them. Operations and their receipts report progress through the API:
correlate failures by operation ID and provider instance ID. The gateway's
access log omits query strings and bodies. Never log seeds, the derivation
secret, passwords, cookies or signing payloads; the end-to-end scenarios scan
the API's log and responses for the secrets they generate. There are no
metrics, dashboards or alerts.

## Releases

Pushing a tag that matches `v*.*.*` runs
[`release.yml`](../.github/workflows/release.yml):

1. **verify** runs the shared Verify workflow on the tagged commit, which must
   belong to `master`.
2. **publish** builds the `api` target of `tools/Dockerfile` and pushes
   `ghcr.io/<repository-owner>/digesta-api`, only if verify passed. The
   workflow's `GITHUB_TOKEN` pushes it; a new package is private.

`v1.4.2` gets the tags `1.4.2`, `1.4`, `1` (not for `v0.x`) and `latest`; a
prerelease such as `v1.5.0-rc.1` gets only its exact tag. Pin the exact tag or
the digest to deploy. Images carry `io.containers.autoupdate=registry`, so a
Podman Quadlet unit that names a moving tag can follow updates with
`podman auto-update`.

Publishing a release and deploying it each need the owner's approval. A
production release still needs a versioning and compatibility policy, signed
images, SBOMs and supply-chain evidence, TLS and a recovery policy.
