#!/usr/bin/env python3
"""Validate the C01 upstream-inventory artefacts.

Checks (all mechanical, no network, no upstream code execution):

1. Every ``path/to/file.ext:LINE`` (or ``:FIRST-LAST``) citation that appears in
   ``docs/upstream/*.md`` or ``docs/upstream/*.tsv`` resolves to a file that exists in
   this repository and has at least that many lines.
2. ``docs/upstream/feature-matrix.tsv`` has the exact required header, exactly 7
   tab-separated columns per row, unique ``feature_id``, a non-empty ``upstream_state``
   and a ``port_target`` drawn from {required, deferred, not-applicable}.
3. Every row of the matrix whose ``port_target`` is ``deferred`` or ``not-applicable``
   carries a justification in ``notes``.
4. ``docs/upstream/`` contains no placeholder-looking secret material (``{{...}}``) and
   no long high-entropy token candidates outside file paths/URLs.

Usage:  python scripts/analysis/check_upstream_docs.py [-v]
Exit:   0 = all checks pass, 1 = at least one failure.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = ROOT / "docs" / "upstream"

REQUIRED_HEADER = [
    "feature_id",
    "feature",
    "source_ref",
    "upstream_state",
    "port_target",
    "verification",
    "notes",
]
PORT_TARGETS = {"required", "deferred", "not-applicable"}

# file:line or file:first-last, optionally wrapped in backticks by the caller.
CITE_RE = re.compile(
    r"(?P<path>[A-Za-z0-9_.][A-Za-z0-9_.\-/]*\.(?:py|md|tsv|json|toml|txt|ya?ml|nsi|go|swift|html|sh|command|bat|svg|png))"
    r":(?P<first>\d+)(?:-(?P<last>\d+))?"
)
SECRET_PLACEHOLDER_RE = re.compile(r"\{\{[A-Za-z0-9_]+\}\}")


class Report:
    def __init__(self, verbose: bool) -> None:
        self.verbose = verbose
        self.failures: list[str] = []
        self.checked = 0

    def fail(self, message: str) -> None:
        self.failures.append(message)
        print(f"FAIL  {message}")

    def ok(self, message: str) -> None:
        self.checked += 1
        if self.verbose:
            print(f"ok    {message}")


def line_count(path: Path) -> int:
    try:
        with path.open("rb") as fh:
            return sum(1 for _ in fh)
    except OSError:
        return -1


def check_citation(rep: Report, doc: Path, match: re.Match[str]) -> None:
    raw = match.group("path")
    first = int(match.group("first"))
    last = int(match.group("last")) if match.group("last") else None
    # Tolerate references written relative to docs/upstream/ as well as to the repo root.
    candidates = [ROOT / raw, UPSTREAM / raw, ROOT / "docs" / raw]
    target = next((c for c in candidates if c.is_file()), None)
    if target is None:
        rep.fail(f"{doc.name}: cited file does not exist: {raw}")
        return
    total = line_count(target)
    if total < 0:
        rep.fail(f"{doc.name}: cannot read cited file: {raw}")
        return
    if first < 1 or first > total:
        rep.fail(f"{doc.name}: {raw}:{first} out of range (file has {total} lines)")
        return
    if last is not None and (last < first or last > total):
        rep.fail(f"{doc.name}: {raw}:{first}-{last} range invalid (file has {total} lines)")
        return
    rep.ok(f"{doc.name}: {raw}:{first}{'' if last is None else f'-{last}'} (of {total})")


def check_matrix(rep: Report) -> None:
    path = UPSTREAM / "feature-matrix.tsv"
    if not path.is_file():
        rep.fail("feature-matrix.tsv is missing")
        return
    lines = path.read_text(encoding="utf-8").splitlines()
    if not lines:
        rep.fail("feature-matrix.tsv is empty")
        return
    header = lines[0].split("\t")
    if header != REQUIRED_HEADER:
        rep.fail(f"feature-matrix.tsv header mismatch: {header!r}")
        return
    rep.ok("feature-matrix.tsv header exact (7 columns)")

    seen: set[str] = set()
    ids = []
    for lineno, line in enumerate(lines[1:], start=2):
        if not line.strip():
            continue
        cols = line.split("\t")
        if len(cols) != len(REQUIRED_HEADER):
            rep.fail(f"feature-matrix.tsv:{lineno} has {len(cols)} columns, expected 7")
            continue
        fid, feature, source_ref, state, target, verification, notes = cols
        ids.append(fid)
        if fid in seen:
            rep.fail(f"feature-matrix.tsv:{lineno} duplicate feature_id {fid!r}")
        seen.add(fid)
        if not feature.strip() or not source_ref.strip() or not verification.strip():
            rep.fail(f"feature-matrix.tsv:{lineno} empty feature/source_ref/verification")
        if not state.strip():
            rep.fail(f"feature-matrix.tsv:{lineno} empty upstream_state")
        if target not in PORT_TARGETS:
            rep.fail(f"feature-matrix.tsv:{lineno} bad port_target {target!r}")
        if target in {"deferred", "not-applicable"} and len(notes.strip()) < 15:
            rep.fail(
                f"feature-matrix.tsv:{lineno} {target} needs a justification in notes "
                f"(got {notes.strip()!r})"
            )
        rep.ok(f"feature-matrix.tsv:{lineno} {fid} -> {target}")
    if not ids:
        rep.fail("feature-matrix.tsv has no data rows")
    print(f"INFO  feature matrix rows: {len(ids)}")


def check_secret_hygiene(rep: Report) -> None:
    for doc in sorted(UPSTREAM.glob("*")):
        if doc.suffix not in {".md", ".tsv"}:
            continue
        text = doc.read_text(encoding="utf-8", errors="replace")
        if SECRET_PLACEHOLDER_RE.search(text):
            rep.fail(f"{doc.name}: contains a {{{{PLACEHOLDER}}}} that may expand to a secret")
        else:
            rep.ok(f"{doc.name}: no secret placeholders")
        # Long token-like runs that are not obviously a path, URL or a published hash.
        # 40/64-char hex strings are git SHAs / SHA-256 digests quoted as evidence.
        for m in re.finditer(r"[A-Za-z0-9+/=_-]{40,}", text):
            token = m.group(0)
            if "/" in token or token.lower().startswith(("sha256", "http")):
                continue
            if re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", token):
                continue
            rep.fail(f"{doc.name}: long token-like run ({len(token)} chars) — check for a leak")
            break


def main(argv: list[str]) -> int:
    verbose = "-v" in argv or "--verbose" in argv
    if not UPSTREAM.is_dir():
        print(f"FAIL  {UPSTREAM} does not exist")
        return 1

    rep = Report(verbose)
    docs = sorted(p for p in UPSTREAM.glob("*") if p.suffix in {".md", ".tsv"})
    if not docs:
        print("FAIL  no docs/upstream/*.md|.tsv files")
        return 1

    print(f"INFO  checking {len(docs)} files in docs/upstream/")
    for doc in docs:
        text = doc.read_text(encoding="utf-8", errors="replace")
        matches = list(CITE_RE.finditer(text))
        for m in matches:
            check_citation(rep, doc, m)
        print(f"INFO  {doc.name}: {len(matches)} file:line citations")

    check_matrix(rep)
    check_secret_hygiene(rep)

    print()
    if rep.failures:
        print(f"RESULT FAIL — {len(rep.failures)} problem(s), {rep.checked} check(s) passed")
        return 1
    print(f"RESULT PASS — {rep.checked} check(s) passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
