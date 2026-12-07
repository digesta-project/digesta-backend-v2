# Digesta backend

A marketplace backend for clients, coordinators and workers to plan projects,
reserve team capacity, deliver milestones and settle payments. Deployments can
choose DAO branding, currency display and terminology through `GET /api/platform`;
the bundled profile is Digesta for software projects.

Local development needs no parachain network. The API runs the canonical ink!
v5 contracts on an in-process fork of Kreivo, with the real Kreivo runtime,
pallet-pass accounts and a simulated payment asset. It does not submit
transactions to live Kreivo. See [current capabilities and limits](docs/status.md).

## Run

Use Linux, Docker Compose 2.24.4 or newer, and a running Docker daemon. Images build
their own toolchains. Follow the [Compose startup steps](infra/README.md#start) to
generate private development secrets and start PostgreSQL and the API on a fork
of Kreivo. They need a snapshot of Kreivo, about 25 MB, which they download
with `gh` and bring to today with Rust 1.96.1 on the host. The API answers under
**http://localhost:8088/api/** (for example `/api/openapi.json`); a frontend runs separately and calls it. The
guide covers login, persistent data and shutdown.

[Development accounts and seeding](docs/operations/local-development.md#local-development-accounts)
provide disposable clients, coordinators and workers.
[Walk through the marketplace](docs/marketplace.md) for the complete workflow.
Keep a running environment's state and secrets together when updating it; see
[environment compatibility](docs/project/digesta-rename.md).

## How it fits together

```mermaid
flowchart LR
    Browser[Frontend] --> Gateway[Nginx]
    Gateway --> Adapter[api: REST and SSE]
    Adapter --> PG[(PostgreSQL)]
    Adapter --> Fork[fork of Kreivo: contracts]
    Fork --> State[(Fork state)]
```

The API owns identity, content, task progress and notifications in PostgreSQL.
The contracts on the fork own enforceable facts: permissions, exact money,
capacity, lifecycle, task IDs and assignees. Users are pallet-pass accounts; the
API keeps a session key per account, in memory. Frontends only use the API. Read
[the architecture](docs/architecture.md) for transaction, content, notification
and recovery boundaries.

| Path | What to read |
|---|---|
| [api](services/api/README.md) | Public API, identity, content and operation reconciliation |
| [protocol](crates/protocol/README.md) | API types, signed commands and validated values |
| [chain-provider](crates/chain-provider/README.md) | The contracts on a fork of Kreivo, in the API's process |
| [kreivo](crates/kreivo/README.md) | Kreivo client: contract calls, pass accounts, sessions and the fork |
| [bundles](bundles/README.md) | The pinned Dao and Project contract bundles |
| [bloque](crates/bloque-rs/README.md) | Standalone unofficial Bloque client; not an active backend integration |
| `infra/` | Compose, images, gateway and preview deployment tooling |

The contracts' [source](https://github.com/digesta-project/contracts) contains Dao,
Calendar and Project; [bundles](bundles/README.md) names the commit and how to
rebuild them.

## Integrate a frontend

- [HTTP contract and examples](crates/protocol/API.md)
- [OpenAPI](contracts/openapi.json), also served at `/api/openapi.json`
- [DAO profile configuration](services/api/README.md#public-platform-profile)
- [Frontend setup](infra/README.md#a-frontend)

Sessions use an HttpOnly cookie. Authenticated mutations require `X-CSRF-Token`;
retryable operations use `Idempotency-Key`. Business writes return an operation
reference. Poll it and require exactly one confirmed result, `receipt` or
`taskResult`, before showing completion. SSE notifications do not mark themselves
read.

## Verify and review

For native development use Rust **1.96.1**, Python 3 and PostgreSQL server tools
`initdb`, `pg_ctl` and `psql` on `PATH`, then run as a non-root user:

```sh
bash scripts/install-dev-tools.sh
bash scripts/verify.sh app
```

This runs the Rust checks and tests against disposable PostgreSQL. The
[verification guide](ci/README.md) also covers the checks on a fork of Kreivo
and the end-to-end scenarios, dependency policy and containers. Use on-disk
`TMPDIR` and Cargo output directories when `/tmp` is RAM-backed.

Features and their requirements are planned in [GitHub issues](https://github.com/digesta-project/digesta-backend-v2/issues); the repository documents what the code does.
[Contributing](CONTRIBUTING.md) describes changes and review.
[Recovery](docs/operations/disaster-recovery.md) and [security findings](docs/security/supply-chain.md) cover operational limits.
Record commands, results and tested revisions in PRs; historical development notes
remain in Git. Release publication and deployment require explicit approval.
