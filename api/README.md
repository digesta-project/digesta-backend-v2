# API

The API owns identity, sessions, descriptive content, catalog names, task
text/progress, durable operations and notifications in PostgreSQL. Enforceable business facts remain
in the contracts on the fork of Kreivo. Frontends use the same
REST routes and authenticated SSE; no frontend assets or arbitrary signing API are
served here. See `crates/protocol/API.md` and `openapi.json`.

## Public platform profile

`GET /api/platform` returns DAO branding, a support email, currency display
metadata, project types and terminology before login. It uses the same Origin/CORS rules as
other public routes. The bundled profile is software/Digesta; its `decimals: 0`
matches current integer mock amounts. No balance, price or asset is converted.

Set optional `PLATFORM_CONFIG_PATH` to a readable JSON file with the response
shape to serve another profile; `supportEmail` may be left out, and is then
`null`. Use the bundled
[example](src/platform/default.json) as a starting point. Mount the file
read-only in the API container and set the variable to its container path.
No rebuild is needed. Restart to apply changes; all replicas must use the same
file. Invalid explicit configuration prevents startup instead of serving the
default. The file is limited to 64 KiB, each string to 4,000 UTF-8 bytes and
project types to 1–100 unique nonblank strings. All fields are public; do not
include secrets. Currency decimals is an unsigned integer from 0 through 255.

Brief `projectType` accepts each exact configured label, including spaces,
and the legacy values Other, SmartContract, Frontend, MVP, Audit and MobileApp.
Unknown values return 400. Saved types remain readable after configuration
changes; edits must use a currently allowed value. No migration is needed,
but rolling back to an older enum-only API after saving custom values
requires compatibility handling. This config represents one profile per
deployment; it does not create multi-tenant isolation or generic external
identity storage. Render terminology as text and icons as library identifiers.

## Runtime

The API runs the contracts on a fork of Kreivo in its own process
([chain-provider](../crates/chain-provider/README.md)). Set these
environment variables; only `ADAPTER_DATABASE_URL` and `KREIVO_COMMUNITY` are
optional:

- `ADAPTER_DATABASE_URL`: PostgreSQL URL for a non-Compose deployment. If unset,
  the API uses `postgres://digesta:digesta-local-only@postgres:5432/digesta_adapter`,
  valid for the default local Compose service. Set an explicit secure URL elsewhere.
- `KREIVO_URL`: `fork:<path to a snapshot of Kreivo>`.
- `KREIVO_DATA_DIR`: where the fork and its state are saved. Keep it with the
  database: they describe the same marketplace.
- `KREIVO_CONTRACTS_DIR`: the directory of `dao.contract` and `project.contract`
  ([bundles](../bundles/README.md); `/app/bundles` in the image).
  A saved fork starts again only with the bundles it was deployed from.
- `DERIVATION_SECRET_FILE`: a secret of at least 32 bytes that every password's
  device key is derived with. Losing it locks every account.
- `BOOTSTRAP_ADMIN_PASSWORD_FILE`: initial administrator password file.
- `ALLOWED_ORIGINS`: comma-separated exact browser origins, without trailing slashes.
- `KREIVO_COMMUNITY` (optional): the ID of a community to set up on the fork
  at the first start, with a usage subscription, and to admit every account
  to. Its pool then pays the accounts' fees, as for the members of a
  subscribed community on Kreivo. Without it accounts pay their own fees from
  the balance they are given. Storage deposits come from that balance either
  way. The community is set up at the first start only: a saved fork starts
  again only with the same setting.
- `KREIVO_COMMUNITY_GOVERNANCE` (optional, `true` or `false`, default
  `false`): whether the community's account becomes the Dao's governance at
  the first start, so that only its referenda decide disputes. Without it the
  operator and any coordinator off the project decide. It needs
  `KREIVO_COMMUNITY`, and a saved fork starts again only with the same
  setting.
- `KREIVO_COMMUNITY_TRACK` (optional): how the community's referenda decide,
  as comma-separated settings over the defaults. `prepare`, `decision` and
  `confirm` count relay-chain blocks of six seconds (defaults 28800, 72000
  and 100: two days, five days and ten minutes; a fork's clock also moves a
  block with every transaction), `deciding` is how many referenda
  may decide at once (100), and `approval` and `support` are percentages that
  fall over the decision period (`100-50` and `50-1`). For example,
  `prepare=2,confirm=2`. It applies when the community is set up, and is
  ignored without `KREIVO_COMMUNITY` and on a saved fork: the community
  changes its track on the chain.

Optional: `WEBAUTHN_RP_ID` defaults to `localhost` and `WEBAUTHN_ORIGIN` to
`http://localhost:8088`; configure both for the browser's exact RP/origin.
Non-local origins must use HTTPS. `BIND_ADDR` defaults to `0.0.0.0:8080`, `BOOTSTRAP_ADMIN_USERNAME`
to `admin`, `OPENAPI_PATH` to `api/openapi.json`, `COOKIE_SECURE` to
`true`. Set `COOKIE_SECURE=false` only for local HTTP. `/health` and `/ready`
are internal deployment probes, not public gateway routes.

### Top-ups

The Dao chooses its payment asset, any asset of Kreivo's Assets pallet, and
the minimum of it every account keeps. `GET /api/balance` answers the asset
(its location, symbol, decimals and minimum) and what the account may spend:
what it holds, less the minimum. Amounts are raw units; show them divided by
`10^decimals`. The API answers 503 `payment_asset_unusable` while the Dao
has no asset or its minimum is below the chain's, as payments in it would
fail. An asset that is not sufficient is logged: only accounts that exist
without it, as pass accounts do, can be paid in it.

