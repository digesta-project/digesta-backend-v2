# Contributing

## Propose a change

For documentation, fixes and compatible additions, describe the problem, the
intended outcome and how to check it in an issue or the PR. Keep changes small
enough to review on their own, and state any compatibility or data impact.

A new feature or a changed business rule starts as a GitHub issue with its
scope, requirements, acceptance criteria and open questions, and the owner
approves it there. Progress and decisions stay in that issue and its PRs. The
repository documents what the code is and does, next to the code; change that
documentation in the PR that changes the behavior.

## Keep the boundaries

The API owns identity, content and notifications in PostgreSQL; the contracts
on the fork of Kreivo own business facts. Frontends use only the public API.
Read [the architecture](docs/architecture.md) before moving these boundaries.

Keep money in exact integers, operations idempotent and ordered per account,
and wire and storage formats compatible. Bound concurrency, retries and
payloads. Use safe Rust, propagate errors and observe background tasks; do not
block Tokio. Keep relevant tests when refactoring, and test behavior rather
than implementation. Add infrastructure or abstractions only for an actual
requirement. For dependencies, follow [security](docs/security.md#dependencies).

## Verify

For native development use Rust 1.96.1, [just](https://github.com/casey/just)
(`cargo install just --locked --version 1.59.0`, the version CI uses), Python 3
and the PostgreSQL server tools `initdb`, `pg_ctl` and `psql` on `PATH` (on
Debian/Ubuntu, the `postgresql` package's versioned `bin` directory), as a
non-root user. `just` lists the commands.

```sh
just setup
just check
```

`check` runs formatting, strict Clippy, the workspace tests, doctests and the
build. `tools/test_postgres.py` starts a disposable PostgreSQL for the
tests; `TEST_ADAPTER_DATABASE_URL` can name an existing **test** database
instead, where tests create their own schemas and leave them. Drop that
database every few runs: thousands of schemas fill PostgreSQL's shared memory,
and a backend then crashes (#106). When `/tmp` is in memory, keep
`TMPDIR` and Cargo's target directory on disk.

### On a fork of Kreivo

The checks of the API on a fork need a snapshot of Kreivo, about 25 MB, which
is not in the repository; without one those tests are ignored. CI downloads
the one its `verify.yml` names and checks its SHA-256:

```sh
gh release download kreivo-snapshot-41144847 --pattern kreivo-41144847.snap
just fork kreivo-41144847.snap
```

It brings a copy of the snapshot's clock to today with the `catch_up` example
of `kreivo` (16 to 24 seconds per day of age), runs the fork tests of `kreivo`,
`chain-provider` and `api`, and runs the end-to-end scenarios twice, as they
are and with `KREIVO_COMMUNITY=4242`, then the dispute scenario once more with
`KREIVO_COMMUNITY_GOVERNANCE=true`. `--scenario` picks scenarios to run. The scenarios start their own PostgreSQL
and API and cover the marketplace's flows, seeding the development accounts, a
passkey login after a restart (with the `soft_passkey` example of `api`, which
the fork tests build), and a command whose save fails, after which the API
exits and starts again. They are API checks, not browser checks. The checks
build in release mode: the fork interprets Kreivo's runtime.

`just e2e <snapshot>` runs only the scenarios; give it a snapshot brought to
today, or every start of the API catches up first.

Replace the snapshot after a runtime upgrade of Kreivo, or when catching up
gets slow (about monthly): make one with the `fork_snapshot` example of
[sube](https://github.com/virto-network/virto-sdk/tree/main/crates/sube),
attach it to a release whose tag does not match `v*.*.*`, and update the tag,
file name and digest in `verify.yml`, here and in
[operations](docs/operations.md#run-with-compose).

### Dependencies and containers

```sh
just setup security   # cargo-deny and cargo-audit, at the versions CI uses
just dependencies     # cargo deny and cargo audit
just containers       # Compose and gateway checks, then the API image
python3 tools/check_compose.py --config-only   # Compose rendering only, no Docker daemon
```

The container check needs a Docker daemon, reads no secrets and publishes
nothing; CI does not run it.

### CI

[Verify](.github/workflows/verify.yml) runs `just check`, `just dependencies`
and `just fork` for
pull requests and pushes to `master`, and is the verification step of
[Release](.github/workflows/release.yml). Actions are pinned by commit,
checkout credentials are not kept, and jobs have read-only access.

## Review and approval

Explain the change, why it is needed, its compatibility impact and what you
ran: put commands and results in the PR, including checks that failed or could
not run. A command listed is not evidence that it passed.

The owner approves destructive data changes, public breaking changes,
authentication and authorization policy changes, new unsafe, native or
cryptographic dependencies, releases and deployments. Approving a PR does not
approve a release or a deployment.

Never put secrets in source, issues, logs or reports; see
[security](docs/security.md#secrets). Write for the person using or reviewing
the change: familiar words, no repetition, and comments that explain
invariants and trade-offs.
