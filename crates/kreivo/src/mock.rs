//! Development operations of an in-process fork.
//!
//! They change the fork's state directly, as no account could on Kreivo:
//! balances appear, and contracts are deployed through the runtime API, which
//! checks neither Kreivo's deployment origins nor its block limits. Each one
//! then builds a block, so that the head's hash names the new state.

use std::path::PathBuf;

use blake2::{Blake2b, Digest, digest::consts::U16};
use parity_scale_codec::{Compact, Decode, Encode};
use protocol::{AccountId32, AssetLocation};
use sube::fork::{Diff, SharedFork};
use sube::metadata::{KeyValue, StorageKey};
use sube::{DynValue, scales};

use crate::contracts::{ExecReturnValue, decode_result, hex0x};
use crate::{Chain, Error, Result, Weight, worker::State};

/// Bit of `ReturnFlags` an ink! constructor sets when it reverts.
const REVERT: u32 = 1;

/// The development operations of a [`Chain`] that is a fork.
#[derive(Debug)]
pub struct Mock<'a>(&'a Chain);

impl Chain {
    /// Development operations. They fail with [`Error::NotAFork`] on a node.
    #[must_use]
    pub const fn mock(&self) -> Mock<'_> {
        Mock(self)
    }
}

impl Mock<'_> {
    /// Create `account` holding `free` native balance. An account that
    /// already exists is refused, since its counters would be overwritten:
    /// transfer to it instead.
    pub async fn endow(&self, account: AccountId32, free: u128) -> Result<()> {
        self.0
            .run(async move |state| state.endow(account, free))
            .await
    }

    /// Upload contract `code` as `owner`, who pays its deposit. Returns the
    /// code hash.
    pub async fn upload(&self, owner: AccountId32, code: Vec<u8>) -> Result<[u8; 32]> {
        self.0
            .run(async move |state| state.upload(owner, &code))
            .await
    }

    /// Instantiate `code` as `deployer` with the constructor `input`, within
    /// `gas`, which may exceed a block. Returns the contract's address.
    pub async fn deploy(
        &self,
        deployer: AccountId32,
        code: Vec<u8>,
        input: Vec<u8>,
        salt: Vec<u8>,
        gas: Weight,
    ) -> Result<AccountId32> {
        self.0
            .run(async move |state| state.deploy(deployer, &code, &input, &salt, gas))
            .await
    }

    /// Build a block that lands `relay_blocks` relay chain blocks, six seconds
    /// each, after the head: Kreivo's clock for timestamps and sessions.
    ///
    /// The runtime's scheduler then serves the skipped relay blocks a few dozen
    /// per block, refusing transactions meanwhile, so more blocks are built
    /// until it has caught up: the head lands a little later than asked.
    pub async fn advance(&self, relay_blocks: u32) -> Result<()> {
        self.0
            .run(async move |state| state.advance(relay_blocks))
            .await
    }

    /// Bring the clock of a fork booted from a snapshot taken days ago to
    /// `unix_ms`, the wall clock. The runtime works through every relay block
    /// the clock skips, so it goes an hour at a time: each step is one request,
    /// and a request has two minutes, enough for an hour on a slow machine too.
    pub async fn catch_up(&self, unix_ms: u64) -> Result<()> {
        let mut at = self.read(|reader| reader.timestamp()).await??;
        while at + STEP_MS < unix_ms {
            at += STEP_MS;
            self.follow_clock(at).await?;
        }
        self.follow_clock(unix_ms).await
    }

    /// Save the fork's head and state to `path`, to boot it again with
    /// `fork:<path>`.
    pub async fn save(&self, path: PathBuf) -> Result<()> {
        self.0.run(async move |state| state.save(&path)).await
    }

    /// Create `asset`, owned and issued by `owner`, sufficient, with its
    /// minimum and metadata. Kreivo creates assets through governance; a fork
    /// writes the asset's records. The owner then mints with [`Chain::mint`].
    pub async fn create_asset(
        &self,
        asset: AssetLocation,
        owner: AccountId32,
        details: NewAsset,
    ) -> Result<()> {
        self.0
            .run(async move |state| state.create_asset(asset, owner, &details))
            .await
    }

    /// Let the session of `key` outlive its relay blocks: the removal the
    /// chain scheduled for it is cancelled, as Root. A fork's clock moves with
    /// every block it builds, so a busy fork would end sessions long before
    /// their time; whoever calls this ends them with [`Mock::end_session`].
    pub async fn keep_session(&self, key: AccountId32) -> Result<()> {
        self.0
            .run(async move |state| {
                // The name pallet-pass gives the removal it schedules.
                let name = pass::session::removal_task_name(key.into_bytes());
                let call = state.sube.prepare_call(
                    "scheduler/cancel_named",
                    &DynValue::obj(&[("id", DynValue::from(name))]),
                )?;
                state.root(&call.bytes)
            })
            .await
    }

    /// End the session of `key` now, as Root, freeing its place among the
    /// account's sessions.
    pub async fn end_session(&self, key: AccountId32) -> Result<()> {
        self.0
            .run(async move |state| {
                let call = pass::session::prepare_remove_session_key(
                    state.sube.metadata(),
                    &state.pass,
                    key.into_bytes(),
                )?;
                state.root(&call.bytes)
            })
            .await
    }

    /// Whether `device` is a device of the pass account `account` now.
    pub async fn has_device(&self, account: AccountId32, device: AccountId32) -> Result<bool> {
        self.0
            .run(async move |state| {
                let fork = state.fork()?;
                let key = pass::workflow::device_key(
                    state.sube.metadata(),
                    pass::Account(account.into_bytes()),
                    pass::DeviceId(device.into_bytes()),
                )?;
                let fork = fork.borrow();
                Ok(fork.storage(fork.head_index(), None, &key).is_some())
            })
            .await
    }

    /// Dispatch a call with `origin` and no signature, as no account could on
    /// Kreivo: `call` is `pallet/call` and `arguments` its fields in sube's
    /// text form, `(name:value;...)`. For what only governance or a
    /// community's own account does on the chain.
    pub async fn dispatch(&self, origin: Origin, call: String, arguments: String) -> Result<()> {
        self.0
            .run(async move |state| {
                let call = state.sube.prepare_call(&call, &sube::Text(&arguments))?;
                state.dispatch_as(&origin, &call.bytes)
            })
            .await
    }

    /// The bytes of the storage value `item` of `pallet` at the head, if it
    /// is set.
    pub async fn storage_value(&self, pallet: String, item: String) -> Result<Option<Vec<u8>>> {
        self.0
            .run(async move |state| {
                let fork = state.fork()?;
                let metadata = state.sube.metadata();
                let entry = metadata
                    .pallet_by_name(&pallet)
                    .ok_or_else(|| Error::Decode(format!("no {pallet} pallet")))?;
                let key =
                    StorageKey::build_with_registry::<&str>(&metadata.registry, entry, &item, &[])?
                        .key();
                let fork = fork.borrow();
                Ok(fork.storage(fork.head_index(), None, &key))
            })
            .await
    }

    /// The community referendum `index` at the head, if there is one.
    pub async fn referendum(&self, index: u32) -> Result<Option<crate::Referendum>> {
        let pallet = "CommunityReferenda";
        self.0
            .run(async move |state| {
                let fork = state.fork()?;
                let metadata = state.sube.metadata();
                let entry = metadata
                    .pallet_by_name(pallet)
                    .ok_or_else(|| Error::Decode(format!("no {pallet} pallet")))?;
                let key = StorageKey::build_with_registry(
                    &metadata.registry,
                    entry,
                    "ReferendumInfoFor",
                    &[index.to_string()],
                )?;
                let fork = fork.borrow();
                let Some(bytes) = fork.storage(fork.head_index(), None, &key.key()) else {
                    return Ok(None);
                };
                let value =
                    serde_json::to_value(sube::Value::new(&bytes, key.ty, &metadata.registry))
                        .map_err(|error| Error::Decode(error.to_string()))?;
                crate::Referendum::from_json(&value).map(Some)
            })
            .await
    }

    /// The relay-chain block the head was built on: Kreivo's clock for
    /// referenda.
    pub async fn relay_block(&self) -> Result<u32> {
        let bytes = self
            .storage_value("ParachainSystem".into(), "LastRelayChainBlockNumber".into())
            .await?
            .ok_or_else(|| Error::Decode("no relay-chain block number".into()))?;
        u32::decode(&mut &bytes[..]).map_err(|error| Error::Decode(error.to_string()))
    }

    /// The memberships of `community` that `account` holds at the head: the
    /// items of the community's collection in `CommunityMemberships` it owns,
    /// which [`Chain::vote`] names.
    pub async fn memberships(&self, account: AccountId32, community: u16) -> Result<Vec<u32>> {
        let pallet = "CommunityMemberships";
        let item = "Account";
        let map_keys = [hex0x(account.as_bytes()), community.to_string()];
        self.0
            .run(async move |state| {
                let fork = state.fork()?;
                let metadata = state.sube.metadata();
                let entry = metadata
                    .pallet_by_name(pallet)
                    .ok_or_else(|| Error::Decode(format!("no {pallet} pallet")))?;
                let prefix =
                    StorageKey::build_with_registry(&metadata.registry, entry, item, &map_keys)?
                        .key();
                let fork = fork.borrow();
                let view = fork
                    .view(fork.head_index())
                    .ok_or_else(|| Error::Decode("no head".into()))?;
                // `(owner, collection, item)`, each `Blake2_128Concat`: the
                // item, a `u32`, ends the key.
                view.keys_with_prefix(None, &prefix)
                    .into_iter()
                    .map(|key| {
                        key.last_chunk::<4>()
                            .map(|item| u32::from_le_bytes(*item))
                            .ok_or_else(|| Error::Decode("a membership key is too short".into()))
                    })
                    .collect()
            })
            .await
    }

    /// The native balance `account` can spend.
    pub async fn free_balance(&self, account: AccountId32) -> Result<u128> {
        self.0
            .run(async move |state| {
                let fork = state.fork()?;
                let metadata = state.sube.metadata();
                let system = metadata
                    .pallet_by_name("System")
                    .ok_or_else(|| Error::Decode("no System pallet".into()))?;
                let key = StorageKey::build_with_registry(
                    &metadata.registry,
                    system,
                    "Account",
                    &[hex0x(account.as_bytes())],
                )?
                .key();
                let fork = fork.borrow();
                let Some(info) = fork.storage(fork.head_index(), None, &key) else {
                    return Ok(0);
                };
                // AccountInfo { nonce: u32, consumers, providers, sufficients: u32, data: { free, .. } }
                let free = info
                    .get(16..32)
                    .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
                    .ok_or_else(|| Error::Decode("AccountInfo is too short".into()))?;
                Ok(u128::from_le_bytes(free))
            })
            .await
    }

    /// Run `reads` on the chain thread against the fork's head. Nothing else
    /// runs meanwhile, so what it reads is one state.
    pub async fn read<T, F>(&self, reads: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Reader<'_>) -> T + Send + 'static,
    {
        self.0
            .run(async move |state| {
                let mut reader = Reader {
                    fork: state.fork()?,
                    state,
                    tries: std::collections::BTreeMap::new(),
                };
                Ok(reads(&mut reader))
            })
            .await
    }

    /// Bring the fork's clock to `unix_ms`, the wall clock: the next blocks
    /// land there. Does nothing when the fork is not behind by a relay block.
    pub async fn follow_clock(&self, unix_ms: u64) -> Result<()> {
        self.0
            .run(async move |state| {
                loop {
                    let behind = unix_ms.saturating_sub(state.timestamp()?) / RELAY_BLOCK_MS;
                    let behind = u32::try_from(behind)
                        .map_err(|_| Error::Invalid("the fork is too far behind".into()))?;
                    match behind {
                        0 => return Ok(()),
                        // The scheduler serves a short gap within the block.
                        1..=SERVED_PER_BLOCK => {
                            let fork = state.fork()?;
                            fork.borrow_mut().time_travel(behind);
                            return State::seal(&fork);
                        }
                        // A long one takes more blocks, of a relay block each:
                        // jump short of the target by what they will add.
                        _ => state.advance((behind - 8) / 9 * 8)?,
                    }
                }
            })
            .await
    }
}

