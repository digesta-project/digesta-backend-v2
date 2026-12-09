# Digesta backend

A marketplace backend for clients, coordinators and workers to plan projects,
reserve team capacity, deliver milestones and settle payments. Deployments can
choose DAO branding, currency display and terminology through `GET /api/platform`;
the bundled profile is Digesta for software projects.

The API runs the Dao and Project ink! contracts on an in-process fork of
Kreivo, with the real Kreivo runtime, pallet-pass accounts and a simulated
payment asset. It does not submit transactions to live Kreivo yet;
[Running on Kreivo](https://github.com/digesta-project/digesta-backend-v2/issues/46)
tracks that work.

```mermaid
flowchart LR
    Browser[Frontend] --> Gateway[nginx]
    Gateway --> API[api: REST and SSE]
    API --> PG[(PostgreSQL)]
    API --> Fork[fork of Kreivo: contracts]
    Fork --> State[(fork state)]
```

The API owns identity, content, task progress and notifications in PostgreSQL.
The contracts own enforceable facts: permissions, exact money, capacity,
lifecycle, task IDs and assignees. Users are pallet-pass accounts; the API
keeps a session key per account, in memory, limited to contract calls and
to community referenda.

## What works

| Area | Behavior |
|---|---|
| Identity | A password is the account's device, derived when a request carries it; a passkey is a second, restricted device. The chain verifies both. Sessions of 15 minutes, CSRF |
| Marketplace | Qualifications, skill matching, coordinator selection, proposal review, assignments and sequential milestones |
| Capacity | Integer minutes and ISO-week windows; every milestone assignment reserved on execution approval |
| Payments | Full execution escrow upfront; exact stored shares paid per accepted milestone; a configurable coordinator percentage, initially 10% |
| Tasks | IDs, allocator and assignees in the contracts; text and progress in the API; tasks do not decide payouts |
| Evaluations | Final 1–5 ratings and reputation weighted by minutes, separate from payments |
| Disputes | Opening on the current rejection, project freeze, public arguments, a private case conversation, and a decision that splits the milestone's escrow by a percentage |
| Delivery | Durable, idempotent operations, recovery of uncertain outcomes, notifications over SSE |
| Fees | With `KREIVO_COMMUNITY`, every account joins a community whose usage subscription pays its fees, as on Kreivo |
| Platform | One DAO profile per deployment: branding, vocabulary, project types and currency display |

## Not delivered

- Submission to live Kreivo: following finality, recovering an interrupted
  submission, and an onboarding account that admits members through a proxy.
- Real or DAO-configured assets, bank integration, currency conversion and
  external payments. Deposits and withdrawals are simulated with operator
  confirmation.
- Refunds when a project is cancelled.
- Claims and votes on a dispute (#88). With `KREIVO_COMMUNITY`, Compose's
  default, the community's account decides disputes and the operator no
  longer can, so until claims arrive a disputed project stays frozen.
- Per-milestone delivery dates or extensions; target dates are advisory.
- Password reset: pallet-pass has no recovery call, and the API keeps no seed.
- DAO governance, tenant isolation, and a production deployment, recovery or
  key-management policy.

## Use it

- [Run it with Compose](docs/operations.md#run-with-compose) and
  [seed the development accounts](docs/operations.md#development-accounts).
- [Walk through the marketplace](docs/marketplace.md).
- Integrate a frontend from the [HTTP guide](crates/protocol/API.md) and
  [OpenAPI](api/openapi.json), also served at `/api/openapi.json`.
  Sessions use an HttpOnly cookie; writes need `X-CSRF-Token`, and retryable
  ones `Idempotency-Key`. A business write returns an operation: show it as
  done only when it has a `receipt` or a `taskResult`.
- Check and change the code as [Contributing](CONTRIBUTING.md) describes.

| Path | What it is |
|---|---|
| [api](api/README.md) | The API: routes, identity, content, operations |
| [crates/protocol](crates/protocol/README.md) | Public types, contract call encoding and validated values |
| [crates/chain-provider](crates/chain-provider/README.md) | The contracts on a fork of Kreivo, in the API's process |
| [crates/kreivo](crates/kreivo/README.md) | Kreivo client: contract calls, pass accounts, sessions and the fork |
| [crates/bloque-rs](crates/bloque-rs/README.md) | A standalone Bloque client, not used by the API yet |
| [bundles](bundles/README.md) | The pinned Dao and Project contract bundles |
| `tools/` | Compose, the API image, the gateway, checks and seeding |
| [docs](docs/) | [Architecture](docs/architecture.md), [operations](docs/operations.md), [security](docs/security.md) |

The contracts' [source](https://github.com/digesta-project/contracts) contains
Dao, Calendar and Project; [bundles](bundles/README.md) names the commit.

## Licence

The source is [Apache-2.0](LICENSE). The API links GPL-3.0-or-later crates of
virto-sdk, so a distributed API binary is under GPL-3.0-or-later; see
[security](docs/security.md#licence). Report vulnerabilities as
[SECURITY.md](SECURITY.md) says.
