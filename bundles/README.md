# Contract bundles

The Dao and Project contracts that the API deploys on a fork of Kreivo.

| File | What it is |
|---|---|
| `dao.contract`, `project.contract` | ink! 5 bundles: the WASM and its metadata |
| `manifest.json` | The source repository and commit, the toolchain, and each bundle's SHA-256 and WASM hash |
| `contracts.lock` | The `Cargo.lock` of the contracts at that commit |

The API reads the bundles from `KREIVO_CONTRACTS_DIR`; the API image holds
them in `/app/bundles`. The fork tests of `kreivo`, `chain-provider` and `api`
and `tools/e2e.py` read them here.

The bundles keep the contributor metadata they were built with. Editing it
changes their code hash, and a saved fork starts again only with the bundles
it was deployed from.

## Rebuild

`rebuild.py` builds the contracts from a checkout of the source repository at
the manifest's commit and checks that the lock file, the WASM and the
metadata match the files here. It changes nothing in this directory. It needs
podman or docker (`CONTAINER_ENGINE` chooses) and a `TMPDIR` on disk:

```sh
python3 bundles/rebuild.py /path/to/contracts
```

The WASM depends on more than the source: on the absolute paths of the build
and on the machine, in ways not fully known (#98). So every build runs in the
image of `Containerfile`, Rust 1.88.0 for linux/amd64 with cargo-contract at
the manifest's revision, with the source at `/contracts` and the output at
`/out`. To take a new commit of the contracts, pin it with the same script:

```sh
python3 bundles/rebuild.py /path/to/contracts --pin <commit>
```

It replaces the bundles, `contracts.lock` and `manifest.json` here. The
`Bundles` workflow rebuilds them on every change to this directory, and
weekly.
