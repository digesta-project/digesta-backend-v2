# Verification and CI

Run the same application checks locally and in GitHub Actions:

```sh
bash scripts/install-dev-tools.sh
bash scripts/verify.sh app
```

## Prerequisites

- The pinned Rust 1.96.1 toolchain, rustfmt and Clippy. The installer sets up
  those components.
- Python 3 and PostgreSQL server tools `initdb`, `pg_ctl` and `psql` on `PATH`.
  On Debian/Ubuntu, install `postgresql` and add its versioned server bin
  directory (for example `/usr/lib/postgresql/17/bin`) to `PATH`.
- A non-root user able to start local processes and bind loopback test ports.
  Tests use temporary directories; no existing application database or secret
  directory is needed.

Application verification runs formatting, workspace check, strict Clippy,
workspace tests, doctests and workspace build. It uses
Cargo's built-in test runner; Nextest is not a prerequisite.

`scripts/test_postgres.py` starts disposable PostgreSQL for workspace tests and
stops it after the command. An explicit `TEST_ADAPTER_DATABASE_URL` can select an
existing **test** database instead; tests create isolated schemas there. The
end-to-end scenarios always start their own disposable PostgreSQL and the API.
Both helpers remove their temporary data and require local socket access.

## On a fork of Kreivo

The checks of the API on a fork need a snapshot of Kreivo, about 25 MB,
which is not in the repository. Without one their tests are ignored, so
`scripts/verify.sh app` does not run them. Continuous integration runs them in
the `fork` job, on the snapshot attached to the release that `verify.yml`
names, after checking its SHA-256. To run them locally, give the snapshot's
path:

```sh
gh release download kreivo-snapshot-41144847 --pattern kreivo-41144847.snap
export KREIVO_FORK_SNAPSHOT=$PWD/kreivo-41144847.snap
bash scripts/verify.sh fork
```

`scripts/verify.sh fork` brings a copy of the snapshot's clock to today with
the `catch_up` example of `kreivo`, so that each fork it starts does not.
Then it runs the fork tests of `kreivo`, `chain-provider` and `api`, and the
end-to-end scenarios, among them the seeding of the development actors
(`scripts/seed-dev-users.py`), a login with a passkey after a restart of the
API, when the account has no other session, and a command whose save fails,
after which the API exits and the scenario starts it again, twice: as they
are, and with `KREIVO_COMMUNITY=4242`, where every account is in a community
whose usage subscription pays its fees.
The passkey is a software one, the `soft_passkey` example of `api`: Cargo
builds a package's examples with its tests, so the fork tests of `api` leave
it beside the API, under `examples/`.
The checks build in release mode: the fork runs Kreivo's runtime in an
interpreter.

Catching up takes 16 to 24 seconds per day of the snapshot's age, measured on
a laptop; the example prints how long it took. Replace the pinned snapshot
after a runtime upgrade of Kreivo, and when catching up gets slow: about every
month. Make one with the
`fork_snapshot` example of
[sube](https://github.com/virto-network/virto-sdk/tree/main/crates/sube),
attach it to a release with a new tag that does not match `v*.*.*`, and
change the tag, file name and digest in `verify.yml`, and the tag and file
name above, in `infra/README.md` and in
`docs/operations/digesta-backend-preview.md`.

To run only the end-to-end scenarios after building the API and, with its
tests, the software passkey:

```sh
cargo build -p api --release --locked
cargo test -p api --release --locked --no-run
python3 scripts/poc-e2e.py --binaries target/release --kreivo-snapshot "$KREIVO_FORK_SNAPSHOT"
```

These are API checks. Browser behavior and a frontend require a separate
walkthrough.

## Container and gateway checks

With a running Docker daemon accessible to your user:

```sh
bash scripts/verify.sh containers
```

This checks Compose isolation, Nginx routing and SSE transport, then builds the API image as a local `:verification` tag. It publishes nothing and reads no application secrets.
To check Compose rendering alone without a daemon:

```sh
python3 infra/verify.py --config-only
```

See the [Compose guide](../infra/README.md) for the full stack.

## Dependency policy and optional tools

```sh
bash scripts/install-dev-tools.sh --security
bash scripts/verify.sh dependencies
```

The dependency command runs both cargo-deny and cargo-audit and fails if either
fails or is unavailable. The `dependencies` job of Verify runs it. Its exceptions
are explained in [supply-chain status](../docs/security/supply-chain.md).

Coverage (`--coverage`) and nightly/Miri (`--miri`) are opt-in installer choices.
Their installation does not run those checks or establish coverage evidence.

## GitHub Actions and delivery

[Verify](../.github/workflows/verify.yml) runs `scripts/verify.sh app`,
`scripts/verify.sh dependencies` in its `dependencies` job and
`scripts/verify.sh fork` in its `fork` job, for pull requests and pushes to
`master`. It is also the reusable verification job called by [Release](../.github/workflows/release.yml). CI installs native PostgreSQL
server tools and the same pinned Rust toolchain/target; it requires no agent
bootstrap or model credentials. Third-party actions remain SHA-pinned, checkout
credentials are not persisted, and verification has read-only repository access.

Version tags require the tagged commit to belong to `master`. Only after
shared verification succeeds does Release publish the API image; see
[release policy](../docs/operations/release.md).
The container/gateway command is a separate check, not run by Verify.

Record the tested commit, commands, results and limitations when reporting
verification. Signed images, SBOMs and production promotion are not established
by these workflows.
