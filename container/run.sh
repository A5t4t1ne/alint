#!/usr/bin/env bash
# Usage: ./run.sh /path/to/project
# Builds the image if needed and opens a shell in a persistent container.
set -euo pipefail

HOST_DIR="$(realpath "${1:?Usage: $0 /path/to/project}")"
IMAGE=alint-dev
NAME=alint-dev

if ! podman image exists "$IMAGE"; then
  podman build -t "$IMAGE" \
    --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" \
    "$(dirname "$0")"
fi
 
# Create the container once. It is NOT removed on exit, so anything you install
# at runtime stays until you run: podman rm alint-dev
#
# --userns=keep-id : rootless Podman; the in-container "dev" user maps to YOUR
#                    host UID, so files in the mounted folder keep your ownership.
#                    "root" inside (via sudo) maps to an unprivileged subuid on
#                    the host, not to host root.
# :Z               : relabels the folder for SELinux (needed on Fedora/RHEL;
#                    harmless elsewhere). Remove if you share the folder with
#                    other containers.
# :U (volumes)     : chowns the cargo cache volumes to the "dev" user. Without
#                    it a volume created by an older image is owned by root
#                    and every download fails with "Permission denied".
# no --cap-drop / no-new-privileges: sudo needs setuid and the default capability
#                    set; they would break it.
if ! podman container exists "$NAME"; then
  podman create -it --name "$NAME" \
    --userns=keep-id \
    -v "$HOST_DIR":/workspace:Z \
    -v alint-dev-cargo-registry:/usr/local/cargo/registry:U \
    -v alint-dev-cargo-git:/usr/local/cargo/git:U \
    --pids-limit=4096 \
    "$IMAGE" >/dev/null
fi
 
podman start -ai "$NAME"
