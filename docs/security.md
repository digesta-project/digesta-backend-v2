# Security

What the backend protects, how, and what it does not yet do. Report a
vulnerability as [SECURITY.md](../SECURITY.md) says. The backend must not hold
real assets.

## Threat model

The assets are the derivation secret; session keys, and passwords' device keys
while a request carries the password, in the API's memory; passkeys and login
credentials; business state and simulated escrow; operation receipts; and the
privacy of notifications.

A browser crosses the API's session, CSRF and CORS checks. The API signs each
command with the account's session key, which the chain limits to
`Contracts.call` and to a member's part in community governance:
`CommunityReferenda.submit`, `CommunityReferenda.place_decision_deposit` and
`Communities.vote`. A session opened with a passkey may call contracts
only. The chain verifies every device's credential, and the
contracts check permissions before they change state. The fork runs inside
the API's process, with no network interface.

The controls are: passwords become devices and are not stored; session keys
are limited to contract calls and community referenda, and end after 15 minutes or a restart; work is
ordered per account and idempotent; sessions can be revoked; notifications go
to their recipients only; and Compose keeps PostgreSQL on a private network.
The bootstrap administrator's commands run as the Dao's operator, which
decides disputes until the Dao has a governance account, which on a fork with
`KREIVO_COMMUNITY_GOVERNANCE=true` is the community's from the first start.
Until then, any account in coordinator mode may also decide a dispute, once
the other party has responded or three days have passed since the opening;
the operator promotes coordinators and cannot demote them. A decision splits
the disputed milestone's escrow between the payees and the client, and the
contracts refuse it from anyone on the project: its client, its coordinator
and every worker assigned to it. None of this makes a compromised host or API process harmless: the API holds
every live session key. With one, it can submit a referendum whose call
does anything the community's account may, including moving its funds, and
vote for it. On the fork's community track a referendum passes with ayes
from all who vote at first and half of them by the end of its decision
period, and from half the members at first and 1 % of them by the end. With
fewer than 100 members 1 % is one aye, which then passes unopposed late in
the decision period, and a tie passes at its end. Every registered account is
a member, and registration is open, so the provider takes a vote on a
dispute's claim only from a proven member: the client, coordinator or an
assigned worker of a project with an approved proposal. The chain does not
check this; it holds only because the API holds the session keys. Two gaps
remain, to be closed on Kreivo's side:

- Support is counted over all members, and anyone can register. With the
  fork's 1 % floor, once members outnumber a claim's ayes a hundred to one
  the claim cannot pass, so a party can block every claim by registering
  accounts. The community lowers the floor on its track.
- The parties are proven members and vote on their own dispute. When the
  claimant votes aye and the other party nay, the tie passes at the end of
  the decision period unless others vote.

Once the community governs, only a claim that passes resolves a dispute:
neither the operator nor a coordinator can, and the project stays frozen
until then. There is no live-chain execution, production TLS,
workload identity, verified backup regime or key-management design yet. The
end-to-end scenarios check the API's log, responses and SSE for the secrets
they generate.

## Top-ups

