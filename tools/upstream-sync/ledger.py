"""Crash-safe, append-only JSONL ledger for the CamDeck upstream-sync consumer.

The ledger is the consumer's durable memory.  ``PROTOCOL.md`` requires an append-only
account with a monotonically increasing revision, an atomic resume state, a separate
scan cursor and ported baseline, and a single execution owner.  This module implements
exactly that and nothing else:

* ``ledger.jsonl`` — one canonical JSON object per line (append + ``fsync``);
* ``state.json`` — a derived resume snapshot written with temp-file + ``rename`` so a
  crash can never leave a half-written snapshot;
* ``ledger.lock`` — an OS-level exclusive lock, held for the lifetime of an open
  ``Ledger``, so a second scanner instance is refused instead of racing.

Everything in the file is derived by replaying the append-only log.  The snapshot is a
cache: if it is missing or stale, replay produces the same state.

Events written by the consumer (``scan.py`` / ``disposition.py``):

===================  ===========================================================
event                payload
===================  ===========================================================
``intent``           ``task_id``, ``upstream_id``, ``event_id``, ``to_sha``,
                     ``body_sha256`` — recorded *before* an issue is created.
``issue_created``    ``task_id``, ``number``, ``html_url``, ``body_sha256``, ...
``issue_adopted``    same shape, for an issue that already existed (dedupe).
``cursor``           ``upstream_id``, ``sha`` — scan position only.
``baseline``         ``upstream_id``, ``sha`` — ported baseline, independent of cursor.
``disposition``      one upstream commit/event disposition record.
``state``            ``state`` (READY/QUOTA_WAIT/BLOCKED/...), ``reason``,
                     ``next_eligible_at``.
``run``              summary of one scanner run (``last_run``).
===================  ===========================================================

Deliberately absent: any SQL/network/database dependency.  stdlib only.
"""

from __future__ import annotations

import json
import os
import tempfile
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

LEDGER_FILE = "ledger.jsonl"
SNAPSHOT_FILE = "state.json"
LOCK_FILE = "ledger.lock"
SNAPSHOT_SCHEMA_VERSION = 1

STATE_VALUES = (
    "READY",
    "QUOTA_WAIT",
    "BLOCKED",
    "UPSTREAM_ERROR",
    "DEFERRED",
)


class LedgerError(Exception):
    """Base class for ledger failures."""


class LedgerLocked(LedgerError):
    """Another process already owns this ledger directory."""


class LedgerCorrupt(LedgerError):
    """The append-only log violates its own invariants."""


def utcnow() -> datetime:
    return datetime.now(timezone.utc)


def isoformat(moment: datetime) -> str:
    return moment.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_timestamp(value: str) -> datetime:
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)


def canonical_json(payload: Any) -> str:
    return json.dumps(payload, ensure_ascii=True, separators=(",", ":"), sort_keys=True)


