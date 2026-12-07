# Supply-Chain Security

The workspace commits Cargo.lock and uses locked builds. Dependency selection records are in [poc-baseline.md](https://github.com/digesta-project/digesta-backend-v2/blob/1964a56d88bc31f652af7151841023c6aa53e896/docs/dependencies/poc-baseline.md); detailed package findings are in [the dependency audit](https://github.com/digesta-project/digesta-backend-v2/blob/1964a56d88bc31f652af7151841023c6aa53e896/docs/dependencies/poc-audit-2026-09-10.md).

```sh
cargo deny check
cargo audit
```

## Current dependency findings

The November 12, 2026 refresh updates the affected TLS/certificate packages
and `ctutils`. The application graph no longer reports the eight
vulnerability advisories found before the update.
The November 17 follow-up replaces protocol's unmaintained `chrono` dependency
with the existing `time` dependency, preserving date and ISO-week validation.

SQLx tracks upstream `main`; the lockfile retains the tested commit. This
includes unreleased SQLx fixes, so verification covers PostgreSQL transactions.
The Git source allowance is limited to SQLx and virto-sdk and requires an
explicit branch or stronger pin.

The `dependencies` job of continuous integration runs `cargo deny check` and
`cargo audit` on the workspace (`bash scripts/verify.sh dependencies`).
Its exceptions are in [deny.toml](../../deny.toml), each with its reason;
`cargo audit` ignores the one vulnerability, in `.cargo/audit.toml`, and only
warns about unmaintained crates:

- CC0-1.0 for one crate: `constant_time_eq` 0.1.5 through smoldot.
- RUSTSEC-2026-0620 in `curve25519-dalek` 4.1.3, through schnorrkel,
  ed25519-zebra and x25519-dalek: its AVX-512 backend is used only by a nightly
  compiler, and every build is pinned to stable 1.96.1. A nightly build would
  need the advisory looked at again.
- An unmaintained crate that a dependency still requires: `libsecp256k1`
  through smoldot.

`cargo audit` reads the whole lock file, so it also fails on a crate that is
locked but not compiled. Advisories are fetched when the check runs: one
published after a merge fails the next run, of a pull request or of a release.

The `kreivo` crate ([Kreivo backend](https://github.com/digesta-project/digesta-backend-v2/issues/46)) adds `sube`, `pass` and `libwallet`, and `chain-provider` adds `pass`, from the virto-sdk Git repository at a pinned
revision. They and `scale-serialization` are GPL-3.0-or-later, and
`deny.toml` allows that license for those crates by name, with `sube-fork` and
`smoldot` under the crate's `fork` feature. The API links the crate with `fork`
in every build, so an API binary is distributed under the GPL; whether every
build should link the fork is open in the issue above.

Dependabot watches the Cargo workspace and the GitHub Actions. See
[verification](../../ci/README.md). A passing
`cargo-deny` advisory check is not a claim that every dependency is safe.

Application-lock auditing does not by itself audit separately installed build tools or container packages.

Unsafe/native/cryptographic dependencies require the review described in [contributing](../../CONTRIBUTING.md). Production image scans, published SBOMs, signed provenance and artifact signing are not implemented release guarantees.

## Project metadata decision

The root package metadata declares `Apache-2.0`, while
[LICENSE-TEMPLATE-NOTICE.md](../../LICENSE-TEMPLATE-NOTICE.md) describes a placeholder
`Apache-2.0 OR MIT` choice and asks for the actual license texts. The cleanup
preserves both pending an explicit owner decision. It does not select a license
or resolve dependency license-policy findings.