/// An asset for [`Mock::create_asset`] to create.
#[derive(Clone, Debug)]
pub struct NewAsset {
    /// The amount every account keeps.
    pub min_balance: u128,
    /// Its name.
    pub name: String,
    /// Its symbol.
    pub symbol: String,
    /// How many decimals its amounts have.
    pub decimals: u8,
}

/// What the chain records of an asset: the minimum every account keeps,
/// whether an account may hold it without other funds, and how to show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetInfo {
    /// The amount every account keeps.
    pub min_balance: u128,
    /// Whether an account may hold it without other funds.
    pub is_sufficient: bool,
    /// Its symbol, as the chain stores it; empty without metadata.
    pub symbol: Vec<u8>,
    /// How many decimals its amounts have; 0 without metadata.
    pub decimals: u8,
}

/// `asset` as the runtime's text format names it, for its storage keys and
/// calls: the key of `Assets.Asset` has the type of an asset ID.
pub(crate) fn asset_text(metadata: &sube::Metadata, asset: &AssetLocation) -> Result<String> {
    let assets = metadata
        .pallet_by_name("Assets")
        .ok_or_else(|| Error::Decode("no Assets pallet".into()))?;
    let entry = StorageKey::build_with_registry::<&str>(&metadata.registry, assets, "Asset", &[])?;
    let Some(KeyValue::Empty(ty)) = entry.args.first() else {
        return Err(Error::Decode("Assets.Asset has no asset key".into()));
    };
    let bytes = asset.encode();
    scales::to_text(&scales::Value::new(&bytes, *ty, &metadata.registry))
        .map_err(|error| Error::Decode(format!("asset ID: {error}")))
}