class _DirectoryLock:
    """Exclusive OS lock on ``<ledger dir>/ledger.lock`` (non-blocking)."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._handle: Any = None

    def acquire(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        handle = self.path.open("a+b")
        try:
            handle.seek(0)
            if os.name == "nt":  # pragma: no cover - exercised on Windows runners
                import msvcrt

                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:  # pragma: no cover - exercised on POSIX runners
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            handle.close()
            raise LedgerLocked(
                f"{self.path}: another upstream-sync instance holds the ledger lock"
            ) from exc
        except ImportError as exc:  # pragma: no cover - exotic platform
            handle.close()
            raise LedgerError(f"{self.path}: no supported OS file locking available") from exc
        self._handle = handle

    def release(self) -> None:
        handle = self._handle
        if handle is None:
            return
        try:
            handle.seek(0)
            if os.name == "nt":  # pragma: no cover
                import msvcrt

                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:  # pragma: no cover
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        finally:
            handle.close()
            self._handle = None


@dataclass(frozen=True, slots=True)
class Event:
    """One append-only ledger record."""

    revision: int
    recorded_at: str
    event: str
    payload: dict[str, Any]

    def as_dict(self) -> dict[str, Any]:
        return {
            "revision": self.revision,
            "recorded_at": self.recorded_at,
            "event": self.event,
            "payload": self.payload,
        }


class Ledger:
    """An open, locked, append-only ledger."""

    def __init__(self, directory: Path, *, now=utcnow) -> None:
        self.directory = Path(directory)
        self.path = self.directory / LEDGER_FILE
        self.snapshot_path = self.directory / SNAPSHOT_FILE
        self.lock = _DirectoryLock(self.directory / LOCK_FILE)
        self._now = now
        self._events: list[Event] = []
        self._closed = False
        self._readonly = False

    # -- lifecycle ---------------------------------------------------------
    @classmethod
    def open_readonly(cls, directory: str | os.PathLike[str], *, now=utcnow) -> "Ledger":
        """Replay an existing ledger without creating anything, locking or writing.

        Used by ``--dry-run``: a dry run must not even create a ledger directory, and it
        must not block a real scanner that owns the lock.
        """
        ledger = cls(Path(directory), now=now)
        ledger._readonly = True
        if ledger.path.is_file():
            ledger._events = ledger._read_events()
        return ledger

    @classmethod
    def open(cls, directory: str | os.PathLike[str], *, now=utcnow) -> "Ledger":
        ledger = cls(Path(directory), now=now)
        ledger.directory.mkdir(parents=True, exist_ok=True)
        ledger.lock.acquire()
        try:
            ledger._repair_tail()
            ledger._events = ledger._read_events()
        except Exception:
            ledger.lock.release()
            raise
        return ledger

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self.lock.release()

    def __enter__(self) -> "Ledger":
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    # -- reading -----------------------------------------------------------
    def _repair_tail(self) -> None:
        """Drop a torn final line left behind by a crash mid-append.

        The append path writes one line and ``fsync``s it; a crash can only leave a
        *trailing* partial record (never a hole in the middle), so truncating to the
        last complete newline is a safe recovery.  A malformed line anywhere else is
        corruption and is refused.
        """
        if not self.path.is_file():
            return
        raw = self.path.read_bytes()
        if not raw or raw.endswith(b"\n"):
            return
        last_newline = raw.rfind(b"\n")
        keep = raw[: last_newline + 1] if last_newline >= 0 else b""
        self._atomic_write(self.path, keep)

    def _atomic_write(self, target: Path, data: bytes) -> None:
        handle, temp_name = tempfile.mkstemp(
            prefix=target.name + ".", suffix=".tmp", dir=str(self.directory)
        )
        try:
            with os.fdopen(handle, "wb") as stream:
                stream.write(data)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temp_name, target)
        except BaseException:
            try:
                os.unlink(temp_name)
            except OSError:
                pass
            raise

    def _read_events(self) -> list[Event]:
        if not self.path.is_file():
            return []
        events: list[Event] = []
        text = self.path.read_text(encoding="utf-8")
        expected = 1
        for line_no, line in enumerate(text.splitlines(), start=1):
            if not line.strip():
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError as exc:
                raise LedgerCorrupt(f"{self.path}:{line_no}: invalid JSON record") from exc
            if not isinstance(record, dict):
                raise LedgerCorrupt(f"{self.path}:{line_no}: record is not an object")
            revision = record.get("revision")
            if revision != expected:
                raise LedgerCorrupt(
                    f"{self.path}:{line_no}: revision {revision!r} is not the expected "
                    f"monotonic value {expected}"
                )
            event = record.get("event")
            payload = record.get("payload")
            recorded_at = record.get("recorded_at")
            if not isinstance(event, str) or not isinstance(payload, dict) or not isinstance(
                recorded_at, str
            ):
                raise LedgerCorrupt(f"{self.path}:{line_no}: malformed record shape")
            events.append(Event(revision, recorded_at, event, payload))
            expected += 1
        return events

    @property
    def events(self) -> tuple[Event, ...]:
        return tuple(self._events)

    @property
    def revision(self) -> int:
        return self._events[-1].revision if self._events else 0

    # -- writing -----------------------------------------------------------
    def append(self, event: str, payload: Mapping[str, Any]) -> Event:
        """Append one record; returns it.  Revision is ``last + 1``.

        A single ``write`` + ``fsync`` of one line is the atomic unit.  Everything a
        caller needs to survive a crash between two appends is expressed as a separate
        event (see the ``intent`` -> ``issue_created`` -> ``cursor`` ordering in
        ``scan.py``).
        """
        if self._closed:
            raise LedgerError("ledger is closed")
        if self._readonly:
            raise LedgerError("ledger was opened read-only (dry run); refusing to append")
        if not isinstance(event, str) or not event:
            raise LedgerError("event name must be a non-empty string")
        if not isinstance(payload, Mapping):
            raise LedgerError("event payload must be a mapping")
        record = {
            "revision": self.revision + 1,
            "recorded_at": isoformat(self._now()),
            "event": event,
            "payload": dict(payload),
        }
        line = canonical_json(record) + "\n"
        with self.path.open("ab") as stream:
            stream.write(line.encode("utf-8"))
            stream.flush()
            os.fsync(stream.fileno())
        written = Event(record["revision"], record["recorded_at"], event, dict(payload))
        self._events.append(written)
        return written

    # -- query helpers -----------------------------------------------------
    def cursor(self, upstream_id: str) -> str | None:
        return self.snapshot()["cursors"].get(upstream_id)

    def baseline(self, upstream_id: str) -> str | None:
        return self.snapshot()["baselines"].get(upstream_id)

    def issues(self) -> dict[str, dict[str, Any]]:
        return self.snapshot()["issues"]

    def find_issue(self, task_id: str) -> dict[str, Any] | None:
        return self.snapshot()["issues"].get(task_id)

    def pending_intents(self) -> dict[str, dict[str, Any]]:
        return self.snapshot()["pending_intents"]

    def dispositions(self) -> list[dict[str, Any]]:
        return self.snapshot()["dispositions"]

    def last_run(self) -> dict[str, Any] | None:
        return self.snapshot()["last_run"]

    def workflow_state(self) -> str:
        return self.snapshot()["workflow_state"]

    def next_eligible_at(self) -> str | None:
        return self.snapshot()["next_eligible_at"]

    # -- derived state -----------------------------------------------------
    def snapshot(self) -> dict[str, Any]:
        """Replay the append-only log into the current resume state."""
        state: dict[str, Any] = {
            "schema_version": SNAPSHOT_SCHEMA_VERSION,
            "revision": self.revision,
            "cursors": {},
            "baselines": {},
            "issues": {},
            "pending_intents": {},
            "dispositions": [],
            "last_run": None,
            "workflow_state": "READY",
            "next_eligible_at": None,
            "recorded_at": isoformat(self._now()),
        }
        for event in self._events:
            payload = event.payload
            if event.event == "cursor":
                state["cursors"][payload["upstream_id"]] = payload["sha"]
            elif event.event == "baseline":
                state["baselines"][payload["upstream_id"]] = payload["sha"]
            elif event.event == "intent":
                state["pending_intents"][payload["task_id"]] = dict(payload)
            elif event.event in ("issue_created", "issue_adopted"):
                state["issues"][payload["task_id"]] = dict(payload)
                state["pending_intents"].pop(payload["task_id"], None)
            elif event.event == "disposition":
                state["dispositions"].append(dict(payload))
            elif event.event == "state":
                state["workflow_state"] = payload["state"]
                state["next_eligible_at"] = payload.get("next_eligible_at")
            elif event.event == "run":
                state["last_run"] = dict(payload)
                state["workflow_state"] = payload.get("state", state["workflow_state"])
                state["next_eligible_at"] = payload.get("next_eligible_at")
            # Unknown event names are preserved in the log (forward compatibility) but
            # contribute nothing to the derived state; replay never fails on them.
        state["revision"] = self.revision
        return state

    def write_snapshot(self) -> Path:
        """Atomically write the derived resume state next to the log."""
        payload = canonical_json(self.snapshot()) + "\n"
        self._atomic_write(self.snapshot_path, payload.encode("utf-8"))
        return self.snapshot_path

    # -- diagnostics -------------------------------------------------------
    def iter_events(self) -> Iterator[Event]:
        return iter(self.events)

    def __repr__(self) -> str:  # pragma: no cover - diagnostics only
        return f"Ledger(directory={self.directory!s}, revision={self.revision})"


def default_ledger_directory(repo_root: Path) -> Path:
    """Where the local consumer stores state (gitignored, never in the repo tree)."""
    return Path(repo_root) / ".agent-local" / "upstream-sync" / "ledger"
