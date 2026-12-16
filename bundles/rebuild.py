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
# The WASM depends on the build's paths and toolchain (#98), so every build,
# the pinned one included, runs in the image of Containerfile, with the source
# and the output at these paths.
SOURCE = "/contracts"
OUTPUT = "/out"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def engine():
    chosen = os.environ.get("CONTAINER_ENGINE") or ("podman" if shutil.which("podman") else "docker")
    if not shutil.which(chosen):
        raise SystemExit("podman or docker is required")
    return chosen


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local checkout of the canonical contracts repository")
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
    checkout = str(args.source.resolve())
    commit = manifest["sourceCommit"]
    if args.pin:
        commit = subprocess.run(["git", "-C", checkout, "rev-parse", "--verify", args.pin + "^{commit}"],
                                capture_output=True, text=True, check=True).stdout.strip()

    container = engine()
    image = f"digesta-contracts:{toolchain['cargoContractRevision'][:12]}"
    subprocess.run([container, "build", "--platform", "linux/amd64", "--tag", image,
                    "--build-arg", f"CARGO_CONTRACT_REVISION={toolchain['cargoContractRevision']}",
                    "--file", str(HERE / "Containerfile"), str(HERE)], check=True)
    user = ["--user", f"{os.getuid()}:{os.getgid()}"]
    if container == "podman":
        user.insert(0, "--userns=keep-id")

    with tempfile.TemporaryDirectory(prefix="ink-v5-rebuild-") as temporary:
        directory = Path(temporary)
        source, output = directory / "source", directory / "out"
        output.mkdir()
        archive = directory / "source.tar"
        with archive.open("wb") as target:
            subprocess.run(["git", "-C", checkout, "archive", commit], stdout=target, check=True)
        with tarfile.open(archive) as tar:
            tar.extractall(source, filter="data")

        def run(*command, network=False, capture=False):
            # The source is read-only: a build cannot change its lock file.
            # Only fetching reaches the network.
            return subprocess.run(
                [container, "run", "--rm", "--platform", "linux/amd64", *user,
                 *([] if network else ["--network", "none"]),
                 "--volume", f"{source}:{SOURCE}:ro,Z", "--volume", f"{output}:{OUTPUT}:Z",
                 "--env", f"HOME={OUTPUT}", "--env", f"CARGO_HOME={OUTPUT}/cargo",
                 "--env", f"CARGO_TARGET_DIR={OUTPUT}/target", "--workdir", SOURCE, image, *command],
                stdout=subprocess.PIPE if capture else None, text=True, check=True).stdout

        versions = run("sh", "-c", "rustc --version && cargo contract --version", capture=True)
        if f"rustc {toolchain['rust']} " not in versions or f"contract {toolchain['cargoContract']}-" not in versions:
            raise SystemExit(f"The image is not the manifest's toolchain: {versions.strip()}")

        lock = digest(source / "Cargo.lock")
        if not args.pin and (digest(HERE / "contracts.lock") != manifest["lockSha256"]
                             or lock != manifest["lockSha256"]):
            raise SystemExit("Shared build lock mismatch")
        # Fetch by the lock files, the contracts' and the standard library's
        # that cargo-contract builds, then build offline.
        run("sh", "-c", 'cargo fetch --locked && RUSTC_BOOTSTRAP=1 cargo fetch --locked --manifest-path '
            '"$(rustc --print sysroot)/lib/rustlib/src/rust/library/Cargo.toml"', network=True)
        built = {}
        for name, entry in manifest["contracts"].items():
            if args.contract and name not in args.contract:
                continue
            run("bash", f"{SOURCE}/build.sh", name, "--offline")
            artifact_name = name.replace("-", "_")
            result = output / "target" / name / "ink" / artifact_name / f"{artifact_name}.contract"
            bundle = json.loads(result.read_text())
            if args.pin:
                built[name] = directory / f"{name}.contract"
                shutil.copyfile(result, built[name])
                entry["artifactSha256"] = digest(result)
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
        if args.pin:
            for name, path in built.items():
                shutil.copyfile(path, HERE / f"{name}.contract")
            shutil.copyfile(source / "Cargo.lock", HERE / "contracts.lock")
            manifest["sourceCommit"] = commit
            manifest["lockSha256"] = lock
            (HERE / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
            print(f"pinned {commit}", flush=True)


if __name__ == "__main__":
    main()