/// The key and value type of the `Assets` entry `item` at `keys`.
fn assets_entry(metadata: &sube::Metadata, item: &str, keys: &[String]) -> Result<StorageKey> {
    let assets = metadata
        .pallet_by_name("Assets")
        .ok_or_else(|| Error::Decode("no Assets pallet".into()))?;
    Ok(StorageKey::build_with_registry(
        &metadata.registry,
        assets,
        item,
        keys,
    )?)
}

/// A relay chain block, Kreivo's clock.
const RELAY_BLOCK_MS: u64 = sube::fork::SLOT_DURATION_MS;
/// Skipped relay blocks whose agendas the scheduler serves in one block.
const SERVED_PER_BLOCK: u32 = 24;
/// How far [`Mock::catch_up`] moves the clock at a time.
const STEP_MS: u64 = 60 * 60 * 1000;

/// The pallet's error a dry-run's dispatch failed with, as `Pallet::Error`.
fn dispatch_failure(metadata: &sube::Metadata, output: &[u8]) -> Option<String> {
    type Weight = (
        parity_scale_codec::Compact<u64>,
        parity_scale_codec::Compact<u64>,
    );
    /// `DispatchError::Module`.
    const MODULE: u8 = 3;
    // Ok(CallDryRunEffects { execution_result: Err(DispatchErrorWithPostInfo {
    //     post_info: { actual_weight: Option<Weight>, pays_fee }, error }), .. })
    let mut input = output.strip_prefix(&[0, 1])?;
    Option::<Weight>::decode(&mut input).ok()?;
    let (_pays, variant, pallet, error) = <(u8, u8, u8, [u8; 4])>::decode(&mut input).ok()?;
    if variant != MODULE {
        return None;
    }
    let pallet = metadata
        .pallets
        .iter()
        .find(|entry| entry.index == pallet)?;
    let sube::scales::TypeDef::Variant(errors) = metadata.registry.resolve(pallet.errors_ty?)?
    else {
        return None;
    };
    let error = errors.variant(error[0]).ok()?;
    Some(format!("{}::{}", pallet.name, error.name()))
}

