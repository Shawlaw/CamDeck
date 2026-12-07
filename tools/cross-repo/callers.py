#!/usr/bin/env python3
"""Caller contracts CamDeck Fork controls for the two sibling authorities (C13).

The two authority repositories publish a *frozen contract* (UpstreamSync) and a planned
*consumer* (AgentLoop); neither publishes a ``workflow_call`` reusable workflow yet.  What
we can do today is define — and pin with tests — the **caller side we control**:

* the exact interface CamDeck will require from the authority workflow (inputs, outputs,
  permissions, failure semantics, versioning);
* the SHA-pin rules (full 40-hex commit, never ``main``/``latest``/a tag);
* the install plan, including the owner authorization needed before anything runs;
* the exact ``BLOCKED_DEPENDENCY`` evidence when the authority artifact does not exist.

Nothing in this module installs a caller: ``available_caller_workflows()`` must show a
published reusable workflow in the lock before :func:`render_caller_yaml` will produce a
``uses:`` line.  Installing one is a reviewed change, not a runtime decision.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parents[1]
if str(TOOL_DIR) not in sys.path:
    sys.path.insert(0, str(TOOL_DIR))

import authority_lock  # noqa: E402

HEX40 = re.compile(r"^[0-9a-f]{40}$")
AUTHORITY_WORKFLOW_PATH_RE = re.compile(r"^\.github/workflows/[^@\s]+\.ya?ml$")
CONTRACT_VERSION_REQUIRED = "1.0.0"


@dataclass(frozen=True)
class CallerSpec:
    """The caller-side contract we require from one authority and will install ourselves."""

    caller_id: str
    authority_key: str
    title: str
    consumes_contract: str
    # What the authority must publish before a caller may exist.
    required_workflow_call: bool
    planned_authority_workflows: tuple[str, ...]
    # What we will install (our repository, reviewed change).
    install_workflow_path: str
    triggers: tuple[str, ...]
    permissions: dict[str, str]
    inputs: dict[str, str]
    observable_outputs: tuple[str, ...]
    failure_semantics: tuple[str, ...]
    blocked_dependency_ids: tuple[str, ...]
    owner_authorization: tuple[str, ...]
    # Reviewed, machine-checkable `with:` contract for the installed caller:
    #   {"kind": "exact", "value": ...}          exact reviewed value
    #   {"kind": "boolean", "reviewed_value": True, "live_requires_authorization": True}
    #   {"kind": "expression", "pattern": ..., "value": ...}
    #   {"kind": "owner_sandbox"}                owner-authorized sandbox repository: a value is
    #                                            always required and must equal the bound
    #                                            install_authorization.sandbox_repository
    # Every flag used by these rules (live_execution_authorized / allow_expression_inputs /
    # sandbox_repository) is read only from the authorization bound to the full reviewed
    # identity (caller + authority repository + reusable-workflow path).
    contract_inputs: dict[str, dict[str, Any]] = field(default_factory=dict)
    extra_preconditions: tuple[str, ...] = ()
    forbidden_permissions: tuple[str, ...] = ("contents: write", "pull-requests: write", "actions: write")


CALLERS: tuple[CallerSpec, ...] = (
    CallerSpec(
        caller_id="upstreamsync-watch",
        authority_key="upstreamsync",
        title="UpstreamSync watch caller (issue-task production)",
        consumes_contract="issue-task/v1@1.0.0",
        required_workflow_call=True,
        planned_authority_workflows=(
            ".github/workflows/watch.yml",
            ".github/workflows/scheduler-example.yml",
        ),
        install_workflow_path=".github/workflows/upstream-sync.yml",
        triggers=("workflow_dispatch", "schedule:17 */6 * * *"),
        permissions={"contents": "read", "issues": "write"},
        inputs={
            "config": "tools/upstream-sync/config.toml",
            "dry-run": "true (until the owner authorizes a live run)",
            "target-repository": "Shawlaw/CamDeck",
        },
        contract_inputs={
            "config": {"kind": "exact", "value": "tools/upstream-sync/config.toml"},
            "dry-run": {"kind": "boolean", "reviewed_value": True, "live_requires_authorization": True},
            "target-repository": {"kind": "exact", "value": "Shawlaw/CamDeck"},
        },
        observable_outputs=(
            "one contract-checked issue per new upstream commit range/release/advisory",
            "deterministic task id (`task-<sha256>`) reused on every re-run",
            "QUOTA_WAIT state surfaced on 429/403 with Retry-After, never a busy loop",
            "no silent baseline advance on history rewrite",
        ),
        failure_semantics=(
            "fail closed: no issue is created when the contract or the authority lookup fails",
            "idempotent: a re-run never creates a duplicate issue (ledger + issue body task id)",
            "read-only outside `issues: write`: no push, no release, no tag, no workflow edit",
            "non-zero exit on contract violation; QUOTA_WAIT is a state, not a success",
        ),
        blocked_dependency_ids=("BD-UPSTREAMSYNC-REUSABLE-WORKFLOW", "BD-UPSTREAMSYNC-PUBLISHED-CLI", "BD-OWNER-ENABLES-ACTIONS"),
        owner_authorization=(
            "owner enables GitHub Actions (docs/ci/README.md section 8)",
            "owner authorizes the install PR (independent reviewer names base/head SHAs)",
            "owner authorizes the first scheduled dry run against an isolated sandbox repo",
        ),
        extra_preconditions=(
            "`schedule` is a forbidden trigger in scripts/ci/validate_workflows.py today: the "
            "install PR must extend the reviewed allowlist/trigger policy in the same change",
            "scripts/ci/verify_action_pins.py currently understands only action refs; the install "
            "PR must teach it the `owner/repo/.github/workflows/x.yml@<sha>` reusable-workflow form "
            "and add a `[reusable_workflows]` table to tools.lock.toml",
        ),
    ),
    CallerSpec(
        caller_id="agentloop-issue-task",
        authority_key="agentloop",
        title="AgentLoop issue-task consumer caller (execution bridge)",
        consumes_contract="issue-task/v1@1.0.0",
        required_workflow_call=True,
        planned_authority_workflows=(),
        install_workflow_path=".github/workflows/agentloop.yml",
        triggers=("workflow_dispatch",),
        permissions={"contents": "read", "issues": "write"},
        inputs={
            "issue-number": "the contract-checked issue to process (never free text)",
            "sandbox-repository": "owner-authorized private sandbox repo (E11)",
            "dry-run": "true until the owner authorizes live execution",
        },
        contract_inputs={
            "issue-number": {
                "kind": "expression",
                "pattern": r"^\$\{\{\s*inputs\.issue_number\s*\}\}$",
                "value": "${{ inputs.issue_number }}",
            },
            "sandbox-repository": {"kind": "owner_sandbox"},
            "dry-run": {"kind": "boolean", "reviewed_value": True, "live_requires_authorization": True},
        },
        observable_outputs=(
            "head-bound review verdict (base/head SHAs) stored in the issue/ledger",
            "task state transition recorded through the issue-task envelope",
            "no merge without explicit owner approval",
        ),
        failure_semantics=(
            "fail closed on missing/unverifiable authorization (issue author, run id, task id)",
            "fail closed when test selection is empty or unresolvable (AgentLoop #3 behaviour)",
            "verdict invalidated when base/head changes; CI re-runs on the exact head",
            "no model output is treated as authorization; no secret or raw log leaves the sandbox",
        ),
        blocked_dependency_ids=("BD-AGENTLOOP-REUSABLE-WORKFLOW", "BD-REAL-SANDBOX-LOOP-EVIDENCE", "BD-OWNER-ENABLES-ACTIONS"),
        owner_authorization=(
            "owner enables GitHub Actions (docs/ci/README.md section 8)",
            "owner provides a private sandbox repository and authorizes a dispatch there",
            "owner authorizes live execution explicitly (AgentLoop defaults to disabled)",
            "owner resolves the missing AgentLoop license before consuming its workflow",
        ),
        extra_preconditions=(
            "AgentLoop must publish a `workflow_call` reusable workflow with a documented "
            "input/output interface; its `tests.yml`/`contract.yml` are its own CI",
            "AgentLoop ships an MIT LICENSE only for the vendored contract "
            "(`contracts/issue-task/LICENSE`, byte-identical to UpstreamSync's); its own "
            "source/workflow has no repository-level licence, so the owner must approve a "
            "licence/usage decision before its workflow is consumed",
        ),
    ),
)


def load_lock(path: Path = authority_lock.DEFAULT_LOCK) -> dict[str, Any]:
    return authority_lock.load_lock(path)


def available_caller_workflows(lock: dict[str, Any], spec: CallerSpec) -> list[str]:
    """Authority workflow paths at the observed head that declare ``workflow_call``."""
    authority = lock["authorities"][spec.authority_key]
    return [entry["path"] for entry in authority["workflows"] if entry.get("workflow_call") is True]


EXPRESSION_RE = re.compile(r"^\$\{\{\s*(?:inputs|github)\.[A-Za-z0-9_.-]+\s*\}\}$")
AUTHORITY_REPOSITORIES = {
    "upstreamsync": "Shawlaw/UpstreamSync",
    "agentloop": "Shawlaw/AgentLoop",
}


def _trigger_names(workflow: dict[str, Any]) -> list[str]:
    value = workflow.get("on", workflow.get(True))
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        return [str(item) for item in value]
    if isinstance(value, dict):
        return [str(key) for key in value]
    return []


def _schedule_crons(workflow: dict[str, Any]) -> list[str]:
    value = workflow.get("on", workflow.get(True))
    if not isinstance(value, dict) or "schedule" not in value:
        return []
    entries = value.get("schedule") or []
    crons: list[str] = []
    for entry in entries if isinstance(entries, list) else []:
        if isinstance(entry, dict) and isinstance(entry.get("cron"), str):
            crons.append(entry["cron"])
    return crons


def expected_triggers(spec: CallerSpec) -> tuple[set[str], str | None]:
    """The exact trigger set a caller contract allows, plus its reviewed cron if any."""
    names = {"workflow_dispatch"}  # mandatory for dry runs / manual re-runs
    cron = None
    for trigger in spec.triggers:
        name, _, value = trigger.partition(":")
        names.add(name)
        if name == "schedule":
            cron = value
    return names, cron


def caller_workflow_reference(lock: dict[str, Any], spec: CallerSpec) -> str | None:
    authority = (lock.get("authorities") or {}).get(spec.authority_key) or {}
    reusable = authority.get("reusable_workflow")
    if not reusable:
        return None
    return f"{authority.get('repository', AUTHORITY_REPOSITORIES[spec.authority_key])}/{reusable['path']}@{reusable['sha']}"


def _spec_for_reference(lock: dict[str, Any], ref: str) -> CallerSpec | None:
    for spec in CALLERS:
        if caller_workflow_reference(lock, spec) == ref:
            return spec
    return None


def authority_identity(lock: dict[str, Any], spec: CallerSpec) -> tuple[str, str] | None:
    """The reviewed ``(authority repository, reusable-workflow path)`` published for a spec.

    ``None`` until the lock records ``authorities.<key>.reusable_workflow``: an
    authorization cannot be bound before the workflow it authorizes is published.
    """
    authority = (lock.get("authorities") or {}).get(spec.authority_key)
    if not isinstance(authority, dict):
        return None
    reusable = authority.get("reusable_workflow")
    if not isinstance(reusable, dict):
        return None
    repository = authority.get("repository") or AUTHORITY_REPOSITORIES[spec.authority_key]
    path = reusable.get("path")
    if not isinstance(repository, str) or not isinstance(path, str):
        return None
    return repository, path


def _authorization_for(
    lock: dict[str, Any], spec: CallerSpec
) -> tuple[dict[str, Any] | None, list[str]]:
    """The single ``install_authorization`` entry bound to the spec's reviewed identity.

    C13-R4-01: a matching caller id alone is not authorization.  The entry must also name
    the authority repository **and** the reusable-workflow path the lock publishes for that
    authority, so ``live_execution_authorized`` / ``allow_expression_inputs`` /
    ``sandbox_repository`` can only ever be harvested from the correctly bound entry.
    Returns ``(entry, problems)``; ``problems`` reports an ambiguous (duplicate) binding.
    """
    identity = authority_identity(lock, spec)
    if identity is None:
        return None, []
    repository, path = identity
    entries = lock.get("install_authorization")
    if not isinstance(entries, list):
        return None, []
    bound = [
        entry
        for entry in entries
        if isinstance(entry, dict)
        and entry.get("caller") == spec.caller_id
        and entry.get("owner_authorized") is True
        and entry.get("authority_repository") == repository
        and entry.get("reusable_workflow_path") == path
    ]
    if len(bound) > 1:
        return None, [
            f"caller {spec.caller_id!r}: {len(bound)} install_authorization entries bind to "
            f"{repository}/{path}; exactly one reviewed authorization is allowed"
        ]
    return (bound[0] if bound else None), []


def lock_binding_problems(lock: dict[str, Any], workflow_pins: dict[str, str]) -> list[str]:
    """Bind the whole authority lock to the reviewed identity, independent of the loader.

    C13-R4-01/-R4-02/residuals: the shared enforcement for both layers.  Even when an
    in-memory lock reaches the checker without going through ``authority_lock.load_lock``
    (tests, future tooling), crossed/extra authorizations, a mismatched reviewed caller and
    a reusable-workflow tag that disagrees with ``tools.lock.toml`` are all rejected here.
    ``scripts/ci/validate_workflows.py`` and the independent ``permission-scope``
    integration-policy check both call this function.
    """
    problems: list[str] = []
    authorities = lock.get("authorities")
    authorizations = lock.get("install_authorization")
    if isinstance(authorities, dict):
        problems.extend(authority_lock.authorization_binding_problems(authorities, authorizations))
    # The caller table and the lock's reviewed mapping must be the same one-to-one mapping.
    for spec in CALLERS:
        expected_caller = authority_lock.REVIEWED_CALLER_BY_AUTHORITY.get(spec.authority_key)
        if expected_caller != spec.caller_id:
            problems.append(
                f"callers.py: {spec.caller_id!r} != the reviewed caller {expected_caller!r} for "
                f"authority {spec.authority_key!r} (authority_lock.REVIEWED_CALLER_BY_AUTHORITY)"
            )
    # Residual (a): the optional tag is part of the mapping, so it must equal the
    # tools.lock.toml tag for the same pinned ref — a divergent tag is a review failure.
    published = authority_lock.published_workflows(authorities if isinstance(authorities, dict) else {})
    for authority_key, identity in published.items():
        ref = f"{identity['repository']}/{identity['path']}@{identity['sha']}"
        locked_tag = workflow_pins.get(ref)
        if locked_tag is None:
            continue
        tag = identity.get("tag")
        if not isinstance(tag, str) or not tag:
            problems.append(
                f"authorities.{authority_key}.reusable_workflow.tag is missing while "
                f"tools.lock.toml [reusable_workflows] pins {ref} as {locked_tag!r}; the tag "
                "participates in the reviewed mapping"
            )
        elif tag != locked_tag:
            problems.append(
                f"authorities.{authority_key}.reusable_workflow.tag {tag!r} != tools.lock.toml "
                f"[reusable_workflows] tag {locked_tag!r} for {ref}"
            )
    return problems


def _input_problems(
    spec: CallerSpec, with_values: dict[str, Any], authorization: dict[str, Any] | None
) -> list[str]:
    problems: list[str] = []
    expected = set(spec.contract_inputs)
    actual = set(with_values)
    for key in sorted(actual - expected):
        problems.append(f"with.{key}: is not a reviewed input for {spec.caller_id}")
    for key in sorted(expected - actual):
        problems.append(f"with.{key}: required reviewed input is missing")
    live_authorized = bool(authorization and authorization.get("live_execution_authorized") is True)
    expression_authorized = bool(authorization and authorization.get("allow_expression_inputs") is True)
    for key in sorted(expected & actual):
        rule = spec.contract_inputs[key]
        value = with_values[key]
        kind = rule.get("kind")
        if kind == "exact":
            if value == rule.get("value"):
                continue
            if isinstance(value, str) and EXPRESSION_RE.match(value):
                if expression_authorized:
                    continue
                problems.append(
                    f"with.{key}: {value!r} is an expression; the bound install_authorization "
                    "must set allow_expression_inputs=true (owner flag) for it to be accepted"
                )
            else:
                problems.append(f"with.{key}: {value!r} != the reviewed value {rule.get('value')!r}")
        elif kind == "boolean":
            if not isinstance(value, bool):
                problems.append(f"with.{key}: must be a boolean, found {value!r}")
            elif value is not True and not live_authorized:
                problems.append(
                    f"with.{key}: must be true until live execution is authorized "
                    "(install_authorization.live_execution_authorized is not set)"
                )
        elif kind == "expression":
            if not (isinstance(value, str) and re.fullmatch(str(rule.get("pattern")), value)):
                problems.append(f"with.{key}: {value!r} is not the reviewed expression")
        elif kind == "owner_sandbox":
            sandbox = (authorization or {}).get("sandbox_repository")
            # Residual (b): equality whenever a sandbox input is present.  A non-empty value
            # that no owner authorization recorded would be an unreviewed sandbox, so the
            # authorization must name the sandbox even before a mismatch is considered.
            if not (isinstance(value, str) and value.strip()):
                problems.append(f"with.{key}: a non-empty sandbox repository is required")
            elif not (isinstance(sandbox, str) and sandbox.strip()):
                problems.append(
                    f"with.{key}: {value!r} cannot be reviewed because the install authorization "
                    "does not record install_authorization.sandbox_repository; the sandbox input "
                    "must equal the owner-authorized sandbox whenever it is present"
                )
            elif value != sandbox:
                problems.append(f"with.{key}: {value!r} != the owner-authorized sandbox {sandbox!r}")
        else:
            problems.append(f"with.{key}: unknown contract rule {kind!r}")
    return problems


def caller_contract_problems(
    workflow: dict[str, Any], workflow_pins: dict[str, str], lock: dict[str, Any]
) -> list[str]:
    """Enforce the CallerSpec on a parsed caller workflow (triggers, inputs, single job).

    Returns an empty list when the workflow calls no reviewed reusable workflow.  The same
    function backs both ``scripts/ci/validate_workflows.py`` and the independent
    ``permission-scope`` integration-policy check.
    """
    jobs = workflow.get("jobs") or {}
    if not isinstance(jobs, dict):
        return ["jobs: expected a mapping"]

    def is_caller_ref(ref: str) -> bool:
        return ref in workflow_pins or _spec_for_reference(lock, ref) is not None

    caller_jobs = {
        str(job_id): job
        for job_id, job in jobs.items()
        if isinstance(job, dict) and isinstance(job.get("uses"), str) and is_caller_ref(job["uses"])
    }
    if not caller_jobs:
        return []
    problems: list[str] = []
    if len(caller_jobs) != 1:
        problems.append(
            "a caller workflow must contain exactly one reviewed reusable-workflow job; found "
            + ", ".join(sorted(caller_jobs))
        )
    if len(jobs) != 1:
        problems.append(
            "a caller workflow must contain exactly one job (the reviewed caller job); found "
            + ", ".join(sorted(str(job_id) for job_id in jobs))
        )
    if len(caller_jobs) != 1:
        return problems
    job_id, job = next(iter(caller_jobs.items()))
    ref = job["uses"]
    spec = _spec_for_reference(lock, ref)
    if spec is None:
        problems.append(
            f"uses {ref!r} has no reviewed caller contract in tools/cross-repo/callers.py + "
            "tools/cross-repo/authority-lock.json"
        )
        return problems
    authorization, authorization_problems = _authorization_for(lock, spec)
    problems.extend(authorization_problems)
    if authorization is None:
        identity = authority_identity(lock, spec)
        target = f" {identity[0]}/{identity[1]}" if identity is not None else ""
        problems.append(
            f"caller {spec.caller_id!r} has no owner authorization for{target}: "
            "tools/cross-repo/authority-lock.json install_authorization must contain exactly one "
            "entry with caller, authority_repository and reusable_workflow_path bound to the "
            "published workflow and owner_authorized=true"
        )
    if job_id != spec.caller_id:
        problems.append(
            f"caller job must be named {spec.caller_id!r} to match the reviewed contract; found {job_id!r}"
        )
    job_permissions = job.get("permissions") or {}
    if job_permissions != spec.permissions:
        problems.append(
            f"caller job permissions must be {spec.permissions!r}, found {job_permissions!r}"
        )

    expected_names, expected_cron = expected_triggers(spec)
    actual_names = set(_trigger_names(workflow))
    unexpected = sorted(actual_names - expected_names)
    missing = sorted(expected_names - actual_names)
    if unexpected:
        problems.append(
            "trigger(s) not allowed by the caller contract: " + ", ".join(unexpected)
        )
    if missing:
        problems.append("required caller trigger(s) missing: " + ", ".join(missing))
    if "schedule" in expected_names:
        crons = _schedule_crons(workflow)
        if crons != [expected_cron]:
            problems.append(
                f"schedule cron must be {expected_cron!r} exactly, found {crons!r}"
            )
    elif "schedule" in actual_names:
        problems.append("schedule is not part of this caller contract")

    with_values = job.get("with") or {}
    if not isinstance(with_values, dict):
        problems.append("caller job with: must be a mapping")
    else:
        problems.extend(_input_problems(spec, with_values, authorization))
    return problems


def validate_caller_contract(
    workflow: dict[str, Any], workflow_pins: dict[str, str], lock: dict[str, Any], where: str = "caller"
) -> list[str]:
    """Convenience wrapper that prefixes contract problems with the workflow name."""
    return [f"{where}: {problem}" for problem in caller_contract_problems(workflow, workflow_pins, lock)]


def evaluate(spec: CallerSpec, lock: dict[str, Any]) -> dict[str, Any]:
    """Offline readiness check: can this caller be installed from a pinned authority SHA?"""
    authority = lock["authorities"][spec.authority_key]
    reusable_paths = available_caller_workflows(lock, spec)
    missing: list[str] = []
    if spec.required_workflow_call and not reusable_paths:
        missing.append("published workflow_call reusable workflow")
    if authority.get("reusable_workflow") is None:
        missing.append("locked reusable-workflow commit (full 40-hex SHA) in the authority lock")
    if spec.authority_key == "agentloop" and authority.get("repository_level_license_file_present") is not True:
        missing.append(
            "repository-level licence covering AgentLoop's own source/workflow "
            "(only its vendored contract is MIT; the repo API reports license=null)"
        )
    if spec.authority_key == "upstreamsync":
        revision = (lock["contract"].get("version") or "")
        if revision != spec.consumes_contract.split("@", 1)[-1]:
            missing.append(f"contract version {revision} != caller requirement {spec.consumes_contract}")
    dependencies = {
        item["id"]: item for item in lock["blocked_dependencies"] if item["id"] in spec.blocked_dependency_ids
    }
    not_blocked = sorted(set(spec.blocked_dependency_ids) - set(dependencies))
    if not_blocked:
        missing.append("unrecorded blocked dependency id(s): " + ", ".join(not_blocked))
    status = "READY_FOR_OWNER_AUTHORIZATION" if not missing else "BLOCKED_DEPENDENCY"
    return {
        "caller_id": spec.caller_id,
        "title": spec.title,
        "authority": authority["repository"],
        "authority_observed_head": authority["observed_head"],
        "authority_observed_at_utc": authority["observed_at_utc"],
        "contract": spec.consumes_contract,
        "status": status,
        "missing": missing,
        "evidence": {
            "observed_workflows": [
                {"path": entry["path"], "workflow_call": entry["workflow_call"]}
                for entry in authority["workflows"]
            ],
            "tags": authority["tags"],
            "releases": authority["releases"],
            "planned_authority_workflows": list(spec.planned_authority_workflows),
        },
        "blocked_dependencies": [
            {
                "id": dependency_id,
                "required_artifact": dependencies[dependency_id]["required_artifact"],
                "unblock_condition": dependencies[dependency_id]["unblock_condition"],
            }
            for dependency_id in spec.blocked_dependency_ids
            if dependency_id in dependencies
        ],
        "install_plan": install_plan(spec, lock),
    }


def install_plan(spec: CallerSpec, lock: dict[str, Any]) -> dict[str, Any]:
    """The reviewed-change plan for installing this caller once the authority publishes."""
    authority = lock["authorities"][spec.authority_key]
    # The workflow path is known only after publication; the planned name is a placeholder.
    workflow_path = (
        spec.planned_authority_workflows[0]
        if spec.planned_authority_workflows
        else "<published reusable workflow path>"
    )
    return {
        "caller_workflow_path": spec.install_workflow_path,
        "authority_workflow": f"{authority['repository']}/{workflow_path}",
        "uses_template": f"{authority['repository']}/{workflow_path}@<FULL_40_HEX_COMMIT_SHA>",
        "sha_pin": {
            "rule": "full 40-hex commit of the authority repository; the tag is resolved once "
            "and recorded next to the SHA",
            "current": None,
            "forbidden": ["main", "latest", "branch name", "mutable tag", "short sha"],
            "recorded_in": "tools.lock.toml ([reusable_workflows], added by the install PR)",
        },
        "triggers": list(spec.triggers),
        "trigger_contract": {
            "expected": sorted(expected_triggers(spec)[0]),
            "cron": expected_triggers(spec)[1],
            "forbidden": ["pull_request", "push", "workflow_run", "pull_request_target"],
        },
        "input_contract": {key: dict(rule) for key, rule in spec.contract_inputs.items()},
        "permissions": dict(spec.permissions),
        "forbidden_permissions": list(spec.forbidden_permissions),
        "concurrency": f"{spec.caller_id}-${{{{ github.repository }}}} with cancel-in-progress: false",
        "inputs": dict(spec.inputs),
        "observable_outputs": list(spec.observable_outputs),
        "failure_semantics": list(spec.failure_semantics),
        "preconditions": [
            "authority publishes workflow_call at a full commit SHA",
            "the resolved SHA is reviewed and recorded in tools.lock.toml [reusable_workflows] "
            "before first use",
            "the install PR records the reviewed workflow in "
            "tools/cross-repo/authority-lock.json (authorities.<key>.reusable_workflow with "
            "workflow_call=true, path, full 40-hex sha and the tag that tools.lock.toml records) "
            "plus exactly one install_authorization entry bound to the same caller, "
            "authority_repository and reusable_workflow_path with owner_authorized=true; "
            "authority_lock.load_lock rejects a published workflow without that owner "
            "authorization and rejects extra/crossed authorization entries",
            "scripts/ci/validate_workflows.py is extended for this workflow in the same PR: the "
            "file is added to the reviewed allowlist, a reusable `uses:` job is accepted (no "
            "runs-on/steps/checkout/timeout-minutes/secrets; keys limited to "
            "name/uses/with/permissions/needs/if/concurrency/strategy), the job id is added to "
            "REQUIRED_JOBS where applicable, workflow-level permissions stay exactly "
            "`contents: read`, `issues: write` is allowed only on the reviewed reusable-workflow "
            "job, the caller workflow contains no ordinary jobs, and `schedule` is allowed only "
            "in such a reviewed caller; a pinned-looking string in a comment or `run:` block "
            "never grants anything (the gate is parsed YAML)",
            "scripts/ci/verify_action_pins.py is extended for the same PR: it accepts "
            "`owner/repo/.github/workflows/x.yml@<sha>` references recorded in "
            "tools.lock.toml [reusable_workflows]; offline mode checks shape+lock only and the "
            "full run resolves tag -> commit (API + git ls-remote) and proves the workflow file "
            "exists at the pinned SHA",
            "tools/cross-repo/integration_policy.py accepts the READY caller only when the lock "
            "records the published workflow and the installed caller workflow references that "
            "exact repo/path/SHA",
            *spec.extra_preconditions,
        ],
        "owner_authorization": list(spec.owner_authorization),
        "verification": [
            "python tools/cross-repo/callers.py --json <evidence>",
            "python scripts/ci/validate_workflows.py",
            "python scripts/ci/verify_action_pins.py --workflows-only",
            "dry run with dry-run=true against the owner-authorized sandbox repo before any live run",
        ],
        "rollback": "delete the caller workflow or leave it workflow_dispatch-only; never force-push "
        "the ledger and never delete issues to reset dedupe",
    }


def render_caller_yaml(
    spec: CallerSpec,
    sha: str,
    authority_workflow_path: str | None = None,
    workflow_tag: str | None = None,
    input_values: dict[str, Any] | None = None,
) -> str:
    """Render the reviewed caller workflow for a *pinned* authority commit.

    Refuses anything that is not a full 40-hex commit: an unpinned caller is the exact
    failure mode this task is meant to prevent, and it is deliberately not renderable.
    The locked tag is emitted as the trailing comment the workflow validator requires
    (``comment '' does not match the locked workflow tag`` otherwise).
    ``authority_workflow_path`` is required for an authority (AgentLoop) whose reusable
    workflow path is only known after publication.  ``with:`` values are rendered from the
    reviewed contract (``exact``/``boolean``/``expression``); an ``owner_sandbox`` value
    must be supplied explicitly.
    """
    if HEX40.match(sha) is None:
        raise ValueError(
            f"{sha!r} is not a full 40-hex commit SHA; the caller must be pinned to an immutable commit"
        )
    if not workflow_tag:
        raise ValueError(
            f"{spec.caller_id}: the locked workflow tag is required as the pin comment "
            "(tools.lock.toml [reusable_workflows] records it)"
        )
    workflow_path = authority_workflow_path or (
        spec.planned_authority_workflows[0] if spec.planned_authority_workflows else None
    )
    if not workflow_path:
        raise ValueError(
            f"{spec.caller_id}: the authority has not published a reusable workflow path yet; "
            "there is nothing to pin"
        )
    if not AUTHORITY_WORKFLOW_PATH_RE.match(workflow_path):
        raise ValueError(
            f"{workflow_path!r} is not a .github/workflows/*.yml path; only a reusable workflow "
            "under .github/workflows may be called"
        )
    values = dict(input_values or {})
    unknown = sorted(set(values) - set(spec.contract_inputs))
    if unknown:
        raise ValueError(f"{spec.caller_id}: unreviewed input(s): {', '.join(unknown)}")
    rendered_inputs: list[str] = []
    for key, rule in spec.contract_inputs.items():
        if key in values:
            value = values[key]
        elif rule["kind"] == "exact":
            value = rule["value"]
        elif rule["kind"] == "boolean":
            value = rule.get("reviewed_value", True)
        elif rule["kind"] == "expression":
            value = rule["value"]
        elif rule["kind"] == "owner_sandbox":
            raise ValueError(
                f"{spec.caller_id}: with.{key} needs the owner-authorized sandbox repository "
                "value (callers.py --sandbox-repository)"
            )
        else:  # pragma: no cover - dataclass rules are static
            raise ValueError(f"{spec.caller_id}: unknown contract rule for {key}")
        rendered_inputs.append(f"      {key}: {json.dumps(value)}")
    authority_repo = {
        "upstreamsync": "Shawlaw/UpstreamSync",
        "agentloop": "Shawlaw/AgentLoop",
    }[spec.authority_key]
    # Workflow-level permissions are exactly read-only; the reviewed write scope lives only
    # on the reusable-workflow job (validate_workflows.py rejects anything else).
    permissions = "\n".join(f"  {key}: {value}" for key, value in spec.permissions.items())
    triggers = []
    for trigger in spec.triggers:
        if trigger.startswith("schedule:"):
            triggers.append(f"  schedule:\n    - cron: \"{trigger.split(':', 1)[1]}\"")
        else:
            triggers.append(f"  {trigger}: {{}}")
    return (
        f"# Generated install plan for {spec.caller_id}: NOT installed until the owner authorizes.\n"
        f"name: {spec.caller_id}\n"
        "on:\n"
        + "\n".join(triggers)
        + "\n\npermissions:\n  contents: read\n"
        + f"\n\nconcurrency:\n  group: {spec.caller_id}-${{{{ github.repository }}}}\n  cancel-in-progress: false\n\n"
        "jobs:\n"
        f"  {spec.caller_id}:\n"
        f"    uses: {authority_repo}/{workflow_path}@{sha}  # {workflow_tag}\n"
        "    permissions:\n"
        + "\n".join(f"      {key}: {value}" for key, value in spec.permissions.items())
        + ("\n    with:\n" + "\n".join(rendered_inputs) if rendered_inputs else "")
        + "\n"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Evaluate the caller contracts for the two authorities")
    parser.add_argument("--lock", type=Path, default=authority_lock.DEFAULT_LOCK)
    parser.add_argument("--json", type=Path, default=None)
    parser.add_argument("--render", choices=[spec.caller_id for spec in CALLERS], default=None)
    parser.add_argument("--sha", default=None, help="full 40-hex authority commit for --render")
    parser.add_argument(
        "--workflow-path",
        default=None,
        help="authority reusable-workflow path for --render (required when it is only known after publication)",
    )
    parser.add_argument(
        "--tag",
        default=None,
        help="locked workflow tag for --render (emitted as the pin comment; required)",
    )
    parser.add_argument(
        "--sandbox-repository",
        default=None,
        help="owner-authorized sandbox repository for the AgentLoop caller --render",
    )
    args = parser.parse_args(argv)

    try:
        lock = load_lock(args.lock)
    except (authority_lock.LockError, authority_lock.ContractViolation) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 2

    if args.render is not None:
        spec = next(spec for spec in CALLERS if spec.caller_id == args.render)
        if args.sha is None:
            print(
                f"BLOCKED_DEPENDENCY {spec.caller_id}: no authority workflow to install; "
                "pass --sha only after the authority publishes workflow_call",
                file=sys.stderr,
            )
            return 1
        input_values = {}
        if args.sandbox_repository:
            input_values["sandbox-repository"] = args.sandbox_repository
        try:
            sys.stdout.write(
                render_caller_yaml(spec, args.sha, args.workflow_path, args.tag, input_values or None)
            )
        except ValueError as exc:
            print(f"FAIL {exc}", file=sys.stderr)
            return 1
        return 0

    report = {
        "schema": "camdeck.cross-repo.callers/v1",
        "callers": [evaluate(spec, lock) for spec in CALLERS],
        "blocked": [item["id"] for item in lock["blocked_dependencies"]],
    }
    if args.json is not None:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    failed = False
    for caller in report["callers"]:
        print(f"{caller['status']}  {caller['caller_id']}  ({caller['authority']})")
        print(f"  observed head {caller['authority_observed_head']} at {caller['authority_observed_at_utc']}")
        print("  authority workflows: " + ", ".join(
            f"{item['path']} workflow_call={item['workflow_call']}" for item in caller["evidence"]["observed_workflows"]
        ))
        for missing in caller["missing"]:
            print(f"  missing: {missing}")
        for dependency in caller["blocked_dependencies"]:
            print(f"  {dependency['id']}: {dependency['required_artifact']}")
        if caller["status"] != "BLOCKED_DEPENDENCY":
            failed = True
    print(
        "RESULT: both callers are BLOCKED_DEPENDENCY; install plan recorded in tools/cross-repo/authority-lock.json"
    )
    if failed:
        print("FAIL a caller claims readiness without a published+lockspec reusable workflow", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
