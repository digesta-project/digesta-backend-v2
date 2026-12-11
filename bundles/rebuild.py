#!/usr/bin/env python3
"""Build the contract bundles from a commit of the contracts: check that the
pinned ones match, or pin new ones. Publish nothing."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
# The Project's WASM depends on the absolute path of its source (#98), so
# every build, the pinned one included, runs from this path.
SOURCE = Path("/tmp/digesta-contracts")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local checkout of the canonical contracts repository")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--contract", action="append", help="check only a named bundle; repeat to select several")
    parser.add_argument("--pin", metavar="COMMIT",
                        help="build this commit and replace the bundles, the lock and the manifest here")
    args = parser.parse_args()
    manifest = json.loads((HERE / "manifest.json").read_text())
    if args.contract and set(args.contract) - manifest["contracts"].keys():
        raise SystemExit("Unknown contract bundle")
    if args.pin and args.contract:
        raise SystemExit("--pin builds every bundle")
    toolchain = manifest["contractToolchain"]
    version = subprocess.run(["cargo", "+" + toolchain["rust"], "contract", "--version"],
                             capture_output=True, text=True, check=True).stdout
    # build.sh picks the Rust toolchain; the cargo-contract installed must be the manifest's.
    if f"contract {toolchain['cargoContract']}-" not in version:
        raise SystemExit(f"cargo-contract {toolchain['cargoContract']} is required, found: {version.strip()}")
    checkout = str(args.source.resolve())
    commit = manifest["sourceCommit"]
    if args.pin:
        commit = subprocess.run(["git", "-C", checkout, "rev-parse", "--verify", args.pin + "^{commit}"],
                                capture_output=True, text=True, check=True).stdout.strip()
    try:
        SOURCE.mkdir()
    except FileExistsError:
        raise SystemExit(f"{SOURCE} exists: another build is running, or remove it") from None
    try:
        with tempfile.TemporaryDirectory(prefix="ink-v5-rebuild-") as temporary:
            directory = Path(temporary)
            archive = directory / "source.tar"
            with archive.open("wb") as target:
                subprocess.run(["git", "-C", checkout, "archive", commit], stdout=target, check=True)
            with tarfile.open(archive) as source:
                source.extractall(SOURCE, filter="data")
            source_lock = SOURCE / "Cargo.lock"
            lock = digest(source_lock)
            if not args.pin and (digest(HERE / "contracts.lock") != manifest["lockSha256"]
                                 or lock != manifest["lockSha256"]):
                raise SystemExit("Shared build lock mismatch")
            built = {}
            for name, entry in manifest["contracts"].items():
                if args.contract and name not in args.contract:
                    continue
                command = ["bash", str(SOURCE / "build.sh"), name]
                if args.offline:
                    command.append("--offline")
                # Never reuse an application's target directory for the contract toolchain.
                environment = dict(os.environ, CARGO_TARGET_DIR=str(directory / "target"))
                subprocess.run(command, env=environment, check=True)
                if digest(source_lock) != lock:
                    raise SystemExit(f"{name}: build changed the lockfile")
                artifact_name = name.replace("-", "_")
                output = directory / "target" / name / "ink" / artifact_name / f"{artifact_name}.contract"
                bundle = json.loads(output.read_text())
                if args.pin:
                    built[name] = directory / f"{name}.contract"
                    shutil.copyfile(output, built[name])
                    entry["artifactSha256"] = digest(output)
                    entry["wasmBlake2b256"] = bundle["source"]["hash"]
                    print(f"{name}: built {bundle['source']['hash']}", flush=True)
                else:
                    pinned = json.loads((HERE / f"{name}.contract").read_text())
                    if bundle["source"]["hash"] != entry["wasmBlake2b256"]:
                        raise SystemExit(f"{name}: WASM differs from the pinned bundle")
                    for key in ["spec", "types", "storage", "version"]:
                        if bundle[key] != pinned[key]:
                            raise SystemExit(f"{name}: {key} metadata differs")
                    print(f"{name}: pinned WASM and ABI reproduced", flush=True)
                # build.sh isolates each contract so buffer checks cannot clean its siblings.
                shutil.rmtree(directory / "target" / name)
            if args.pin:
                for name, path in built.items():
                    shutil.copyfile(path, HERE / f"{name}.contract")
                shutil.copyfile(source_lock, HERE / "contracts.lock")
                manifest["sourceCommit"] = commit
                manifest["lockSha256"] = lock
                (HERE / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
                print(f"pinned {commit}", flush=True)
    finally:
        shutil.rmtree(SOURCE, ignore_errors=True)


if __name__ == "__main__":
    main()
