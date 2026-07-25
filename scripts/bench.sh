#!/usr/bin/env bash
# Generate a synthetic Ansible repository and time alint (and, when
# installed, ansible-lint) over it. Usage: scripts/bench.sh [num_roles]
set -euo pipefail

roles="${1:-500}"
corpus="${TMPDIR:-/tmp}/alint-bench-corpus"
here="$(cd "$(dirname "$0")/.." && pwd)"

echo "generating corpus: $roles roles under $corpus"
rm -rf "$corpus"
for i in $(seq 1 "$roles"); do
    dir="$corpus/roles/role$i"
    mkdir -p "$dir/tasks" "$dir/handlers" "$dir/defaults"
    {
        echo "---"
        for j in $(seq 1 25); do
            cat <<EOF
- name: Task $j in role $i
  ansible.builtin.command: /usr/bin/step-$j --run
  changed_when: false

- name: install package $j
  apt:
    name: pkg$j
    state: latest

EOF
        done
    } > "$dir/tasks/main.yml"
    printf -- "---\n- name: Restart svc%s\n  ansible.builtin.service:\n    name: svc%s\n    state: restarted\n" "$i" "$i" > "$dir/handlers/main.yml"
    printf -- "---\nrole%s_port: 8080\nrole%s_User: admin\n" "$i" "$i" > "$dir/defaults/main.yml"
done
files=$(find "$corpus" -name '*.yml' | wc -l)
tasks=$((roles * 51))
echo "corpus ready: $files files, ~$tasks tasks"
echo

# Wall time and peak RSS of a command, tolerant of nonzero exit codes
# (a linter finding violations exits 2 by design).
measure() {
    local label="$1"
    shift
    local start end rss
    start=$(date +%s.%N)
    "$@" >/dev/null 2>&1 &
    local pid=$!
    rss=0
    while kill -0 "$pid" 2>/dev/null; do
        local now
        now=$(awk '/VmHWM/ {print $2}' "/proc/$pid/status" 2>/dev/null || echo 0)
        [ "${now:-0}" -gt "$rss" ] && rss=$now
        sleep 0.05
    done
    wait "$pid" || true
    end=$(date +%s.%N)
    printf "%s: %.2fs wall, %d MiB peak RSS\n" "$label" \
        "$(echo "$end $start" | awk '{print $1-$2}')" "$((rss / 1024))"
}

cargo build --release --quiet --manifest-path "$here/Cargo.toml"
echo "== alint =="
"$here/target/release/alint" --no-color -q "$corpus" | tail -2 || true
measure "alint" "$here/target/release/alint" --no-color -q "$corpus"

if command -v ansible-lint >/dev/null 2>&1; then
    echo
    echo "== ansible-lint ($(ansible-lint --version 2>/dev/null | head -1)) =="
    measure "ansible-lint" ansible-lint -q "$corpus"
else
    echo
    echo "(ansible-lint not installed; skipping comparison)"
fi
