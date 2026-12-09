# Architecture

The backend is one process, the API, with PostgreSQL. It runs the Dao and
Project contracts on an in-process fork of Kreivo and saves the fork beside its
database. Frontends are built and served on their own and use only the public
REST/JSON and SSE API, documented in OpenAPI; the API serves no frontend assets
and has no frontend-specific server functions.

| Owner | Authoritative data | Storage |
|---|---|---|
| API | Identity and sessions, profiles, immutable content, catalog names and their uniqueness, task text and progress, accepted dispute snapshots, operations and notifications | PostgreSQL |
| Contracts on the fork | Pass accounts and their devices, catalog IDs and qualifications, calendars, commercial terms, task IDs, allocator and assignees, lifecycle, exact funds and reputation | The fork's state, saved in the data directory |
| Chain provider | Nonces, receipts and contract events of commands, the Dao's address, open sessions (not their keys) | `state.json` in the same data directory |
| Frontend | Presentation and local UI state | No authoritative business store |

The API reaches the contracts through
[chain-provider](../crates/chain-provider/README.md), in its own process. Public
types live in `crates/protocol`; storage models stay private.

## Execution

chain-provider routes each command to its contract message, dry-runs it and, if
the contracts accept it, submits it in a Kreivo transaction signed with the
account's session key. It records nonces, receipts and events and saves the
fork after every command. Chain access goes through `crates/kreivo`, on one
thread behind a bounded queue. The fork produces a block per transaction; no
node runs.

For a contract write, the API records the original request and its immutable
content, submits the call and reconciles its receipt. Work is ordered per
account. An uncertain outcome keeps its original intent, blocks conflicting
work and sends the same call again; it never invents a replacement operation.
A chain provider that may hold a write it did not save
[stops](../crates/chain-provider/README.md#what-it-keeps), so a call sent again
runs at most once.

The contracts use ordinary ink fields and keyed collections; scans of a
project's history still cost finite gas and memory.

## Content and tasks

The API owns names, descriptions, proposal documents, catalog and request
text, lifecycle reasons and evidence. The contracts keep commitments to that
content and enforce numeric terms, compensation, revisions, permissions and
lifecycle on their own. Public reads check visibility, then verify the content
against its commitment: missing or altered content fails explicitly, with no
fallback text. Authorization and money use the contracts' facts.

Catalog names are admitted through the operation queue. Skill names are unique
after collapsing whitespace and lowercasing. Uncertain submissions keep their
reservations. The contracts confirm the actual IDs and a skill's origin; the
API does not predict them from a stale snapshot.

Creating or deleting a task and changing its members are contract
transactions, empty tasks included. The contracts own the global task
allocator; the API keeps a mirror to check it. An operation completes only
after the contracts confirm it and the API stores its result. Content and
progress edits that keep the assignees commit in the API alone, with their
task result and notifications. A finalized operation has exactly one result:
a receipt or a task result.

Opening a dispute or cancelling a milestone captures the confirmed task content
and holds edits. Unresolved membership changes block that capture. An
uncertain outcome keeps the hold; a failed dispute releases it; a confirmed
freeze rejects later edits while the chain shows the dispute open. Its
resolution, by the operator or by a referendum, lifts the hold, and the
dispute's view keeps the captured tasks. Planning disputes leave task editing open. Frozen
reads show the captured case and never rebuild it from current tasks.

## Notifications and visibility

Project events from the contracts select their recipients by membership when
the contract call ran, direct calls included. Task-only visibility is separate
from contractual participation, private channels and evaluation access. API
content and timestamps cannot change an event's audience.

Ingesting an event commits together with its recipients' notifications and
the cursor. The API's own task notifications share the same sequence. Public
SSE resumes and deduplicates by notification ID, not by provider or task
cursor. Receipt reconciliation stays authoritative when an operation's
response is lost. Receiving or reading a notification does not mark it read.

SSE uses the authenticated session, rechecks expiry and revocation, and sends a
keepalive every 15 seconds. It reads pages of 100 through a 32-item channel and
closes a stream after a send blocked for five seconds; nginx disables
buffering. These are transport bounds, not a measured capacity. There is no
broker, webhook or separate ingestion service.

## Recovery

A backup holds PostgreSQL and the fork's data directory together, plus the
derivation secret; the fork alone lacks the API's content. Stop admission and
reconcile uncertain operations first. An incompatible existing store fails
startup instead of being reset, and no import or rollback converter is
shipped. See [operations](operations.md#backup-and-recovery).

## Assets

The platform profile's `currency` describes how payments are displayed
(`PLATFORM_CONFIG_PATH`); its bundled `UNIT` is a placeholder. Payments use one
asset on the fork (ID 1); changing the profile does not select another.
DAO-configured payment and governance assets are future work, and neither is
assumed to be the native token. The Bloque client is a candidate on/off-ramp,
not wired into account top-ups.

## Signing

A user is a pallet-pass account. A password is the account's device: the API
derives its key from the password, a salt per user and the derivation secret
when a request carries it, and stores no seed. A passkey is a second device,
limited to contract calls and opening sessions. Either opens a session whose
key, limited to `Contracts.call`, the API keeps in memory for 15 minutes and
signs the user's commands with. The administrator's pass account is the Dao's
operator. On live Kreivo the session key is meant to live in the browser.
