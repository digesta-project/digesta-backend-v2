# The project's commands; `just` lists them. CI runs `check`, `fork` and
# `dependencies` (.github/workflows/verify.yml).

set shell := ["bash", "-euo", "pipefail", "-c"]

# The versions CI installs, with `just setup security`.
cargo_deny := "0.20.2"
cargo_audit := "0.23.0"

compose := "docker compose -f tools/compose.yaml"

[private]
default:
    @just --list

# Add rustfmt and Clippy to the pinned toolchain; `security` adds cargo-deny and cargo-audit.
setup what="":
    rustup component add rustfmt clippy
    if [[ "{{ what }}" == security ]]; then \
      cargo install --locked cargo-deny --version {{ cargo_deny }}; \
      cargo install --locked cargo-audit --version {{ cargo_audit }}; \
    fi

# Formatting, Clippy, the tests on a disposable PostgreSQL, doctests and the build.
check: (require "cargo" "python3") postgres
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    python3 tools/test_postgres.py cargo test --workspace --all-targets --all-features --locked
    cargo test --workspace --all-features --doc --locked
    cargo build --workspace --all-targets --all-features --locked

# The API on a fork of Kreivo: fork tests and end-to-end scenarios, from a snapshot.
fork snapshot=env("KREIVO_FORK_SNAPSHOT", ""): (require "cargo" "python3" "initdb" "pg_ctl" "psql")
    #!/usr/bin/env bash
    set -euo pipefail
    # A relative path is the caller's, not the justfile's directory's.
    snapshot="$(cd "{{ invocation_directory() }}" && realpath -e -- "{{ snapshot }}" 2>/dev/null)" && [[ -f "$snapshot" ]] \
      || { echo "give a snapshot of Kreivo, or set KREIVO_FORK_SNAPSHOT (see CONTRIBUTING.md)" >&2; exit 1; }
    # Every start of a fork brings its clock to today. Do it once, on a copy.
    caught_up="$(mktemp -d)"
    trap 'rm -r "$caught_up"' EXIT
    cargo run -p kreivo --all-features --release --locked --example catch_up -- "$snapshot" "$caught_up/kreivo.snap"
    export KREIVO_FORK_SNAPSHOT="$caught_up/kreivo.snap"
    cargo test -p kreivo --all-features --release --locked -- --include-ignored
    cargo test -p chain-provider --features fork --release --locked -- --include-ignored
    # Cargo builds a package's examples with its tests: this leaves the
    # soft_passkey example, the scenarios' passkey, beside the API.
    python3 tools/test_postgres.py cargo test -p api --release --locked -- --ignored on_a_fork
    {{ just_executable() }} e2e "$KREIVO_FORK_SNAPSHOT"

# The end-to-end scenarios, without and with a community that pays the fees. A
# snapshot brought to today (`fork` makes one) saves each start catching up.
e2e snapshot=env("KREIVO_FORK_SNAPSHOT", ""): (require "cargo" "python3" "initdb" "pg_ctl" "psql")
    #!/usr/bin/env bash
    set -euo pipefail
    # A relative path is the caller's, not the justfile's directory's.
    snapshot="$(cd "{{ invocation_directory() }}" && realpath -e -- "{{ snapshot }}" 2>/dev/null)" && [[ -f "$snapshot" ]] \
      || { echo "give a snapshot of Kreivo, or set KREIVO_FORK_SNAPSHOT (see CONTRIBUTING.md)" >&2; exit 1; }
    cargo build -p api --release --locked
    cargo test -p api --release --locked --no-run
    target="$(cargo metadata --no-deps --format-version 1 --locked | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
    env -u KREIVO_COMMUNITY -u KREIVO_COMMUNITY_GOVERNANCE python3 tools/e2e.py --binaries "$target/release" --kreivo-snapshot "$snapshot"
    # Compose's default: a community that pays fees and does not govern.
    env -u KREIVO_COMMUNITY_GOVERNANCE KREIVO_COMMUNITY=4242 \
      python3 tools/e2e.py --binaries "$target/release" --kreivo-snapshot "$snapshot"
    # The community governs disputes, on a short track, so that referenda end
    # within the scenario.
    KREIVO_COMMUNITY=4242 KREIVO_COMMUNITY_GOVERNANCE=true \
      KREIVO_COMMUNITY_TRACK=prepare=2,decision=20,confirm=2,approval=50-50,support=1-1 \
      python3 tools/e2e.py --binaries "$target/release" --kreivo-snapshot "$snapshot" --scenario exercise_dispute

# cargo-deny and cargo-audit; fails if either fails.
dependencies:
    #!/usr/bin/env bash
    result=0
    cargo deny --locked check || result=1
    cargo audit || result=1
    exit "$result"

# Compose and gateway checks (synthetic values, no secrets), then the API image.
containers:
    python3 tools/check_compose.py
    docker build -f tools/Dockerfile --target api -t digesta-api:verification .

# Start the local stack (see docs/operations.md for its environment).
up:
    {{ compose }} up --build -d --wait

# Stop the local stack; its data stays.
down:
    {{ compose }} down

[private]
require +tools:
    #!/usr/bin/env bash
    for tool in {{ tools }}; do
      command -v "$tool" >/dev/null || { echo "missing: $tool (see CONTRIBUTING.md)" >&2; exit 1; }
    done

# The PostgreSQL server tools, unless TEST_ADAPTER_DATABASE_URL names a test database.
[private]
postgres:
    #!/usr/bin/env bash
    [[ -n "${TEST_ADAPTER_DATABASE_URL:-}" ]] || {{ just_executable() }} require initdb pg_ctl psql