The fake payment provider (`PAYMENT_PROVIDER=fake`, Compose's default) is for
development and staging. With it, any signed-in account opens a top-up of any
amount for any address, and anyone who knows a top-up's checkout URL pays or
declines it without a session: paying mints the amount on the fork. The
amount, destination and return URL are fixed when the top-up opens, and the
return URL's origin must be one of `ALLOWED_ORIGINS`. Leave `PAYMENT_PROVIDER`
unset or empty wherever balances must mean anything.

The checkout page shows the asset's symbol, which comes from the chain, HTML
escaped. The Dao's minimum must be at least the asset's `min_balance`: the
contracts cannot check it, so the API checks it on every balance and top-up
and refuses with `payment_asset_unusable`; start-up checks only that the
Dao has an asset. The Dao gives the minimum to every approved Project and to
every empty account a Project pays less than the minimum, from its own
holding: anyone who registers can make it give a few, so keep its holding
watched.

## Secrets

The API's private inputs are the derivation secret, which every password's
device key is derived with, and the bootstrap administrator's password. It
keeps the key that registers and funds accounts on the fork beside its data
([chain-provider](../crates/chain-provider/README.md)). It stores no password
hash and no seed. Browsers receive none of these.

Generate the secrets as [operations](operations.md#run-with-compose) shows,
without printing them, and keep them outside the repository and any build
context; Compose mounts only the files the API needs. Never put secrets in
logs, issues, commits, browser configuration or chat.

The derivation secret cannot be replaced or rotated: no password would derive
its account's device again, and pallet-pass has no recovery call. With a stolen
secret, a password gives its account's device key.

If the derivation secret, the onboarding key or the API's host may be
compromised, stop the environment, restrict access to its secrets and data,
and keep the state and redacted logs as evidence; do not share raw logs or
databases. Record the environment, revision, operation IDs and what was done,
and find the cause before starting again with a fresh environment. There is no
production incident process yet.

## Dependencies

The workspace commits `Cargo.lock` and builds with `--locked`. The main
dependencies:

| Purpose | Crates |
|---|---|
| HTTP and async | axum, tokio |
| PostgreSQL | sqlx (tracking upstream `main`; the lock holds the tested commit) |
| Wire data | serde/JSON for the API, SCALE for contract calls |
| Kreivo | virto-sdk's sube, pass and libwallet (sr25519); sube-fork and smoldot for the in-process fork |
| Validation | `url` for structural HTTPS checks; nothing is fetched |
| Logs | tracing, tracing-subscriber, and a bridge for crates that use `log` |

The Bloque client (`crates/bloque-rs`) is standalone and not used by the API;
its TLS feature uses rustls with aws-lc-rs, which is native code. Its quotes
are display data; money in the API stays in checked integer units.

Before adding or upgrading a dependency, record in the PR its purpose,
alternatives, features, source and version, maintenance, MSRV, licence, and
any unsafe, native or cryptographic code, from the package's primary metadata.
Unsafe, native or cryptographic dependencies need the owner's approval.

The `dependencies` job of CI runs `cargo deny check` and `cargo audit`. Their
exceptions, each with its reason, are in [deny.toml](../deny.toml) and
`.cargo/audit.toml`:

- RUSTSEC-2026-0620 in `curve25519-dalek` 4.1.3 (through schnorrkel,
  ed25519-zebra and x25519-dalek): its AVX-512 backend is used only by a nightly
  compiler, and every build is pinned to stable 1.96.1.
- `libsecp256k1`, unmaintained, through smoldot.
- CC0-1.0 for `constant_time_eq` 0.1.5, through smoldot.

`cargo audit` reads the whole lock file, so it also fails on a crate that is
locked but not compiled. Advisories are fetched at each run, so one published
after a merge fails the next run. Git sources are allowed only for sqlx and
virto-sdk, with an explicit branch or revision; the lock pins the commit. Dependabot watches the Cargo workspace and the
GitHub Actions, which are pinned by commit. A passing check is not a claim that
every dependency is safe; build tools and container packages are not audited
by it, and there are no image scans, SBOMs or signed images.

## Licence

The source is [Apache-2.0](../LICENSE). The `kreivo` and `chain-provider`
crates link virto-sdk's `sube`, `pass` and `libwallet`, `scale-serialization`,
and, under the `fork` feature, `sube-fork` and `smoldot` (with the Classpath
exception), which are GPL-3.0-or-later; `deny.toml` allows that licence for those crates by name. The
API enables `fork` in every build, so a distributed API binary is under
GPL-3.0-or-later. Whether a build without the fork is needed is open in
[Running on Kreivo](https://github.com/digesta-project/digesta-backend-v2/issues/46).
