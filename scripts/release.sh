#!/usr/bin/env bash
# Build the release binaries and pack them into dist/, with checksums.
#
#   scripts/release.sh
#
# One machine builds every target, through cargo-zigbuild (zig supplies
# the linker and C runtime for each), so the result does not depend on
# which distribution the build ran on:
#
#   x86_64/aarch64-unknown-linux-gnu  linked against glibc 2.17, so they
#       run on any Linux from RHEL/CentOS 7, Ubuntu 14.04, Debian 8 on.
#       Not musl: musl's allocator made `-j8` six times slower than `-j1`,
#       and mimalloc, the usual cure, tripled peak memory.
#   aarch64/x86_64-apple-darwin       macOS 11 / 10.12 and later. Built
#       on Linux, so check one on a Mac before announcing a release.
#
# Needs rustup, python3, and on PATH: cargo-zigbuild and zig (CI installs
# the versions in .forgejo/workflows/release.yml).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

version="$(sed -nE 's/^version = "([^"]+)"/\1/p' Cargo.toml | head -1)"
[ -n "$version" ] || {
    echo "error: no version in Cargo.toml" >&2
    exit 1
}
# On a tag push, the tag must be the version being built.
if [ -n "${GITHUB_REF_NAME:-}" ] && [ "${GITHUB_REF_NAME}" != "v$version" ]; then
    echo "error: tag ${GITHUB_REF_NAME} does not match Cargo.toml version $version" >&2
    exit 1
fi

# target, then what to hand zigbuild (a glibc floor), then the oldest macOS.
targets="
x86_64-unknown-linux-gnu x86_64-unknown-linux-gnu.2.17 -
aarch64-unknown-linux-gnu aarch64-unknown-linux-gnu.2.17 -
aarch64-apple-darwin aarch64-apple-darwin 11.0
x86_64-apple-darwin x86_64-apple-darwin 10.12
"

# The newest GLIBC_x.y symbol version an ELF binary asks for.
newest_glibc() {
    python3 - "$1" <<'EOF'
import re, sys
data = open(sys.argv[1], "rb").read()
found = re.findall(rb"GLIBC_([0-9]+(?:\.[0-9]+)+)", data)
versions = [tuple(int(part) for part in v.split(b".")) for v in found]
print(".".join(map(str, max(versions))) if versions else "none")
EOF
}

rm -rf dist
mkdir -p dist
while read -r target zig_target macos; do
    [ -n "$target" ] || continue
    printf '\n==> %s\n' "$target"
    rustup target add "$target"
    if [ "$macos" != "-" ]; then
        MACOSX_DEPLOYMENT_TARGET="$macos" cargo zigbuild --release --locked --target "$zig_target"
    else
        cargo zigbuild --release --locked --target "$zig_target"
    fi
    binary="target/$target/release/alint"
    case "$target" in
    *-linux-gnu)
        glibc="$(newest_glibc "$binary")"
        echo "needs glibc $glibc"
        [ "$glibc" = "2.17" ] || {
            echo "error: $binary needs glibc $glibc, not 2.17" >&2
            exit 1
        }
        ;;
    esac
    name="alint-$version-$target"
    mkdir "dist/$name"
    cp "$binary" LICENSE README.md "dist/$name/"
    tar -C dist -czf "dist/$name.tar.gz" "$name"
    rm -rf "dist/${name:?}"
done <<<"$targets"

cd dist
if command -v sha256sum >/dev/null; then
    sha256sum -- *.tar.gz >SHA256SUMS
else
    shasum -a 256 -- *.tar.gz >SHA256SUMS
fi
printf '\n==> dist/\n'
cat SHA256SUMS
