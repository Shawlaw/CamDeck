"""Configuration for the CamDeck upstream-sync consumer.

Two files, with different owners:

``config.toml``
    The *authority-compatible* configuration.  Its shape is exactly the one the
    UpstreamSync ``config.py`` accepts (schema 1.0.0), so when the authority publishes
    the v0.2.0 CLI this file can be handed to it unchanged.  Unknown keys are rejected
    there, so local-only knobs live in the second file.

``policy.toml``
    CamDeck-local policy: the trusted repo/ref allowlist (the only repositories a scan
    may ever read), rate-limit/backoff constants, and the scan window bound.  These are
    deliberately *not* part of the authority config because they are consumer policy.

Everything is strict and fail-closed: missing keys, unknown keys, wrong types, refs that
are not ``refs/heads/*``/``refs/tags/*``, duplicate ids, a target repository that
appears in its own upstream list, or a configured upstream that is missing from the
trusted allowlist are hard errors.
"""

from __future__ import annotations

import os
import re
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

SCHEMA_VERSION = "1.0.0"
OWNER_VALUES = ("local", "cloud", "disabled")
CONCRETE_OWNERS = ("local", "cloud")
STATE_MODES = ("local", "remote")
PRIORITIES = ("P0", "P1", "P2", "P3", "P4")
TRACK_VALUES = ("commits", "releases", "security")
BASELINES = ("explicit", "head")
MIN_WATCH_HOURS = 1
MAX_WATCH_HOURS = 168
MAX_REF_LENGTH = 200

_REPOSITORY_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_REF_NAME_RE = re.compile(r"^[A-Za-z0-9._/-]+$")

_CONFIG_KEYS = (
    "schema_version",
    "repository",
    "scan_owner",
    "execution_owner",
    "priority",
    "state_mode",
    "watch",
    "upstream",
)
_UPSTREAM_KEYS = ("id", "repository", "ref", "track", "baseline")
_POLICY_KEYS = ("schema_version", "allowlist", "rate_limit", "scan", "mirrors")
_ALLOWLIST_KEYS = ("repositories", "refs")
_RATE_LIMIT_KEYS = (
    "min_cooldown_seconds",
    "max_retry_after_seconds",
    "server_error_backoff_seconds",
)
_SCAN_KEYS = ("max_commits_per_task",)


class ConfigError(Exception):
    """Invalid or unsafe configuration."""


@dataclass(frozen=True, slots=True)
class WatchConfig:
    interval_hours: int


@dataclass(frozen=True, slots=True)
class UpstreamConfig:
    id: str
    repository: str
    ref: str
    track: tuple[str, ...]
    baseline: str

    @property
    def ref_kind(self) -> str:
        if self.ref == "default":
            return "default"
        return "branch" if self.ref.startswith("refs/heads/") else "tag"


@dataclass(frozen=True, slots=True)
class RateLimitPolicy:
    min_cooldown_seconds: int
    max_retry_after_seconds: int
    server_error_backoff_seconds: int


@dataclass(frozen=True, slots=True)
class Policy:
    """Consumer-local policy; the trusted allowlist is a security boundary."""

    allowlist_repositories: tuple[str, ...]
    allowlist_refs: tuple[str, ...]
    rate_limit: RateLimitPolicy
    max_commits_per_task: int
    mirrors: dict[str, str]

    def check_upstream(self, upstream: UpstreamConfig) -> None:
        repositories = {name.casefold() for name in self.allowlist_repositories}
        if upstream.repository.casefold() not in repositories:
            raise ConfigError(
                f"upstream {upstream.id!r}: repository {upstream.repository!r} is not in the "
                "trusted allowlist (policy.toml [allowlist].repositories)"
            )
        if upstream.ref != "default":
            self.check_resolved_ref(upstream.ref, upstream_id=upstream.id)

    def check_resolved_ref(self, ref: str, *, upstream_id: str = "?") -> None:
        """Require a *fully resolved* ref (``refs/heads/...``/``refs/tags/...``) to be allowlisted.

        ``ref = "default"`` cannot be checked at configuration time because the mirror's
        HEAD is only known at scan time, so the scanner must call this method after
        resolving the default ref and before reading any commit data.
        """
        if ref == "default" or not ref.startswith(("refs/heads/", "refs/tags/")):
            raise ConfigError(
                f"upstream {upstream_id!r}: ref must be resolved to a full refs/heads/... or "
                f"refs/tags/... ref before the allowlist check, got {ref!r}"
            )
        if ref not in self.allowlist_refs:
            raise ConfigError(
                f"upstream {upstream_id!r}: resolved ref {ref!r} is not in the trusted "
                "allowlist (policy.toml [allowlist].refs); refusing to read this upstream ref"
            )


