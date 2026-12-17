# Changelog

## Unreleased

Upgrading from v0.4.0: start a fresh environment, as for v0.4.0: remove
`data/chain` and the PostgreSQL volume together. The contract bundles are
built in the container image of `bundles/Containerfile`, in which
`bundles/rebuild.py` reproduces them (#98), from a contracts commit whose
balances are the asset accounts hold, in the payment asset the Dao chooses
(contracts#27). A saved fork refuses to start. Clients that used `/api/bramp/*` or `/api/admin/fund` top up
instead, and `ENABLE_MOCK_FUNDING` is gone: set `PAYMENT_PROVIDER=fake` and
`PUBLIC_BASE_URL`.

- Top-ups through a payment provider (#118). `POST /api/top-ups` opens a
  checkout and answers its `checkoutUrl`, where the browser goes; the provider
  sends it back to the `returnUrl` with `topUpId`, and delivers the payment
  asset to the destination. `GET /api/top-ups/{topUpId}` reads it. The one
  provider is a fake for development and staging (`PAYMENT_PROVIDER=fake`),
  which charges nothing and mints the amount on the fork; Compose enables it.
- The Dao chooses its payment asset, any asset of Kreivo's Assets pallet, and
  the minimum of it each account keeps. The embedded fork's is a test euro,
  `tEUR`, with 2 decimals and a minimum of 10 units.
- The balance is what an account holds of the payment asset, less the
  minimum, which stays in the account: anyone who sends the asset funds an
  account. `GET /api/balance` answers the asset (`asset`: location, symbol,
  decimals, minimum) in place of `assetId`. A first top-up to an address also
  delivers the minimum, so the balance rises by the amount. A payout to an
  account that held nothing shows the minimum less than paid; one below the
  minimum also brings the minimum, from the Dao. While the asset cannot be
  paid in, the balance and top-ups answer 503 `payment_asset_unusable`.
- A project shows `paymentAsset`, the asset it pays in, from its approval.
  `planning.escrow` is always `"0"`: planning holds no money.
- Removed: the simulated deposits and withdrawals (`/api/bramp/*`,
  `/api/admin/bramp/*`), the fixture funding route `/api/admin/fund`, their
  commands and `ENABLE_MOCK_FUNDING`. Withdrawals come back with a real
  payment provider.

- Compose gives PostgreSQL a 256 MB `/dev/shm` instead of the 64 MB default.
  With the default, a database with many relations could fill it, and
  PostgreSQL 17.11 then crashed a backend instead of failing its statement
  (#106). It takes effect when the container is recreated.
- Passkey credentials must encode their bytes in base64url, as
  `PublicKeyCredential.toJSON()` does. Standard base64 and byte arrays, which
  the API used to accept, are refused (webauthn-rs-proto 0.6).

## v0.4.0 (2026-12-10)

Upgrading from v0.3.0: the contracts change, so set the image to `0.4.0`
and start a fresh environment in the same step: remove `data/chain` and the
PostgreSQL volume together, as `docs/operations.md` says. The secrets may
stay; no data carries over. A deployment that follows `latest` moves on its
own and then refuses its saved fork. With Compose's default
`KREIVO_COMMUNITY=4242` a community now only pays fees: the administrator
decides disputes again, and so does a coordinator who is not on the project,
so promote a second coordinator to try that. Set
`KREIVO_COMMUNITY_GOVERNANCE=true` before the first start for referenda
instead.

- A coordinator who is not on a project resolves its dispute with
  `POST /api/disputes/{disputeId}/resolution`, once the other party has
  responded or three days have passed since the opening (#97). Anyone on the
  project (its client, its coordinator, a worker assigned to any milestone)
  gets `dispute_party_cannot_decide`; a coordinator too early
  `dispute_answer_pending`. `GET /api/disputes?status=Open` lists the open
  cases. The administrators' route stays, and decides as the operator.
- The community's account becomes the Dao's governance only with
  `KREIVO_COMMUNITY_GOVERNANCE=true`; under governance only its referenda
  decide disputes. By default a community only pays fees. The contracts
  change (digesta-project/contracts#26): a fork saved before needs a new fork
  and database.

## v0.3.0 (2026-12-10)

Upgrading from v0.2.x: v0.3.0 is a new deployment; set it up from the start
of `docs/operations.md`. Nothing carries over: not the database, the wallet's
and the provider's data, nor their secrets. One image, `digesta-api`, replaces
`digesta-adapter-api`, `digesta-wallet` and `digesta-mock-provider`, whose
packages stay at 0.2.2: a deployment that follows them must change its image.
Pin the exact tag. The API needs `KREIVO_URL`, a snapshot of Kreivo brought
to the current date and a derivation secret; `CUSTODY_URL`,
`MOCK_PROVIDER_URL` and `INTERNAL_SERVICE_TOKEN_FILE` are gone, and
`OPENAPI_PATH=/app/contracts/openapi.json` must be dropped. Compose sets
`KREIVO_COMMUNITY=4242` by default, so a community decides disputes by
referendum, on a track of two days to prepare and five to decide: set
`KREIVO_COMMUNITY_TRACK` before the first start for shorter periods.

- A party claims a share of a disputed milestone's escrow with
  `POST /api/disputes/{disputeId}/claims`, or with `workerPercent` in the
  opening (#88). Under a community the claim is a referendum, submitted with
  the party's session and its decision deposit placed at once; proven members
  vote on it with `POST /api/disputes/{disputeId}/votes`, and
  `GET /api/disputes?claim=Deciding` lists the claims being decided. If it
  passes, the community's account resolves the dispute. Without a community a
  claim is a request the operator sees. A dispute shows `decider` and its
  `claims`, and the provider notifies the parties of each claim's end and of a
  resolution the community made. The end-to-end scenarios run the community
  with a short track, `KREIVO_COMMUNITY_TRACK`.
- On a fork with `KREIVO_COMMUNITY`, the community's account is the Dao's
  governance from the first start, so it decides disputes and the
  operator's `POST /api/admin/disputes/{disputeId}/resolution` fails with
  `dispute_resolver_required` (#88). The community is registered with an
  explicit referendum track instead of Kreivo's default, on which one aye
  passed a referendum almost at once: two days to prepare, five to decide,
  ten minutes to confirm, approval from 100 % to 50 % and support from 50 %
  to 1 % of the members. `KREIVO_COMMUNITY_TRACK` changes these values for a
  new fork. A fork saved before with a community does not start: it needs a
  new fork and database.
- An administrator resolves a dispute with
  `POST /api/admin/disputes/{disputeId}/resolution` and a `workerPercent`
  from 0 to 100 (#87). Each of the milestone's payments is paid that share,
  rounded down, and the client gets the rest of the milestone's escrow. The
  dispute and the milestone become `Resolved`, a dispute has `resolution`
  (`workerPercent`, `decidedAt`, `decidedBy`, or `null`), the event
  `DisputeResolved` notifies the participants, and the project goes on. The
  contracts are pinned at digesta-project/contracts `243831c`, whose Dao
  also lets the operator name a governance account once to decide disputes
  instead. New contract code needs a new fork and database.
- A session key may also submit a community referendum, place its decision
  deposit and vote (`CommunityReferenda.submit`,
  `CommunityReferenda.place_decision_deposit`, `Communities.vote`), so that
  members decide disputes by referendum (#88). The chain client has
  `submit_referendum`, `place_decision_deposit`, `vote` and
  `community_contract_call`. A session opened with a passkey still calls
  contracts only: the chain refuses a session wider than the passkey that
  opens it, and passkeys added before this change are narrower. Passkeys
  added from now on allow the wider session.
- A fork no longer stops accepting transactions at a heavy block, such as
  Kreivo's session change at #41175000, which the pinned snapshot reaches when
  caught up to December 2026. When it drops a transaction as
  `ExhaustsResources`, it builds the block empty and tries the transaction
  again, up to three times.
- `GET /api/platform` has `supportEmail`, where users ask for help:
  `support@digesta.com` in the bundled profile, and `null` when a profile in
  `PLATFORM_CONFIG_PATH` leaves it out. A profile file without it still loads;
  one with it does not load in an earlier release, which refuses unknown keys.
- The API binary no longer links reqwest; it parses URLs with `url`, and reqwest
  is a test dependency.
- A `justfile` holds the project's commands: `just check`, `just fork`,
  `just e2e`, `just dependencies`, `just containers`, `just setup`, `just up`
  and `just down`. It replaces `tools/verify.sh`, `tools/install-dev-tools.sh`
  and the cargo aliases in
  `.cargo/config.toml`. CI installs just 1.59.0 with `cargo install --locked`.
- The repository is flatter: the API is in `api/` (was `services/api`), with
  its OpenAPI document `api/openapi.json` (was `contracts/openapi.json`), and
  Compose, the API's Dockerfile, the gateway, the checks and the scripts are in
  `tools/` (were `infra/` and `scripts/`). `scripts/poc-e2e.py` is
  `tools/e2e.py`, `infra/verify.py` is `tools/check_compose.py`, and the API's
  Dockerfile is `tools/Dockerfile`. The image serves the document from
  `/app/api/openapi.json`, and `OPENAPI_PATH` defaults to `api/openapi.json`: a
  deployment that sets `OPENAPI_PATH=/app/contracts/openapi.json`, as the old
  Compose file did, must change or drop it, or the API does not start.
- The documentation is the README, `CONTRIBUTING.md`, `SECURITY.md` and four
  pages in `docs/`: architecture, marketplace, operations and security. The
  status, verification, Compose, preview, rename, ADR and per-topic operations
  and security pages are merged into them or removed, with the preview
  deployment's scripts (`infra/preview/`), `.env.example`, `migrations/` and the
  licence notice. `LICENSE` holds the Apache-2.0 text.
- The example Leptos frontend (`apps/example-web`) is removed, with its image,
  its Compose service and the WASM check. Compose runs PostgreSQL, the API and
  the gateway, which serves `/api/` and answers 404 elsewhere; a frontend runs
  separately, and Compose allows `http://localhost:5173` by default for its
  origin and passkeys, where it allowed `http://localhost:8088` and
  `http://127.0.0.1:8088`; `scripts/seed-dev-users.py` sends that origin unless
  given `--origin`. `infra/compose.external-frontend.yaml` and
  `EXTERNAL_FRONTEND_IMAGE` are gone. The gateway answers `/gateway-health` for
  its health check.
- The API's log shows the warnings and errors of crates that use `log`, and
  on a fork the fork's and the Kreivo runtime's records from info. When the
  fork drops a transaction while building its block, a warning reports the
  head's state: scheduler backlog, the last block's weight and mode, the
  pending clock jump, the transaction's declared weight and the clock.
- serde_json 1.0.157 fixes RUSTSEC-2026-0650, crafted JSON parsed into a
  `Value` getting past the nesting limit and overflowing the stack (axum turns
  on the `raw_value` feature it needs), and RUSTSEC-2026-0649, a `RawValue`
  deserialized from a `Map` that may hold invalid JSON.
- The chain provider loads Kreivo's metadata V15, with its runtime APIs;
  the transactions it signs are the same.
- Removing a passkey ends the sessions it opened, except the session that
  removed it. Operations those sessions sent before may still run. The
  `sessions` table has a new column: start with fresh PostgreSQL.
- Any of an account's passkeys can log in, not only the one registered last:
  the options of `POST /api/auth/passkeys/login/options` list them all in
  `allowCredentials`.
- `SessionView` has `expiresAt`, when the session ends. A request whose
  session cookie names a session that ended, or that the API's restart ended,
  is answered 401 `session_expired`; without a session cookie it is still
  `invalid_credentials`.
- An operation refused because its account's session had ended, when it was
  to be signed or sent, ends `Rejected` with `errorCode` `session_expired`.
  It was `signing_rejected` or `provider_rejected`, which now name other
  refusals only.
- `contracts/openapi.json` lists the event kind `CompensationPolicyUpdated`,
  which the administrator's notification carries after a change of the
  compensation policy, and gives `actor` and `projectTitle` of
  `NotificationView` their schemas. No request or response body changes.
- A write that may have reached the fork without being saved stops the chain
  provider, and the API exits so that its restart resumes the last save.
  The local Compose file and the Quadlet example restart the API.
- An operation sent without an answer stays `OutcomeUnknown` while the API
  sends the same call again, until its receipt or a refusal; a refusal is
  `Rejected` also after a submission. Operations are no longer parked with
  `reconciliation_pending`, and those an earlier version parked are sent
  again after the upgrade. A call sent again after a restart is rejected
  unless the user logged in again first, since a restart ends every session.
- The chain provider saves the fork and its state as a pair: a stop between
  the two writes no longer leaves a command in the fork without its receipt.
  Forks are saved as `fork-<n>.snap`, named by `state.json`; a data
  directory with `fork.snap` resumes. Do not start an older API on a data
  directory this version saved.
- The API refuses to start on a chain that is not Kreivo, on a runtime
  without the Contracts, Assets or pass pallet, and on a saved fork whose Dao
  does not run the code of the contract bundles it is given, or whose
  accounting does not reach the asset extension. A saved fork deployed from
  other bundles is started anew, with its database.
- The API requires `KREIVO_URL`. `CUSTODY_URL`, `MOCK_PROVIDER_URL` and
  `INTERNAL_SERVICE_TOKEN_FILE` are no longer read, and a passkey is only a
  device of a pass account. `contracts/openapi.json` describes the session
  cookie as lasting the chain's session, at most 15 minutes. Its routes and
  bodies do not change.
- Removed the wallet and contract-provider services, their images
  (published as `digesta-wallet` and `digesta-mock-provider`), their Compose services and
  secrets, and the provider's dependency policy. Compose, the preview and CI
  run only the API on a fork of Kreivo with PostgreSQL; deployments set
  `KREIVO_URL`. Their data is not
  carried over: start with fresh PostgreSQL, data directory and secrets. The contract bundles are in
  `bundles/`; `scripts/poc-e2e.py` requires `--kreivo-snapshot`.
- Continuous integration checks licences, sources and advisories with
  `cargo deny` and `cargo audit` (`scripts/verify.sh dependencies`).
- Continuous integration runs the checks of the API on a fork of Kreivo
  (`scripts/verify.sh fork`), on a snapshot attached to a release.
- Added a mode in which the API runs the contracts on an in-process fork of
  Kreivo, without the wallet and provider services. Set
  `KREIVO_URL`; see `services/api/README.md` and `infra/README.md`. Users are
  pallet-pass accounts, a password is the account's device and a passkey a
  restricted one, and the API keeps only session keys. The public API is the
  same.
- `contracts/openapi.json` lists the 409, 429, 500 and 503 answers the
  passkey routes can give. No request or response body changes.
- On a fork, `KREIVO_COMMUNITY` sets up a community with a usage subscription
  and admits every account to it, so that its pool pays their fees.
- Added the `chain-provider` crate and extended `kreivo` with fork reads,
  device replacement, passkeys and privileged fork calls.
- `scripts/poc-e2e.py --kreivo-snapshot <file>` runs the scenarios against the
  API on a fork.

## v0.2.2 (2026-10-21)

- Renamed the product to Digesta, including backend image packages, browser
  configuration, session cookie and local development defaults. GHCR uses the
  repository owner's namespace. See the environment notes in `docs/operations.md` before
  reusing an existing local environment.
- Added `.github/workflows/release.yml`: `v*.*.*` tags on `master` run fmt,
  clippy, Nextest and doc tests, then publish `digesta-adapter-api`,
  `digesta-wallet` and `digesta-mock-provider` to GHCR with semver tags and
  the Podman auto-update label.

## 2026.09.25

- Integrated `crates/bloque-rs`, the unofficial Bloque client, as a workspace
  member on workspace dependency versions and lints.
- Enabled HTTPS through `reqwest`'s `rustls` (aws-lc-rs) and allowed
  CDLA-Permissive-2.0 in `deny.toml`; see
  the [original dependency review](https://github.com/digesta-project/digesta-backend-v2/blob/1964a56d88bc31f652af7151841023c6aa53e896/docs/dependencies/bloque-client-2026-09-25.md).

## 2026.09.23

- Implemented versioned milestone delivery, current-submission rejection,
  public dispute opening, one counterparty response and project-wide freeze.
- Verified signed single- and four-milestone (5/3/4/2) happy paths and the
  dispute branch on SQLite and memory.
- Added the conceptual/API happy-path guide and reconciled project, contract,
  specification and delivery documentation.
- Removed unused browser API guidance and agent skill for the abandoned query
  protocol; the legacy-seeded catalog label remains domain data.

## 2026.09.15

- Updated POC documentation, native deployment commands and legacy coverage accounting.
- Verification scripts use native Cargo, Python and Docker commands.
- Kept independent verification and key-rotation scope explicitly open.

## 2026.09.14

- Integrated Rust adapter, encrypted custody, atomic mock and independent Leptos.
- Added shared contracts, negotiated planning, escrow, reputation and signed E2E.
- Verified Compose/Nginx and switched the frontend container to wasm-bindgen-cli.

August entries below describe the original template, not the current application.

## 2026.08.10

- Added a canonical agent registry and generated adapters for Codex, OpenCode, Claude Code, and Qwen Code.
- Added full-directory skill symlinks for Claude Code and Qwen Code.
- Kept `.agents/skills/` as the only skill source of truth.
- Added model-neutral profiles for Kimi K2.5, DeepSeek V4 Flash, GLM-5.1, and Qwen 3.7 Plus.
- Added an OpenCode model selector that resolves the current provider prefix from the live catalog.
- Added the writing standard: simplicity, brevity, clarity, and humanity.
- Added documentation, performance, model-selection, and harness-portability skills.
- Kept the template Cargo-first with no required `justfile` or active project `Cargo.toml`.

## 2026.08.06

- Initial production-oriented agentic Rust template.
