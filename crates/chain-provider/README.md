# chain-provider

The Dao and Project contracts on a fork of Kreivo, in the API's process. It
is part of [moving the backend to Kreivo](https://github.com/digesta-project/digesta-backend-v2/issues/46).

The API reads the contracts and sends its calls through `Requests`, at most 64
at a time and each within 10 seconds. Its operation pipeline still asks a
wallet interface for signatures, which this crate answers in process. Identity
calls `Provider` directly: registration, login, password changes and passkeys.

## What it does

- **First start.** It forks a snapshot of Kreivo, brings the fork's clock to
  today, and sets up the Dao with its catalog, the Project code and its
  payment asset: a test euro (`tEUR`, 2 decimals, a minimum of 10 units) the
  onboarding account issues, of which the Dao holds plenty. The
  operator's pass account is registered, funded and then deploys the Dao, which
  makes it the Dao's operator.
- **Start-up checks.** Every start refuses:
  - a chain whose genesis hash is not Kreivo's (`kreivo::KREIVO_GENESIS`);
  - a runtime without the Contracts, Assets or pass pallet, or one whose pass pallet takes no key devices;
  - a Dao that does not run the code of `dao.contract`, or does not instantiate that of `project.contract`, in the contracts directory;
  - a Dao without a payment asset.

  A saved fork deployed from other bundles is therefore not resumed: start
  it, and its database, anew. The genesis check names the chain; it does not
  authenticate the snapshot file.
- **Commands.** A command is routed to its contract message, dry-run, and, if
  the contracts accept it, submitted in a transaction signed by the session key
  of the account it comes from. Its receipt and its event are recorded in
  `state.json`, in the shape the API reads. A command the contracts refuse gets a failed receipt
  and is not submitted.
- **Reads.** The snapshot and the other reads are decoded from the contracts
  on the fork's head, on the chain thread, so each read sees one state.
- **Accounts.** An account is a pallet-pass account. `register` creates one
  with its first device and funds it, in one transaction; `open_session` lets
  a device open the session whose key signs that account's commands;
  `replace_device` swaps a device, as a password change does.
- **Passkeys.** `add_passkey` adds a passkey to an account as a device that
  may call contracts and open sessions, authorized by the account's admin
  device; `passkey_login` and `open_passkey_session` open a session with the
  passkey's answer, which the chain verifies. The `passkeys` module checks
  what a browser returns before anything is submitted: its kind, the
  challenge, the page it was made on, and that the user was verified.
- **Fees.** With a community ID in its configuration, the first start also
  sets up that community on the fork with a usage subscription, and every
  account that registers is admitted to it. The community's pool then pays
  the accounts' fees, as on Kreivo; what a call stores still takes its
  deposit from the account's balance. The setup and the admissions use calls
  no account could sign, which stand in for governance, the community's
  admin and the onboarding proxy. An account that cannot be admitted is
  still registered and pays its own fees from then on: the admission is not
  tried again. The community is part of the saved state: a fork is resumed
  only with the one it was set up with. The setup needs a snapshot in which
  Kreivo's declared capacity for usage subscriptions, if any, has room for
  the offer. The community is registered with the track of the
  configuration. With governance in the configuration, the community's
  account also becomes the Dao's governance, so only its referenda decide
  disputes; governance needs a community.
- **Claims.** The provider, not a contract, runs a claim on a dispute and a
  vote on it, with the origin's session key. Under governance a claim
  submits a referendum whose call has the community's account call the
  Project's `resolve_dispute`, and places its decision deposit. The claims
  are part of the saved state. Every tick the provider reads the referenda
  of disputes not yet resolved, records each claim's end and a resolution
  the community made as events, and saves the pair. A claim seen approved
  whose call has still not resolved the dispute at a later look, more than
  two relay blocks after the approval, is `Failed`, and `Approved` again if
  the dispute is resolved later.
- **Sessions.** A fork's clock moves six seconds with every block, so a
  session's 150 relay blocks would pass in 150 transactions. The provider
  cancels the removal the chain schedules and ends each session itself, 15
  minutes after it opened by the wall clock. A new session of an account ends
  its earlier one. A session's key is noted in the saved state before the
  session is opened: the chain frees a session's place only when asked, so a
  session nobody remembered would hold its place for good.
- **Writes run to their end.** Every write to the chain is finished even if
  whoever asked for it stops waiting, so a transaction that was sent leaves
  its mark in the saved state. At most 64 account writes (registrations,
  sessions, devices) run or wait at once; one more is refused with
  `capacity_exceeded`. Commands are bounded by the 64 requests the interface
  takes at once.
- **The wallet interface.** A signing request succeeds, with a placeholder,
  exactly when the account has a live session, and is rejected otherwise. The
  system wallet is the operator's account.

## What it keeps

In the data directory:

| File | Holds |
|---|---|
| `fork-<n>.snap` | The fork's head and state, saved after every command and every account transaction that succeeds. `n` counts the saves; `fork.snap` is save 0 |
| `state.json` | The fork file it was saved with, the provider's nonces, receipts and events, the Dao's address, the community's ID, and which sessions are open (not their keys) |
| `onboarding.seed` | The key that registers and funds accounts on the fork |

The fork and the state are saved as a pair: the fork to a new file, then
the state naming it, then the previous fork file is removed. A stop between
the two writes leaves the previous pair; what it leaves behind goes at the
next save. A state whose fork file is missing is refused. Receipts, nonces
and events are read only once their pair is saved.

The provider stops when the fork may hold a write it did not save: a
command's, a registration's or a device change's submission whose error does
not say the chain refused it, a pair that cannot be saved after the chain
changed, or a chain thread that is gone. A stopped provider refuses reads of
the chain and its state, and every write, as unavailable, and
`Provider::stopped` says so; the API then exits, and the restart resumes the
last saved pair, in which that write did not happen. So a running provider
has a receipt for every command it ran, and a command sent again either
gets that receipt or runs once.

Session keys are in memory only. A restart ends every session, on the chain
too.

## Limits

- A fork only. Reads take the fork's state in place; a node needs paged reads
  through contract messages.
- One process. Whoever executes a command is the only writer to the chain.
- A stop loses what was not saved: the fee of an account transaction the
  chain included and failed, and a session the chain opened whose opening
  ended in an error. A restart ends every session anyway.
- An error before anything is sent, which the chain reports as unavailable,
  also stops the provider: it cannot be told apart from one after.
- A read of the chain that finishes before a failed save shows the write the
  restart then drops; the API may keep what it read, such as a reserved
  skill name.
- The chain's time can run ahead of the wall clock after a burst of
  transactions, and receipts carry the chain's time.
- A login with a passkey is prepared for one of the account's passkeys and
  may be answered by another of them: `PasskeyLogin::with_device` binds it to
  the one that answered, since the challenge does not name the device.
- The first start takes about 20 seconds per day of the snapshot's age: the
  runtime's scheduler works through every relay block the clock skips. The
  `catch_up` example of `kreivo` saves a copy that starts at once.

## Verification

```sh
KREIVO_FORK_SNAPSHOT=/path/to/kreivo.snap \
  cargo test -p chain-provider --features fork --release -- --include-ignored
```

One test starts the provider on a fork, registers a pass account, opens its
session, executes a command, reads it back, replaces the device and starts
the provider again from the saved state. Another adds a software passkey,
logs in with it and removes it. A third compares what a command costs an
account with and without a community. Without a snapshot they are ignored.