A client tops the balance up at a payment provider: `POST /api/top-ups` opens
a checkout in the payment asset of that moment, the browser goes to its
`checkoutUrl`, and the provider sends it back to the `returnUrl` with
`topUpId` added. The provider delivers the amount to the destination, and the
first delivery to an address that holds nothing also brings the minimum.
The embedded fork's asset is a test euro, `tEUR`, with 2 decimals and a
minimum of 10 units (0.10 tEUR).

- `PAYMENT_PROVIDER`: `fake`, or unset for no top-ups. The fake provider is
  for development and staging: its checkout is a page of this API, it charges
  nothing, and paying mints the amount on the fork, once per top-up.
- `PUBLIC_BASE_URL` (with a provider): the browser's origin for this API, one
  of `ALLOWED_ORIGINS`, where the checkout's page is.
- A paid top-up whose delivery failed is delivered again within a minute.
- The fake provider mints with the fork's onboarding account, so it delivers
  only an asset that account issues, as the fork's test euro. A top-up in
  another asset stays `paid`.
- A real provider will report payments to a signed endpoint of its own; none
  is wired yet.

### Accounts and sessions

A user is a pallet-pass account and their password is its device: the API
derives the device key from the password when a request carries it, and
keeps a session key per account, in memory. While a passkey is being added
it also keeps the password's device key, for five minutes at most. A passkey
is a second device, limited to contract calls and to opening sessions; the
chain verifies its answers. A session lasts 15 minutes, the longest Kreivo
allows today, and a restart ends every session. A login opens a new session,
unless the same device opened one with more than ten minutes left, which it
shares: its cookie then lasts that session's remainder. The session cookie's
lifetime is the session's.

- The administrator's pass account is the Dao's operator. Its first device
  comes from the bootstrap password, at the first start. The administrator's
  commands come from that account.
- A passkey works only on the page whose host is `WEBAUTHN_RP_ID`: the chain
  ties a passkey to the host of the page that created it. The API does not
  start unless `WEBAUTHN_RP_ID` is the host of `WEBAUTHN_ORIGIN`.
- A password that is lost cannot be reset: nothing but its device, or a
  passkey for the calls a passkey may make, speaks for the account.

`schema.sql` initializes a fresh PostgreSQL schema before admission; compatible state reopens,
and unmarked existing schemas are rejected without modifying their data. There is no
migration: an incompatible store fails startup instead of being converted or reset. `/ready` checks PostgreSQL and the chain.
Argon2 work runs on blocking workers with
bounded admission. Sessions use opaque hashed tokens, HttpOnly SameSite=Lax cookies,
and session-bound CSRF tokens. A password change replaces the account's device
in one transaction, keeps `accountId` and revokes other sessions. Callers cannot
supply an origin account.

## Delivery and recovery

Operations are durably ordered per account and conditionally leased. Their exact
SCALE payload is stored before submission. An operation whose submission got
no answer is `OutcomeUnknown` and blocks later operations for that account;
the API sends the same signed call again until the provider answers with its
receipt or refuses it. A running provider has a receipt for every call it
ran: when it may hold a write it did not save, it stops, the API exits, and
the restart resumes the last save. A refusal is therefore `Rejected`, also
after a submission. After a restart the account's session is gone, so a call
sent again is rejected unless the user logged in first. An operation whose
provider instance changed after its submission stays `OutcomeUnknown`. The
API never creates a replacement business operation. A finalized receipt still
has an independent execution outcome.

Provider events and ingestion cursors commit together. SSE resumes using the API's
notification IDs and never marks notifications read. Read state changes only via
the explicit authorized mutation. The public worker directory strips reservation project IDs.

The API also exposes canonical `/api/task-storages/{storageId}` and task
routes while retaining project-nested write aliases. Descriptive profile edits
are API-local, not business commands. Workers can submit skill requests, and only the operator can
approve or reject them; approval does not qualify the requester automatically.
Passkey registration, listing, removal and username-first login use the same
principal, account and session contract as password login. An email
address is not required or verified for this login method.

Reads take a bounded whole snapshot of the contracts' state; paginate this
boundary when data outgrows that ceiling. This is not a production identity
assessment.

## Verification

```sh
cargo test -p api --all-features --locked
cargo clippy -p api --all-targets --all-features --locked -- -D warnings
```

The tests require a disposable PostgreSQL instance via
`TEST_ADAPTER_DATABASE_URL`; see `src/tests.rs`. Most run the API against a
fake of the chain: pass accounts by username, and routes that answer what the
fork's `Requests` and wallet answer. Passkeys need the fork. The `on_a_fork` tests need a snapshot of Kreivo
in `KREIVO_FORK_SNAPSHOT` and are ignored without one. The integrated
`tools/e2e.py --kreivo-snapshot` starts its own temporary PostgreSQL
instance and the API on a fork.

## Code map

`http.rs` assembles public routes. Identity lives in `auth`, content in the named
profile/project/proposal modules, and delivery in `operations` and `notifications`.
`tasks` groups content execution, confirmation of contract membership, dispute
holds, views and history. Its `store` module supplies one task-row codec and write
path inside the caller's transaction. It does not own a separate queue or database.