/// Who a call of [`Mock::dispatch`] comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The chain's root.
    Root,
    /// This account, without its signature.
    Signed(AccountId32),
}

/// Reads of the fork's head, for [`Mock::read`].
pub struct Reader<'a> {
    state: &'a State,
    fork: SharedFork,
    /// Child trie of each contract read so far.
    tries: std::collections::BTreeMap<AccountId32, Vec<u8>>,
}

impl core::fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader<'_> {
    /// The value a contract stores under `key`, as its `get_storage` reads it.
    pub fn contract_storage(
        &mut self,
        contract: AccountId32,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let trie = if let Some(trie) = self.tries.get(&contract) {
            trie.clone()
        } else {
            let trie = self.state.contract_trie(&self.fork, contract)?;
            self.tries.insert(contract, trie.clone());
            trie
        };
        // pallet-contracts hashes a variable-length key with Blake2_128Concat.
        let hash: [u8; 16] = Blake2b::<U16>::digest(key).into();
        let hashed = [&hash[..], key].concat();
        let fork = self.fork.borrow();
        Ok(fork.storage(fork.head_index(), Some(&trie), &hashed))
    }

    /// Run a contract message as `caller` on the head, changing nothing.
    pub fn query(
        &mut self,
        caller: AccountId32,
        contract: AccountId32,
        input: &[u8],
    ) -> Result<crate::Returned> {
        let parameters = crate::contracts::call_parameters(caller, contract, input);
        let head = self.fork.borrow().head_index();
        let output = self
            .fork
            .borrow_mut()
            .call(head, "ContractsApi_call", &parameters)?;
        let (_, _, outcome) = decode_result(&output, |input| ExecReturnValue::decode(input))?;
        let value = outcome.map_err(Error::rejected)?;
        Ok(crate::Returned {
            reverted: value.flags & REVERT != 0,
            data: value.data,
        })
    }

    /// The hash of the code `contract` runs, as its `ContractInfoOf` names it.
    pub fn code_hash(&self, contract: AccountId32) -> Result<[u8; 32]> {
        let metadata = self.state.sube.metadata();
        let contracts = metadata
            .pallet_by_name("Contracts")
            .ok_or_else(|| Error::Decode("no Contracts pallet".into()))?;
        let entry = StorageKey::build_with_registry(
            &metadata.registry,
            contracts,
            "ContractInfoOf",
            &[hex0x(contract.as_bytes())],
        )?;
        let fork = self.fork.borrow();
        let info = fork
            .storage(fork.head_index(), None, &entry.key())
            .ok_or_else(|| Error::Invalid(format!("{contract} is not a contract")))?;
        // The code hash is an `H256`: a newtype around 32 bytes.
        let field = scales::Value::new(&info, entry.ty, &metadata.registry).field("code_hash");
        field
            .and_then(|hash| hash.inner().unwrap_or(hash).as_bytes())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .ok_or_else(|| Error::Decode("ContractInfo has no 32-byte code_hash".into()))
    }

    /// The head's time, in milliseconds since the Unix epoch.
    pub fn timestamp(&self) -> Result<u64> {
        self.state.timestamp()
    }

    /// What `account` holds of `asset`: its `Assets.Account` entry, whose
    /// `AssetAccount` starts with the balance, or 0 without one.
    pub fn asset_balance(&self, asset: AssetLocation, account: AccountId32) -> Result<u128> {
        let metadata = self.state.sube.metadata();
        let entry = assets_entry(
            metadata,
            "Account",
            &[asset_text(metadata, &asset)?, hex0x(account.as_bytes())],
        )?;
        let fork = self.fork.borrow();
        let Some(value) = fork.storage(fork.head_index(), None, &entry.key()) else {
            return Ok(0);
        };
        u128::decode(&mut &value[..]).map_err(|error| Error::Decode(error.to_string()))
    }

    /// What the chain records of `asset`, or `None` if it does not exist.
    pub fn asset_info(&self, asset: AssetLocation) -> Result<Option<AssetInfo>> {
        let metadata = self.state.sube.metadata();
        let id = [asset_text(metadata, &asset)?];
        let details = assets_entry(metadata, "Asset", &id)?;
        let described = assets_entry(metadata, "Metadata", &id)?;
        let fork = self.fork.borrow();
        let head = fork.head_index();
        let Some(value) = fork.storage(head, None, &details.key()) else {
            return Ok(None);
        };
        let invalid = |what: &str| Error::Decode(format!("Assets.{what} does not decode"));
        let value = scales::Value::new(&value, details.ty, &metadata.registry);
        let min_balance = value
            .field("min_balance")
            .and_then(|field| field.as_u128())
            .ok_or_else(|| invalid("Asset"))?;
        let is_sufficient = value
            .field("is_sufficient")
            .and_then(|field| field.as_bool())
            .ok_or_else(|| invalid("Asset"))?;
        let (symbol, decimals) = match fork.storage(head, None, &described.key()) {
            None => (Vec::new(), 0),
            Some(bytes) => {
                let value = scales::Value::new(&bytes, described.ty, &metadata.registry);
                let symbol = value
                    .field("symbol")
                    .and_then(|field| field.inner().unwrap_or(field).as_bytes())
                    .ok_or_else(|| invalid("Metadata"))?;
                let decimals = value
                    .field("decimals")
                    .and_then(|field| field.as_u8())
                    .ok_or_else(|| invalid("Metadata"))?;
                (symbol.to_vec(), decimals)
            }
        };
        Ok(Some(AssetInfo {
            min_balance,
            is_sufficient,
            symbol,
            decimals,
        }))
    }
}

