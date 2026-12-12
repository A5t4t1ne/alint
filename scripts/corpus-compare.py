#!/usr/bin/env python3
"""Compare alint with ansible-lint on the test corpus.

    scripts/corpus-compare.py [--lines] [--rule PREFIX] [--ansible-lint-version VERSION]

Runs the release alint (target/release/alint, so build it first) in
tests/corpus with whatever ansible is installed, and compares its
findings with tests/corpus/upstream.txt, the ansible-lint output captured
there. Findings are matched as (file, rule) counts — alint words most
messages its own way and anchors on the exact line, so neither is
compared unless --lines asks for lines too. Every difference listed in
tests/corpus/divergences.txt is expected; anything else is printed, and
the exit status is 1.

To refresh upstream.txt after changing the corpus, run from tests/corpus:

    ansible-lint --nocolor -f pep8 > upstream.txt   # then restore the header

With --ansible-lint-version (6.22.2, say), alint matches that release
instead (its own --ansible-lint-version) and is compared with
upstream-VERSION.txt, then again under -c .ansible-lint-clean with
upstream-VERSION-clean.txt when there is one; divergences-VERSION.txt
lists what is expected to differ. ansible-lint 6.x reports nothing but
the load and syntax failures while there is one, which alint does not
copy, so for 6.x the first comparison is of those failures (and the
warning[...] notices) alone. Have that release's ansible-core and
collections on PATH (its virtualenv's bin/), as they were when the
upstream files were captured: alint reads modules from them.
"""

import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS = ROOT / "tests" / "corpus"
ALINT = ROOT / "target" / "release" / "alint"

UPSTREAM_LINE = re.compile(r"^(?P<path>.+?):(?P<line>\d+)(?::\d+)?: (?P<rule>[a-z][\w-]*(?:\[[^\]]+\])?)(?:\[/\])?: (?P<msg>.*)$")
ALINT_LINE = re.compile(r"^(?P<path>.+?):(?P<line>\d+):\d+: (?P<rule>[a-z][\w-]*(?:\[[^\]]+\])?) (?P<msg>.*)$")


def normalize(rule):
    # alint splits upstream's args[module] into five variants.
    return "args[module]" if rule.startswith("args[") else rule


def parse(lines, pattern, with_lines):
    found = Counter()
    for raw in lines:
        if raw.startswith("#") or not raw.strip():
            continue
        m = pattern.match(raw)
        if not m:
            continue
        key = (m["path"], normalize(m["rule"]))
        if with_lines:
            key += (int(m["line"]),)
        found[key] += 1
    return found


def divergences(name):
    """`UP|ALINT path rule  # reason` lines: differences that are expected."""
    expected = {"UP": Counter(), "ALINT": Counter()}
    path = CORPUS / name
    if not path.exists():
        return expected
    for raw in path.read_text().splitlines():
        entry = raw.split("#", 1)[0].split()
        if len(entry) >= 3:
            expected[entry[0]][(entry[1], entry[2])] += 1
    return expected


def option(name):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else None


def main():
    version = option("--ansible-lint-version")
    if version is None:
        return compare("upstream.txt", [], "divergences.txt")
    # 6.x and earlier: releases before 24.x (24.2.0 followed 6.22.2).
    failures_only = int(version.lstrip("v").split(".")[0]) < 24
    runs = [("upstream-%s.txt" % version, [], failures_only)]
    if (CORPUS / ("upstream-%s-clean.txt" % version)).exists():
        runs.append(("upstream-%s-clean.txt" % version, ["-c", ".ansible-lint-clean"], False))
    status = 0
    for upstream_name, args, only_failures in runs:
        print("==", upstream_name, "(failures only)" if only_failures else "")
        status |= compare(
            upstream_name,
            ["--ansible-lint-version", version, *args],
            "divergences-%s.txt" % version,
            only_failures,
        )
    return status


FAILURES = ("syntax-check", "load-failure", "warning[")


def compare(upstream_name, alint_args, divergences_name, only_failures=False):
    with_lines = "--lines" in sys.argv
    prefix = option("--rule") or ""
    upstream = parse((CORPUS / upstream_name).read_text().splitlines(), UPSTREAM_LINE, with_lines)
    run = subprocess.run(
        [str(ALINT), "--no-color", "-f", "pep8", *alint_args],
        cwd=CORPUS,
        capture_output=True,
        text=True,
    )
    alint = parse(run.stdout.splitlines(), ALINT_LINE, with_lines)
    keep = lambda c: Counter(
        {
            k: v
            for k, v in c.items()
            if k[1].startswith(prefix) and (not only_failures or k[1].startswith(FAILURES))
        }
    )
    upstream, alint = keep(upstream), keep(alint)

    only_up, only_alint = upstream - alint, alint - upstream
    if not with_lines:
        expected = divergences(divergences_name)
        only_up -= expected["UP"]
        only_alint -= expected["ALINT"]
    print(f"upstream {sum(upstream.values())}, alint {sum(alint.values())}, "
          f"shared {sum((upstream & alint).values())}")
    for side, diff in (("UP   ", only_up), ("ALINT", only_alint)):
        for key in sorted(diff.elements()):
            print(side, *key)
    return 1 if only_up or only_alint else 0


sys.exit(main())
