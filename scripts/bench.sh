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
# (a linter finding violations exits 2 by design). The peak comes from the
# kernel's own accounting (getrusage) once the command has exited, not from
# sampling while it runs, which missed most of a run as short as alint's;
# it is that of the largest single process the command started. Works the
# same on Linux and macOS, unlike /proc or `date +%N`.
measure() {
    python3 - "$@" <<'PY'
import resource, subprocess, sys, time

label, command = sys.argv[1], sys.argv[2:]
start = time.perf_counter()
subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
wall = time.perf_counter() - start
peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
if sys.platform != "darwin":
    peak *= 1024  # Linux reports kilobytes, macOS bytes
print(f"{label}: {wall:.2f}s wall, {peak / 2**20:.0f} MiB peak RSS")
PY
}

cargo build --release --locked --quiet --manifest-path "$here/Cargo.toml"
echo "== alint =="
"$here/target/release/alint" --no-color -q "$corpus" | tail -2 || true
measure "alint" "$here/target/release/alint" --no-color -q "$corpus"

if command -v ansible-lint >/dev/null 2>&1; then
    echo
    echo "== ansible-lint ($(ansible-lint --nocolor --version 2>/dev/null | head -1)) =="
    measure "ansible-lint" ansible-lint -q "$corpus"
else
    echo
    echo "(ansible-lint not installed; skipping comparison)"
fi
