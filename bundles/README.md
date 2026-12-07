# Contract bundles

The Dao and Project contracts that the API deploys on a fork of Kreivo.

| File | What it is |
|---|---|
| `dao.contract`, `project.contract` | ink! 5 bundles: the WASM and its metadata |
| `manifest.json` | The source repository and commit, the toolchain, and each bundle's SHA-256 and WASM hash |
| `contracts.lock` | The `Cargo.lock` of the contracts at that commit |

The API reads the bundles from `KREIVO_CONTRACTS_DIR`; the API image holds
them in `/app/bundles`. The fork tests of `kreivo`, `chain-provider` and `api`
and `scripts/poc-e2e.py` read them here.

The bundles keep the contributor metadata they were built with. Editing it
changes their code hash, and a saved fork starts again only with the bundles
it was deployed from.

## Rebuild

`rebuild.py` builds the contracts from a checkout of the source repository at
the manifest's commit and checks that the lock file, the WASM and the
metadata match the files here. It changes nothing in this directory. Install
cargo-contract at the revision the manifest names and use a `TMPDIR` on disk:

```sh
cargo +stable install --git https://github.com/use-ink/cargo-contract \
  --rev 7cc1c1a121d137f08384eed0dd9108e6f619c832 --locked
python3 bundles/rebuild.py /path/to/contracts --offline
```

To take a new commit of the contracts, build them there, copy the bundles and
the lock file here, update `manifest.json`, and run `rebuild.py`.