#[derive(Decode)]
struct Instantiated {
    result: ExecReturnValue,
    account: [u8; 32],
}

impl From<sube::fork::Error> for Error {
    fn from(error: sube::fork::Error) -> Self {
        Self::Unavailable(error.to_string())
    }
}

impl State {
    fn fork(&self) -> Result<SharedFork> {
        self.sube.fork().cloned().ok_or(Error::NotAFork)
    }

    fn dev(&self) -> Result<sube::dev::Dev<'_>> {
        self.sube.dev().ok_or(Error::NotAFork)
    }

    fn seal(fork: &SharedFork) -> Result<()> {
        fork.borrow_mut().new_block()?;
        Ok(())
    }

    fn advance(&self, relay_blocks: u32) -> Result<()> {
        let fork = self.fork()?;
        self.dev()?.advance(relay_blocks)?;

        // The scheduler serves the agendas of the skipped relay blocks over
        // the next blocks and fills them while it does: transactions are
        // refused until it is done. Build those blocks now.
        let metadata = self.sube.metadata();
        let Some(behind) = metadata.pallet_by_name("Scheduler").and_then(|scheduler| {
            let no_keys: &[&str] = &[];
            StorageKey::build_with_registry(
                &metadata.registry,
                scheduler,
                "IncompleteSince",
                no_keys,
            )
            .ok()
        }) else {
            return Ok(());
        };
        let behind = behind.key();
        for _ in 0..relay_blocks / 8 + 8 {
            let caught_up = {
                let fork = fork.borrow();
                fork.storage(fork.head_index(), None, &behind).is_none()
            };
            if caught_up {
                break;
            }
            Self::seal(&fork)?;
        }
        Ok(())
    }

    /// Make room for a transaction the fork dropped as too heavy for its
    /// block: build that block without it. Returns whether it did, so that the
    /// transaction can be tried again.
    ///
    /// A block that changes the collators' session, or in which the scheduler
    /// still serves agendas, carries much mandatory weight. A transaction may
    /// not fit beside it, and the fork would build the same block for every
    /// retry. Built empty, the next block has room.
    pub(crate) fn make_room(&self, error: &Error) -> bool {
        let Ok(fork) = self.fork() else {
            return false;
        };
        if !too_heavy_for_its_block(error) {
            return false;
        }
        match Self::seal(&fork) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "the fork could not build an empty block");
                false
            }
        }
    }

    fn endow(&self, account: AccountId32, free: u128) -> Result<()> {
        self.dev()?
            .endow(account.as_bytes(), free)
            .map_err(|error| match error {
                // An account that exists, or an issuance that would overflow.
                sube::Error::OperationFailed(reason) => Error::Invalid(reason),
                error => error.into(),
            })?;
        Self::seal(&self.fork()?)
    }

    fn upload(&self, owner: AccountId32, code: &[u8]) -> Result<[u8; 32]> {
        const ENFORCED: u8 = 0;
        let fork = self.fork()?;
        // ContractsApi::upload_code(origin, code, storage_deposit_limit, determinism)
        let parameters = (owner.as_bytes(), code, None::<u128>, ENFORCED).encode();
        // Try it first: only an accepted upload gets its changes kept.
        let head = fork.borrow().head_index();
        let output = fork
            .borrow_mut()
            .call(head, "ContractsApi_upload_code", &parameters)?;
        // Result<CodeUploadReturnValue { code_hash, deposit }, DispatchError>
        let uploaded = match output.split_first() {
            Some((0, mut value)) => <([u8; 32], u128)>::decode(&mut value)
                .map_err(|error| Error::Decode(error.to_string()))?,
            _ => return Err(Error::rejected(format!("upload: {}", hex0x(&output)))),
        };
        fork.borrow_mut()
            .call_mut("ContractsApi_upload_code", &parameters)?;
        Self::seal(&fork)?;
        Ok(uploaded.0)
    }

    fn deploy(
        &self,
        deployer: AccountId32,
        code: &[u8],
        input: &[u8],
        salt: &[u8],
        gas: Weight,
    ) -> Result<AccountId32> {
        const UPLOAD: u8 = 0;
        let fork = self.fork()?;
        // ContractsApi::instantiate(origin, value, gas_limit, storage_deposit_limit, code, data, salt)
        let parameters = (
            deployer.as_bytes(),
            0_u128,
            Some(gas),
            None::<u128>,
            (UPLOAD, code),
            input,
            salt,
        )
            .encode();
        // Try it first: only a constructor that succeeds gets its changes kept.
        let head = fork.borrow().head_index();
        let output = fork
            .borrow_mut()
            .call(head, "ContractsApi_instantiate", &parameters)?;
        let (_, _, outcome) = decode_result(&output, |input| Instantiated::decode(input))?;
        let created = outcome.map_err(|error| Error::rejected(format!("instantiate: {error}")))?;
        if created.result.flags & REVERT != 0 {
            return Err(Error::rejected(format!(
                "constructor reverted: {}",
                hex0x(&created.result.data)
            )));
        }
        fork.borrow_mut()
            .call_mut("ContractsApi_instantiate", &parameters)?;
        Self::seal(&fork)?;
        Ok(AccountId32::from_bytes(created.account))
    }

    /// Dispatch `call` as Root, through the runtime's dry-run API, and keep
    /// what it changed. No account can do this on Kreivo.
    fn root(&self, call: &[u8]) -> Result<()> {
        self.dispatch_as(&Origin::Root, call)
    }

    /// Dispatch `call` with `origin`, through the runtime's dry-run API, and
    /// keep what it changed, without any signature.
    fn dispatch_as(&self, origin: &Origin, call: &[u8]) -> Result<()> {
        /// The XCM version of the messages the dry-run would report.
        const XCM_VERSION: u32 = 5;
        // `OriginCaller::system(RawOrigin::Root | Signed(account))`.
        let origin = match origin {
            Origin::Root => vec![0, 0],
            Origin::Signed(account) => [&[0, 1][..], account.as_bytes()].concat(),
        };
        let fork = self.fork()?;
        // DryRunApi::dry_run_call(origin, call, result_xcms_version)
        let parameters = [&origin[..], call, &XCM_VERSION.encode()].concat();
        let head = fork.borrow().head_index();
        let output = fork
            .borrow_mut()
            .call(head, "DryRunApi_dry_run_call", &parameters)?;
        // Result<CallDryRunEffects { execution_result: Result<..>, .. }, Error>
        if !matches!(output.as_slice(), [0, 0, ..]) {
            let reason = dispatch_failure(self.sube.metadata(), &output)
                .unwrap_or_else(|| hex0x(output.get(..output.len().min(48)).unwrap_or_default()));
            return Err(Error::rejected(format!("privileged call: {reason}")));
        }
        fork.borrow_mut()
            .call_mut("DryRunApi_dry_run_call", &parameters)?;
        Self::seal(&fork)
    }

    fn create_asset(&self, asset: AssetLocation, owner: AccountId32, new: &NewAsset) -> Result<()> {
        let fork = self.fork()?;
        let metadata = self.sube.metadata();
        let id = [asset_text(metadata, &asset)?];
        let entry = assets_entry(metadata, "Asset", &id)?;
        let key = entry.key();
        {
            let fork = fork.borrow();
            if fork.storage(fork.head_index(), None, &key).is_some() {
                return Err(Error::Invalid("the asset already exists".into()));
            }
        }
        let owner = hex0x(owner.as_bytes());
        let details = format!(
            "(owner:{owner};issuer:{owner};admin:{owner};freezer:{owner};supply:0;deposit:0;\
             min_balance:{};is_sufficient:true;accounts:0;sufficients:0;approvals:0;\
             status:AssetStatus::Live)",
            new.min_balance
        );
        let value = scales::from_text(&details, &metadata.registry, entry.ty)
            .map_err(|error| Error::Invalid(format!("AssetDetails: {error}")))?;
        let described = assets_entry(metadata, "Metadata", &id)?;
        let text = format!(
            "(deposit:0;name:{};symbol:{};decimals:{};is_frozen:false)",
            hex0x(new.name.as_bytes()),
            hex0x(new.symbol.as_bytes()),
            new.decimals
        );
        let description = scales::from_text(&text, &metadata.registry, described.ty)
            .map_err(|error| Error::Invalid(format!("AssetMetadata: {error}")))?;
        let mut diff = Diff::default();
        diff.insert(key, value);
        diff.insert(described.key(), description);
        fork.borrow_mut().set_storage(diff)?;
        Self::seal(&fork)
    }

    /// The head's `Timestamp.Now`.
    fn timestamp(&self) -> Result<u64> {
        Ok(self.dev()?.timestamp()?)
    }

    /// The child trie that holds `contract`'s storage.
    fn contract_trie(&self, fork: &SharedFork, contract: AccountId32) -> Result<Vec<u8>> {
        let metadata = self.sube.metadata();
        let contracts = metadata
            .pallet_by_name("Contracts")
            .ok_or_else(|| Error::Decode("no Contracts pallet".into()))?;
        let key = StorageKey::build_with_registry(
            &metadata.registry,
            contracts,
            "ContractInfoOf",
            &[hex0x(contract.as_bytes())],
        )?
        .key();
        let fork = fork.borrow();
        let info = fork
            .storage(fork.head_index(), None, &key)
            .ok_or_else(|| Error::Invalid(format!("{contract} is not a contract")))?;
        // ContractInfo starts with its `trie_id`.
        Vec::<u8>::decode(&mut &info[..])
            .map_err(|error| Error::Decode(format!("ContractInfo: {error}")))
    }

    /// Log the head's state when the fork dropped `extrinsic` while building
    /// its block, after validation had accepted it. The block it was dropped
    /// from is discarded: the weights read are the head's, the last block
    /// built, and the pending relay blocks are the jump that block was given.
    /// A refusal at validation is worded "invalid transaction: ..." and is not
    /// logged. Reads that fail log as missing.
    pub(crate) fn note_dropped(&mut self, extrinsic: &sube::EncodedExtrinsic, error: &Error) {
        let Error::Rejected { reason, .. } = error else {
            return;
        };
        let Ok(fork) = self.fork() else { return };
        if reason.starts_with("invalid transaction:") {
            return;
        }
        let value = |pallet: &str, item: &str| -> Option<Vec<u8>> {
            let metadata = self.sube.metadata();
            let entry = metadata.pallet_by_name(pallet)?;
            let no_keys: &[&str] = &[];
            let key = StorageKey::build_with_registry(&metadata.registry, entry, item, no_keys)
                .ok()?
                .key();
            let fork = fork.borrow();
            fork.storage(fork.head_index(), None, &key)
        };
        let u32_of = |bytes: Option<Vec<u8>>| bytes.and_then(|b| u32::decode(&mut &b[..]).ok());
        let incomplete_since = u32_of(value("Scheduler", "IncompleteSince"));
        let block_weight_mode = value("ParachainSystem", "BlockWeightMode").map(|b| hex0x(&b));
        // PerDispatchClass<Weight>: normal, operational, mandatory.
        let block_weight = value("System", "BlockWeight")
            .and_then(|b| <[Compact<u64>; 6]>::decode(&mut &b[..]).ok())
            .map(|w| format!("{:?}", w.map(|part| part.0)));
        // Negative when the head is ahead of the wall clock.
        let behind_ms = self.timestamp().ok().and_then(|head| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            Some(i128::try_from(now.as_millis()).ok()? - i128::from(head))
        });
        // TransactionPaymentApi::query_info(extrinsic, len) ->
        // RuntimeDispatchInfo { weight, class, partial_fee }.
        let declared = u32::try_from(extrinsic.bytes.len()).ok().and_then(|len| {
            let parameters = [&extrinsic.bytes[..], &len.encode()].concat();
            let head = fork.borrow().head_index();
            let output = fork
                .borrow_mut()
                .call(head, "TransactionPaymentApi_query_info", &parameters)
                .ok()?;
            let (ref_time, proof_size, class) =
                <(Compact<u64>, Compact<u64>, u8)>::decode(&mut &output[..]).ok()?;
            Some(format!("{}/{} class {class}", ref_time.0, proof_size.0))
        });
        let fork = fork.borrow();
        let (relay_number, _) = fork.relay_clock();
        tracing::warn!(
            call = %format_args!("{}/{}", extrinsic.call.pallet, extrinsic.call.call),
            %reason,
            head = fork.head().number,
            blocks_built = fork.blocks().len().saturating_sub(1),
            relay_number,
            pending_relay_blocks = fork.next_relay_number().saturating_sub(relay_number),
            ?incomplete_since,
            ?behind_ms,
            ?block_weight_mode,
            ?block_weight,
            ?declared,
            len = extrinsic.bytes.len(),
            "the fork dropped a transaction while building its block"
        );
    }

    fn save(&self, path: &std::path::Path) -> Result<()> {
        Ok(self.fork()?.borrow().snapshot().save(path)?)
    }
}

