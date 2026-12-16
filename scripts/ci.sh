#!/usr/bin/env bash
# The checks CI runs, runnable the same way on any Linux or macOS machine,
# so that "passes locally" and "passes in the pipeline" mean one thing.
#
#   scripts/ci.sh            # check + versions: what to run before pushing
#   scripts/ci.sh check      # fmt, clippy (-D warnings), tests
#   scripts/ci.sh msrv       # the tests on the oldest Rust Cargo.toml claims
#   scripts/ci.sh drift      # regenerate keyword_types.rs and diff it
#   scripts/ci.sh versions   # the Rust version is named the same everywhere
#   scripts/ci.sh all        # everything above
#
# Needs rustup (msrv installs the old toolchain) and, for drift, python3
# and network access to PyPI. Written for bash 3.2, which macOS still ships.
set -euo pipefail

venv="" # drift's scratch virtualenv, removed on exit
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

step() { printf '\n==> %s\n' "$*"; }
fail() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

check() {
    step "cargo fmt --check"
    cargo fmt --all --check
    step "cargo clippy"
    cargo clippy --all-targets --locked -- -D warnings
    step "cargo test"
    cargo test --locked
}

# The `rust-version` from Cargo.toml.
msrv_version() {
    sed -nE 's/^rust-version = "([0-9.]+)"/\1/p' Cargo.toml | head -1
}

msrv() {
    local version
    version="$(msrv_version)"
    [ -n "$version" ] || fail "no rust-version in Cargo.toml"
    step "tests on Rust $version (rust-version in Cargo.toml)"
    rustup toolchain install "$version" --profile minimal --no-self-update
    # A target dir of its own, so the two compilers do not keep
    # invalidating each other's build cache.
    CARGO_TARGET_DIR="$root/target/msrv" cargo "+$version" test --locked
}

# keyword_types.rs is generated from ansible-core and committed. Rebuild it
# with the ansible-core its header names and fail on any difference: that
# catches a hand edit, and a generator change nobody re-ran.
drift() {
    local file=src/ansible/keyword_types.rs core
    core="$(sed -nE 's/^\/\/! Source: ansible-doc \[core ([0-9.]+)\].*/\1/p' "$file" | head -1)"
    [ -n "$core" ] || fail "$file does not say which ansible-core made it"
    step "regenerate $file with ansible-core $core"
    venv="$(mktemp -d "${TMPDIR:-/tmp}/alint-drift.XXXXXX")"
    trap 'rm -rf "$venv"' EXIT
    python3 -m venv "$venv"
    "$venv/bin/pip" install --quiet --disable-pip-version-check "ansible-core==$core"
    PATH="$venv/bin:$PATH" python3 tools/gen-keyword-types.py >"$venv/keyword_types.rs"
    if ! diff -u "$file" "$venv/keyword_types.rs"; then
        fail "$file is not what tools/gen-keyword-types.py makes from ansible-core $core"
    fi
    echo "no drift"
}

# rust-toolchain.toml is the source of truth; .tool-versions (asdf) and the
# dev container must name the same release.
versions() {
    step "Rust version consistency"
    local pinned asdf container ok=1
    pinned="$(sed -nE 's/^channel = "([^"]+)"/\1/p' rust-toolchain.toml)"
    asdf="$(sed -nE 's/^rust ([^ ]+)$/\1/p' .tool-versions)"
    container="$(sed -nE 's/^ARG RUST_VERSION=(.+)$/\1/p' container/Dockerfile)"
    echo "rust-toolchain.toml:  $pinned"
    echo ".tool-versions:       $asdf"
    echo "container/Dockerfile: $container"
    [ -n "$pinned" ] || fail "no channel in rust-toolchain.toml"
    [ "$asdf" = "$pinned" ] || ok=0
    [ "$container" = "$pinned" ] || ok=0
    [ "$ok" = 1 ] || fail "bump them together; rust-toolchain.toml is the reference"
}

if [ $# -eq 0 ]; then
    set -- check versions
fi
for task in "$@"; do
    case "$task" in
    check | msrv | drift | versions) "$task" ;;
    all)
        versions
        check
        msrv
        drift
        ;;
    *) fail "unknown task '$task' (check, msrv, drift, versions, all)" ;;
    esac
done
