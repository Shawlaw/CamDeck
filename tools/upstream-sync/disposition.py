"""Per-commit / per-event disposition records (``PROTOCOL.md`` §处置与关闭).

Every upstream commit or event that a scan observes must end up with exactly one
disposition: ``ported``, ``equivalent``, ``not-applicable``, ``deferred`` or
``blocked`` — with evidence and, where it exists, the downstream commit/PR.  Two rules
carry most of the weight:

* the **scan cursor is not the ported baseline**.  Seeing a commit only means "not
  evaluated yet"; it never means "done".
* ``deferred`` is never counted as done.  A baseline may only advance over commits whose
  dispositions are ``ported`` / ``equivalent`` / ``not-applicable`` *and* whose evidence
  is recorded.

The module writes only ``disposition`` and ``baseline`` ledger events; it performs no
I/O of its own.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime
from typing import Any

from ledger import Ledger, isoformat, utcnow

STATUSES = ("ported", "equivalent", "not-applicable", "deferred", "blocked")
#: Statuses that mean the work behind an upstream item is actually accounted for.
DONE_STATUSES = ("ported", "equivalent", "not-applicable")
#: ``deferred`` is explicitly *not* done (PROTOCOL.md §处置与关闭).
NOT_DONE_STATUSES = ("deferred", "blocked")

_REQUIRED_EVIDENCE = {
    "ported": "a downstream commit/PR and the test command that proves the port",
    "equivalent": "the downstream implementation and the test that proves equivalence",
    "not-applicable": "why the upstream change does not affect this fork",
    "deferred": "why the item is postponed and what unblocks it",
    "blocked": "what blocks the item and who can unblock it",
}


class DispositionError(Exception):
    """A disposition record is invalid or a baseline advance was refused."""


def utc_stamp(moment: datetime | None = None) -> str:
    return isoformat(moment or utcnow())


def _is_sha40(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 40
        and all(ch in "0123456789abcdef" for ch in value)
    )


@dataclass(frozen=True, slots=True)
class Disposition:
    """One immutable disposition record."""

    status: str
    upstream_id: str
    item: str  # commit sha or event id (e.g. "history-reset:<sha>")
    evidence: tuple[str, ...]
    note: str
    recorded_at: str
    downstream_sha: str | None = None
    pr: str | None = None

    def as_dict(self) -> dict[str, Any]:
        return {
            "status": self.status,
            "upstream_id": self.upstream_id,
            "item": self.item,
            "evidence": list(self.evidence),
            "note": self.note,
            "recorded_at": self.recorded_at,
            "downstream_sha": self.downstream_sha,
            "pr": self.pr,
        }


def validate_disposition_fields(
    *,
    status: str,
    upstream_id: str,
    item: str,
    evidence: Sequence[str],
    note: str,
    downstream_sha: str | None,
    pr: str | None,
) -> None:
    if status not in STATUSES:
        raise DispositionError(f"unknown disposition status {status!r}; expected {STATUSES}")
    if not isinstance(upstream_id, str) or not upstream_id:
        raise DispositionError("upstream_id is required")
    if not isinstance(item, str) or not item:
        raise DispositionError("item (commit sha or event id) is required")
    if not isinstance(evidence, (list, tuple)) or not evidence:
        raise DispositionError(f"{status}: at least one evidence entry is required")
    if any(not isinstance(entry, str) or not entry.strip() for entry in evidence):
        raise DispositionError("evidence entries must be non-empty strings")
    if not isinstance(note, str) or not note.strip():
        raise DispositionError(f"{status}: a note is required ({_REQUIRED_EVIDENCE[status]})")
    if status in ("ported", "equivalent"):
        if not _is_sha40(downstream_sha):
            raise DispositionError(
                f"{status}: downstream_sha must be a 40-character commit sha"
            )
    if status == "not-applicable" and not note.strip():
        raise DispositionError("not-applicable: a rationale note is required")
    if pr is not None and not isinstance(pr, str):
        raise DispositionError("pr must be a string like '#123' or a URL")


def record_disposition(
    ledger: Ledger,
    *,
    status: str,
    upstream_id: str,
    item: str,
    evidence: Sequence[str],
    note: str,
    downstream_sha: str | None = None,
    pr: str | None = None,
    now: datetime | None = None,
) -> Disposition:
    """Validate and append one disposition record."""
    validate_disposition_fields(
        status=status,
        upstream_id=upstream_id,
        item=item,
        evidence=evidence,
        note=note,
        downstream_sha=downstream_sha,
        pr=pr,
    )
    disposition = Disposition(
        status=status,
        upstream_id=upstream_id,
        item=item,
        evidence=tuple(evidence),
        note=note,
        recorded_at=utc_stamp(now),
        downstream_sha=downstream_sha,
        pr=pr,
    )
    ledger.append("disposition", disposition.as_dict())
    return disposition


def is_done(status: str) -> bool:
    """``True`` only for genuinely accounted-for statuses; ``deferred`` is not done."""
    return status in DONE_STATUSES


def is_evaluated(record: Mapping[str, Any]) -> bool:
    return record.get("status") in STATUSES


def dispositions_for(records: Iterable[Mapping[str, Any]], item: str) -> list[Mapping[str, Any]]:
    return [record for record in records if record.get("item") == item]


def summary(records: Iterable[Mapping[str, Any]]) -> dict[str, Any]:
    """Counts by status plus an explicit "deferred is not done" statement."""
    counts = {status: 0 for status in STATUSES}
    for record in records:
        status = record.get("status")
        if status in counts:
            counts[status] += 1
    done = sum(counts[status] for status in DONE_STATUSES)
    return {
        "total": sum(counts.values()),
        "by_status": counts,
        "done": done,
        "deferred_counted_done": False,
        "not_done": counts["deferred"] + counts["blocked"],
    }


def pending_commits(commits: Sequence[str], records: Iterable[Mapping[str, Any]]) -> list[str]:
    """Commits with no *done* disposition yet."""
    done = {
        record.get("item")
        for record in records
        if record.get("status") in DONE_STATUSES
    }
    return [sha for sha in commits if sha not in done]


def can_advance_baseline(
    commits: Sequence[str], records: Iterable[Mapping[str, Any]]
) -> tuple[bool, list[str]]:
    """A baseline may advance only when every commit in between is done."""
    evaluated = list(records)
    missing = pending_commits(commits, evaluated)
    return (not missing, missing)


def advance_baseline(
    ledger: Ledger,
    *,
    upstream_id: str,
    to_sha: str,
    commits: Sequence[str],
    now: datetime | None = None,
) -> dict[str, Any]:
    """Move the ported baseline, refusing if any covered commit is not done."""
    if not _is_sha40(to_sha):
        raise DispositionError("baseline sha must be a 40-character commit sha")
    ok, missing = can_advance_baseline(commits, ledger.dispositions())
    if not ok:
        raise DispositionError(
            "refusing to advance ported baseline: commits without a done disposition: "
            + ", ".join(missing)
        )
    payload = {
        "upstream_id": upstream_id,
        "sha": to_sha,
        "covered_commits": list(commits),
        "recorded_at": utc_stamp(now),
    }
    ledger.append("baseline", payload)
    return payload


def record_scan_placeholders(
    ledger: Ledger,
    *,
    upstream_id: str,
    commits: Sequence[str],
    task_id: str | None,
    now: datetime | None = None,
) -> list[Disposition]:
    """Record ``deferred`` placeholders for newly observed commits.

    A scan has observed the commit but not evaluated it; ``deferred`` is the only honest
    status available before someone ports/rejects it, and it is explicitly not done.
    Idempotent: commits that already have any disposition are skipped.
    """
    already = {record.get("item") for record in ledger.dispositions()}
    recorded: list[Disposition] = []
    for sha in commits:
        if sha in already:
            continue
        recorded.append(
            record_disposition(
                ledger,
                status="deferred",
                upstream_id=upstream_id,
                item=sha,
                evidence=[f"scan: {task_id or 'no-task'}"],
                note=(
                    "observed by an upstream scan but not evaluated yet; "
                    "deferred does not count as ported and never advances the baseline"
                ),
                now=now,
            )
        )
        already.add(sha)
    return recorded