/// Whether a block refused the transaction for lack of room: the fork words
/// that refusal, with no validity, as `Invalid::ExhaustsResources`. A refusal
/// at validation is worded "invalid transaction: ..." and does not count.
fn too_heavy_for_its_block(error: &Error) -> bool {
    matches!(error, Error::Rejected { reason, .. } if reason.starts_with("Invalid::ExhaustsResources"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_storage_key_is_hashed_with_blake2b_128() {
        use blake2::{Blake2b, Digest, digest::consts::U16};
        // The reference value from Python's hashlib.blake2b(digest_size=16).
        let hash: [u8; 16] = Blake2b::<U16>::digest(b"abc").into();
        assert_eq!(
            hash,
            [
                0xcf, 0x4a, 0xb7, 0x91, 0xc6, 0x2b, 0x8d, 0x2b, 0x21, 0x09, 0xc9, 0x02, 0x75, 0x28,
                0x78, 0x16
            ]
        );
    }

    use super::*;

    #[test]
    fn only_a_block_without_room_makes_room() {
        let rejected = |reason: &str| Error::rejected(reason.to_owned());
        assert!(too_heavy_for_its_block(&rejected(
            "Invalid::ExhaustsResources"
        )));
        assert!(!too_heavy_for_its_block(&rejected(
            "invalid transaction: Invalid::ExhaustsResources"
        )));
        assert!(!too_heavy_for_its_block(&rejected(
            "Invalid::Payment (0x0001)"
        )));
    }
}