@dataclass(frozen=True, slots=True)
class Config:
    schema_version: str
    repository: str
    scan_owner: str
    execution_owner: str
    priority: str
    state_mode: str
    watch: WatchConfig
    upstreams: tuple[UpstreamConfig, ...]
    config_path: Path | None = None
    policy: Policy | None = None

    def upstream(self, upstream_id: str) -> UpstreamConfig:
        for entry in self.upstreams:
            if entry.id == upstream_id:
                return entry
        raise ConfigError(f"unknown upstream id {upstream_id!r}")

    @property
    def execution_enabled(self) -> bool:
        return self.execution_owner != "disabled"


def _error(source: Path | None, key: str, message: str) -> None:
    location = "" if source is None else f"{source}: "
    raise ConfigError(f"{location}{key}: {message}")


def _table(source: Path | None, value: Any, key: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        _error(source, key, f"must be a table, got {type(value).__name__}")
    return value


def _unknown_keys(source: Path | None, table: dict[str, Any], allowed: tuple[str, ...], prefix: str) -> None:
    for key in table:
        if key not in allowed:
            _error(source, f"{prefix}.{key}" if prefix else key, "unknown key")


def _string(source: Path | None, table: dict[str, Any], key: str, *, path: str) -> str:
    if key not in table:
        _error(source, path, "missing required key")
    value = table[key]
    if not isinstance(value, str):
        _error(source, path, f"must be a string, got {type(value).__name__}")
    return value


def _integer(source: Path | None, table: dict[str, Any], key: str, *, path: str) -> int:
    if key not in table:
        _error(source, path, "missing required key")
    value = table[key]
    if isinstance(value, bool) or not isinstance(value, int):
        _error(source, path, f"must be an integer, got {type(value).__name__}")
    return value


def _choice(source: Path | None, table: dict[str, Any], key: str, allowed: tuple[str, ...], *, path: str) -> str:
    value = _string(source, table, key, path=path)
    if value not in allowed:
        _error(source, path, f"must be one of {', '.join(allowed)}; got {value!r}")
    return value


def _repository(source: Path | None, value: str, path: str) -> str:
    if _REPOSITORY_RE.fullmatch(value) is None:
        _error(source, path, f"malformed repository {value!r}; expected 'Owner/Name'")
    if any(component in (".", "..") for component in value.split("/")):
        _error(source, path, f"repository {value!r} contains a '.' or '..' path component")
    return value


def _ref(source: Path | None, value: str, path: str) -> str:
    if value == "default":
        return value
    if len(value) > MAX_REF_LENGTH:
        _error(source, path, f"ref must be at most {MAX_REF_LENGTH} characters")
    if not value.startswith(("refs/heads/", "refs/tags/")):
        _error(source, path, "use 'default', 'refs/heads/<branch>' or 'refs/tags/<tag>'")
    name = value.split("/", 2)[2]
    if (
        not name
        or _REF_NAME_RE.fullmatch(name) is None
        or ".." in name
        or "//" in name
        or name.startswith(("/", "."))
        or name.endswith(("/", ".", ".lock"))
    ):
        _error(source, path, f"malformed ref {value!r}")
    return value


def _read_toml(path: Path) -> dict[str, Any]:
    try:
        raw = path.read_bytes()
    except FileNotFoundError:
        raise ConfigError(f"{path}: configuration file not found") from None
    except OSError as exc:
        raise ConfigError(f"{path}: configuration file is not readable: {exc}") from exc
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError as exc:
        raise ConfigError(f"{path}: configuration file is not valid UTF-8: {exc}") from exc
    try:
        return tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise ConfigError(f"{path}: malformed TOML: {exc}") from exc


def load_config(path: str | os.PathLike[str]) -> tuple[Config, Policy | None]:
    """Load and validate ``config.toml``; returns ``(config, None)``.

    The policy is loaded separately with :func:`attach_policy` (or
    :func:`load_config_and_policy`) so callers that only validate the authority-shaped
    file do not need a policy.
    """
    source = Path(path)
    document = _read_toml(source)
    _unknown_keys(source, document, _CONFIG_KEYS, "")
    schema_version = _string(source, document, "schema_version", path="schema_version")
    if schema_version != SCHEMA_VERSION:
        _error(source, "schema_version", f"unsupported version {schema_version!r}")
    repository = _repository(
        source, _string(source, document, "repository", path="repository"), "repository"
    )
    scan_owner = _choice(source, document, "scan_owner", OWNER_VALUES, path="scan_owner")
    execution_owner = _choice(
        source, document, "execution_owner", OWNER_VALUES, path="execution_owner"
    )
    if scan_owner in CONCRETE_OWNERS and execution_owner in CONCRETE_OWNERS:
        _error(
            source,
            "execution_owner",
            "scan_owner and execution_owner cannot both be concrete executors "
            "(one repository has one queue consumer)",
        )
    priority = _choice(source, document, "priority", PRIORITIES, path="priority")
    state_mode = _choice(source, document, "state_mode", STATE_MODES, path="state_mode")
    if "watch" not in document:
        _error(source, "watch", "missing required [watch] table")
    watch_table = _table(source, document["watch"], "watch")
    _unknown_keys(source, watch_table, ("interval_hours",), "watch")
    interval = _integer(source, watch_table, "interval_hours", path="watch.interval_hours")
    if not MIN_WATCH_HOURS <= interval <= MAX_WATCH_HOURS:
        _error(
            source,
            "watch.interval_hours",
            f"must be between {MIN_WATCH_HOURS} and {MAX_WATCH_HOURS}; got {interval}",
        )
    if "upstream" not in document:
        _error(source, "upstream", "missing required [[upstream]] entries")
    raw_upstreams = document["upstream"]
    if not isinstance(raw_upstreams, list) or not raw_upstreams:
        _error(source, "upstream", "at least one [[upstream]] entry is required")
    upstreams: list[UpstreamConfig] = []
    seen_ids: dict[str, int] = {}
    for index, entry in enumerate(raw_upstreams):
        prefix = f"upstream[{index}]"
        table = _table(source, entry, prefix)
        _unknown_keys(source, table, _UPSTREAM_KEYS, prefix)
        identifier = _string(source, table, "id", path=f"{prefix}.id")
        if not identifier or any(ch.isspace() for ch in identifier):
            _error(source, f"{prefix}.id", "must be a non-empty identifier without whitespace")
        if identifier.casefold() in seen_ids:
            _error(source, f"{prefix}.id", f"duplicate upstream id {identifier!r}")
        seen_ids[identifier.casefold()] = index
        upstream_repository = _repository(
            source,
            _string(source, table, "repository", path=f"{prefix}.repository"),
            f"{prefix}.repository",
        )
        if upstream_repository.casefold() == repository.casefold():
            _error(
                source,
                f"{prefix}.repository",
                "a repository may not monitor itself (it would receive its own tasks)",
            )
        ref = _ref(source, _string(source, table, "ref", path=f"{prefix}.ref"), f"{prefix}.ref")
        if "track" not in table:
            _error(source, f"{prefix}.track", "missing required key")
        raw_track = table["track"]
        if not isinstance(raw_track, list) or not raw_track:
            _error(source, f"{prefix}.track", "must be a non-empty array")
        track: list[str] = []
        for item_index, value in enumerate(raw_track):
            if not isinstance(value, str) or value not in TRACK_VALUES:
                _error(
                    source,
                    f"{prefix}.track[{item_index}]",
                    f"unknown track value {value!r}; allowed: {', '.join(TRACK_VALUES)}",
                )
            track.append(value)
        if len(set(track)) != len(track):
            _error(source, f"{prefix}.track", "duplicate track value")
        baseline = _choice(
            source, table, "baseline", BASELINES, path=f"{prefix}.baseline"
        )
        upstreams.append(
            UpstreamConfig(
                id=identifier,
                repository=upstream_repository,
                ref=ref,
                track=tuple(track),
                baseline=baseline,
            )
        )
    return (
        Config(
            schema_version=schema_version,
            repository=repository,
            scan_owner=scan_owner,
            execution_owner=execution_owner,
            priority=priority,
            state_mode=state_mode,
            watch=WatchConfig(interval_hours=interval),
            upstreams=tuple(upstreams),
            config_path=source,
        ),
        None,
    )


def load_policy(path: str | os.PathLike[str]) -> Policy:
    source = Path(path)
    document = _read_toml(source)
    _unknown_keys(source, document, _POLICY_KEYS, "")
    version = _integer(source, document, "schema_version", path="schema_version")
    if version != 1:
        _error(source, "schema_version", f"unsupported policy schema {version!r}; expected 1")
    if "allowlist" not in document:
        _error(source, "allowlist", "missing required [allowlist] table")
    allowlist_table = _table(source, document["allowlist"], "allowlist")
    _unknown_keys(source, allowlist_table, _ALLOWLIST_KEYS, "allowlist")

    def string_list(key: str, path: str) -> tuple[str, ...]:
        if key not in allowlist_table:
            _error(source, path, "missing required key")
        raw = allowlist_table[key]
        if not isinstance(raw, list) or not raw:
            _error(source, path, "must be a non-empty array of strings")
        values: list[str] = []
        for index, value in enumerate(raw):
            if not isinstance(value, str) or not value:
                _error(source, f"{path}[{index}]", "must be a non-empty string")
            values.append(value)
        return tuple(values)

    repositories = tuple(
        _repository(source, name, f"allowlist.repositories[{index}]")
        for index, name in enumerate(string_list("repositories", "allowlist.repositories"))
    )
    refs = tuple(
        _ref(source, name, f"allowlist.refs[{index}]")
        for index, name in enumerate(string_list("refs", "allowlist.refs"))
    )
    if "default" in refs:
        _error(
            source,
            "allowlist.refs",
            "allowlist entries must be fully qualified refs; 'default' is only valid in "
            "config.toml [[upstream]].ref and is resolved before this check",
        )
    if "rate_limit" not in document:
        _error(source, "rate_limit", "missing required [rate_limit] table")
    rate_table = _table(source, document["rate_limit"], "rate_limit")
    _unknown_keys(source, rate_table, _RATE_LIMIT_KEYS, "rate_limit")
    rate_limit = RateLimitPolicy(
        min_cooldown_seconds=_integer(
            source, rate_table, "min_cooldown_seconds", path="rate_limit.min_cooldown_seconds"
        ),
        max_retry_after_seconds=_integer(
            source, rate_table, "max_retry_after_seconds", path="rate_limit.max_retry_after_seconds"
        ),
        server_error_backoff_seconds=_integer(
            source,
            rate_table,
            "server_error_backoff_seconds",
            path="rate_limit.server_error_backoff_seconds",
        ),
    )
    for field_name, value in (
        ("min_cooldown_seconds", rate_limit.min_cooldown_seconds),
        ("max_retry_after_seconds", rate_limit.max_retry_after_seconds),
        ("server_error_backoff_seconds", rate_limit.server_error_backoff_seconds),
    ):
        if value < 1:
            _error(source, f"rate_limit.{field_name}", f"must be >= 1; got {value}")
    if rate_limit.min_cooldown_seconds > rate_limit.max_retry_after_seconds:
        _error(
            source,
            "rate_limit",
            "min_cooldown_seconds must not exceed max_retry_after_seconds",
        )
    if "scan" not in document:
        _error(source, "scan", "missing required [scan] table")
    scan_table = _table(source, document["scan"], "scan")
    _unknown_keys(source, scan_table, _SCAN_KEYS, "scan")
    max_commits = _integer(
        source, scan_table, "max_commits_per_task", path="scan.max_commits_per_task"
    )
    if not 1 <= max_commits <= 250:
        _error(source, "scan.max_commits_per_task", "must be between 1 and 250 (task schema limit)")
    mirrors_raw = document.get("mirrors", {})
    mirrors_table = _table(source, mirrors_raw, "mirrors") if mirrors_raw else {}
    mirrors: dict[str, str] = {}
    for key, value in mirrors_table.items():
        if not isinstance(key, str) or not key:
            _error(source, "mirrors", "mirror names must be non-empty strings")
        if not isinstance(value, str):
            _error(source, f"mirrors.{key}", "must be a string path")
        mirrors[key] = value
    return Policy(
        allowlist_repositories=repositories,
        allowlist_refs=refs,
        rate_limit=rate_limit,
        max_commits_per_task=max_commits,
        mirrors=mirrors,
    )


def load_config_and_policy(
    config_path: str | os.PathLike[str], policy_path: str | os.PathLike[str]
) -> tuple[Config, Policy]:
    """Load the authority-shaped config and the local policy, cross-checking them."""
    config, _ = load_config(config_path)
    policy = load_policy(policy_path)
    for upstream in config.upstreams:
        policy.check_upstream(upstream)
    return (
        Config(
            schema_version=config.schema_version,
            repository=config.repository,
            scan_owner=config.scan_owner,
            execution_owner=config.execution_owner,
            priority=config.priority,
            state_mode=config.state_mode,
            watch=config.watch,
            upstreams=config.upstreams,
            config_path=config.config_path,
            policy=policy,
        ),
        policy,
    )
