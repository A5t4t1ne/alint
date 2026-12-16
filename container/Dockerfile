# Rust development container based on Ubuntu.
# Build:  podman build -t alint-dev --build-arg UID=$(id -u) --build-arg GID=$(id -g) .
# Run:    see run.sh
ARG UBUNTU_VERSION=24.04
FROM ubuntu:${UBUNTU_VERSION}

ARG DEBIAN_FRONTEND=noninteractive

# Pinned so that rebuilding the image gives the same tools, not whatever
# is newest that day. RUST_VERSION must match rust-toolchain.toml
# (scripts/ci.sh versions checks it). The Ansible versions are what this
# image resolved to when last built: ansible-core 2.22+ needs Python 3.13,
# and Ubuntu 24.04 ships 3.12, so 2.21 is as new as this base goes.
ARG RUST_VERSION=1.100.1
ARG ANSIBLE_VERSION=14.7.0
ARG ANSIBLE_CORE_VERSION=2.21.7
ARG ANSIBLE_LINT_VERSION=26.11.1
ARG USERNAME=dev
ARG UID=1000
ARG GID=1000

# --- System tools (Ubuntu Desktop-style CLI tooling + common dev tools) ---
RUN apt-get update && apt-get install -y --no-install-recommends \
        ubuntu-standard \
        build-essential pkg-config cmake ninja-build make autoconf automake libtool \
        clang lld lldb mold gdb valgrind strace ltrace \
        libssl-dev libsqlite3-dev libpq-dev zlib1g-dev libclang-dev \
        git git-lfs curl wget ca-certificates gnupg openssh-client \
        vim nano less tmux htop tree jq ripgrep fd-find bat fzf \
        zip unzip xz-utils zstd rsync file procps lsof \
        python3 python3-pip python3-venv sqlite3 shellcheck \
        iputils-ping dnsutils net-tools iproute2 \
        man-db manpages manpages-dev bash-completion locales tzdata \
        sudo sshpass \
    && (yes | unminimize || true) \
    && locale-gen en_US.UTF-8 \
    && ln -sf /usr/bin/fdfind /usr/local/bin/fd \
    && ln -sf /usr/bin/batcat /usr/local/bin/bat \
    && rm -rf /var/lib/apt/lists/*

ENV LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8

# --- Non-root user whose UID/GID match the host user (so files you create in
#     the mounted folder belong to you on the host) ---
RUN (userdel -r ubuntu 2>/dev/null || true) \
    && (groupdel ubuntu 2>/dev/null || true) \
    && groupadd --gid ${GID} ${USERNAME} \
    && useradd --uid ${UID} --gid ${GID} --create-home --shell /bin/bash ${USERNAME}

# --- wheel group with passwordless sudo ---
# Ubuntu has no "wheel" group by default (it uses "sudo"), so create it.
RUN (getent group wheel >/dev/null || groupadd wheel) \
    && usermod -aG wheel ${USERNAME} \
    && echo '%wheel ALL=(ALL:ALL) NOPASSWD: ALL' > /etc/sudoers.d/wheel \
    && chmod 0440 /etc/sudoers.d/wheel \
    && visudo -cf /etc/sudoers.d/wheel

# --- Ansible + ansible-lint (versions pinned above) ---
# Isolated venv so it doesn't clash with Ubuntu's system Python packages.
RUN python3 -m venv /opt/ansible \
    && /opt/ansible/bin/pip install --no-cache-dir --upgrade pip \
    && /opt/ansible/bin/pip install --no-cache-dir \
        "ansible==${ANSIBLE_VERSION}" \
        "ansible-core==${ANSIBLE_CORE_VERSION}" \
        "ansible-lint==${ANSIBLE_LINT_VERSION}" \
    && for b in /opt/ansible/bin/ansible*; do ln -sf "$b" /usr/local/bin/; done \
    && ansible --version && ansible-lint --version

# --- Rust (RUST_VERSION, via rustup) ---
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN mkdir -p ${RUSTUP_HOME} ${CARGO_HOME} && chown -R ${UID}:${GID} ${RUSTUP_HOME} ${CARGO_HOME}

USER ${USERNAME}
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --profile default --default-toolchain "${RUST_VERSION}" \
    && rustup component add rust-src rust-analyzer llvm-tools-preview clippy rustfmt \
    && cargo install --locked cargo-edit@0.13.14 cargo-watch@8.5.3 \
        cargo-nextest@0.9.154 cargo-audit@0.23.0 cargo-expand@1.0.130 \
        cargo-deny@0.22.3 bacon@3.27.0 \
    && rm -rf ${CARGO_HOME}/registry ${CARGO_HOME}/git \
    && mkdir ${CARGO_HOME}/registry ${CARGO_HOME}/git
# ^ Recreated empty, as this user: run.sh mounts named volumes here, and a
#   volume mounted over a path the image lacks comes up owned by root,
#   which leaves cargo unable to download anything.

RUN curl -fsSL https://claude.ai/install.sh | bash

WORKDIR /workspace
CMD ["bash"]
