#!/usr/bin/env python3
"""Generate a deterministic CycloneDX 1.6 SBOM from the committed lockfiles.

Why a repository script instead of an SBOM action: the SBOM must describe exactly the
dependency set the other jobs build, must be reproducible from a checkout, and must not
add another unpinned third-party action or a network fetch to the pipeline.  Everything
below is Python standard library (``tomllib``/``json``/``hashlib``), so the generator
itself is reviewable source.

Inputs (all committed except the Go inventory, which ``ci.yml`` derives from the same
materialised engine tree that produced the binary):

* ``Cargo.lock``                      -> pkg:cargo components (sha256 checksums)
* ``apps/web/package-lock.json``      -> pkg:npm components (sha512 integrity)
* ``requirements-ci.txt``             -> pkg:pypi components (hash-locked sha256)
* ``engine/go-modules.json``          -> pkg:golang components (``go list -m -json all``)
* ``tools.lock.toml`` ``[github_actions]`` -> pkg:github components for the pinned actions

Output properties:

* components are sorted by ``bom-ref``; the serial number is a UUIDv5 over the component
  digest and the timestamp comes from ``--source-date-epoch``, so two runs over the same
  commit produce byte-identical files (and therefore a meaningful SBOM hash);
* no timestamps, paths or hostnames leak into component data.

Usage::

    python scripts/ci/generate_sbom.py --output sbom/camdeck-fork.cdx.json \
        --commit "$GITHUB_SHA" --go-sum engine/go.sum \
        --source-date-epoch "$(git log -1 --format=%ct)"
    python scripts/ci/generate_sbom.py --verify sbom/camdeck-fork.cdx.json

Exit codes: 0 = written/verified, 1 = input or validation failure, 2 = usage error.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import datetime as dt
import hashlib
import json
import re
import sys
import tomllib
import uuid
from pathlib import Path
from typing import Any, Iterable

REPO_ROOT = Path(__file__).resolve().parents[2]
SPEC_VERSION = "1.6"
GENERATOR_NAME = "scripts/ci/generate_sbom.py"
GENERATOR_VERSION = "1.0.0"
ROOT_BOM_REF = "camdeck-fork"
SERIAL_NAMESPACE = uuid.UUID("6f1a2f0e-6a1c-5a2e-9d1b-4c0b0a4b7c11")

REQUIREMENT_RE = re.compile(r"^(?P<name>[A-Za-z0-9_.-]+)==(?P<version>[A-Za-z0-9_.+-]+)")
HASH_RE = re.compile(r"--hash=sha256:(?P<digest>[0-9a-f]{64})")
NPM_INTEGRITY_RE = re.compile(r"^(?P<algorithm>sha512|sha256|sha1)-(?P<value>[A-Za-z0-9+/=]+)$")


class SbomError(RuntimeError):
    """An input was missing or the SBOM does not satisfy the schema subset we assert."""


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# --------------------------------------------------------------------------- inputs


def cargo_components(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        raise SbomError(f"{path}: Cargo.lock is missing")
    with path.open("rb") as handle:
        lock = tomllib.load(handle)
    components: list[dict[str, Any]] = []
    for package in lock.get("package", []):
        name, version = package.get("name"), package.get("version")
        if not name or not version:
            continue
        purl = f"pkg:cargo/{name}@{version}"
        component: dict[str, Any] = {
            "type": "library",
            "bom-ref": purl,
            "name": name,
            "version": version,
            "purl": purl,
            "properties": [{"name": "camdeck:ecosystem", "value": "cargo"}],
        }
        checksum = package.get("checksum")
        if isinstance(checksum, str) and re.fullmatch(r"[0-9a-f]{64}", checksum):
            component["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        source = package.get("source")
        if isinstance(source, str) and source.startswith("registry+"):
            component["externalReferences"] = [{"type": "distribution", "url": source[len("registry+"):]}]
        components.append(component)
    return components


def npm_components(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        raise SbomError(f"{path}: package-lock.json is missing")
    lock = json.loads(path.read_text(encoding="utf-8"))
    packages = lock.get("packages")
    if not isinstance(packages, dict):
        raise SbomError(f"{path}: lockfile v3 'packages' map is missing")
    components: list[dict[str, Any]] = []
    for key, entry in packages.items():
        if key == "" or not isinstance(entry, dict):
            continue
        # key is a node_modules path; the package name is the segment after the last one.
        name = key.rsplit("node_modules/", 1)[-1]
        version = entry.get("version")
        if not name or not version:
            continue
        encoded = name.replace("@", "%40").replace("/", "%2F")
        purl = f"pkg:npm/{encoded}@{version}"
        component: dict[str, Any] = {
            "type": "library",
            "bom-ref": purl,
            "name": name,
            "version": version,
            "purl": purl,
            "properties": [
                {"name": "camdeck:ecosystem", "value": "npm"},
                {"name": "camdeck:npm-dev", "value": "true" if entry.get("dev") else "false"},
            ],
        }
        integrity = entry.get("integrity")
        if isinstance(integrity, str) and (match := NPM_INTEGRITY_RE.match(integrity)):
            algorithm = match.group("algorithm").upper().replace("SHA", "SHA-")
            try:
                digest = base64.b64decode(match.group("value"), validate=True).hex()
            except (binascii.Error, ValueError):
                digest = ""
            if digest:
                component["hashes"] = [{"alg": algorithm, "content": digest}]
        components.append(component)
    return components


def python_components(path: Path) -> list[dict[str, Any]]:
    if not path.is_file():
        raise SbomError(f"{path}: requirements file is missing")
    components: list[dict[str, Any]] = []
    current: dict[str, Any] | None = None
    pending_hashes: list[str] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if (match := REQUIREMENT_RE.match(line)) and not line.startswith("--"):
            if current is not None:
                current["hashes"] = [
                    {"alg": "SHA-256", "content": digest} for digest in pending_hashes
                ]
                if not pending_hashes:
                    del current["hashes"]
                components.append(current)
            name, version = match.group("name"), match.group("version")
            purl = f"pkg:pypi/{name}@{version}"
            current = {
                "type": "library",
                "bom-ref": purl,
                "name": name,
                "version": version,
                "purl": purl,
                "properties": [{"name": "camdeck:ecosystem", "value": "pypi"}],
            }
            pending_hashes = []
        elif current is not None and (match := HASH_RE.search(line)):
            pending_hashes.append(match.group("digest"))
    if current is not None:
        if pending_hashes:
            current["hashes"] = [{"alg": "SHA-256", "content": digest} for digest in pending_hashes]
        components.append(current)
    if not components:
        raise SbomError(f"{path}: no pinned requirements found")
    return components


def go_components(path: Path | None) -> list[dict[str, Any]]:
    if path is None:
        return []
    if not path.is_file():
        raise SbomError(f"{path}: go module inventory is missing (ci.yml go-engine job)")
    text = path.read_text(encoding="utf-8")
    decoder = json.JSONDecoder()
    index = 0
    components: list[dict[str, Any]] = []
    while index < len(text):
        while index < len(text) and text[index] in " \t\r\n":
            index += 1
        if index >= len(text):
            break
        module, index = decoder.raw_decode(text, index)
        if not isinstance(module, dict) or module.get("Main"):
            continue
        name, version = module.get("Path"), module.get("Version")
        if not name or not version:
            continue
        purl = f"pkg:golang/{name}@{version}"
        properties = [{"name": "camdeck:ecosystem", "value": "golang"}]
        if module.get("Sum"):
            properties.append({"name": "camdeck:go.sum", "value": str(module["Sum"])})
        components.append(
            {
                "type": "library",
                "bom-ref": purl,
                "name": name,
                "version": version,
                "purl": purl,
                "properties": properties,
            }
        )
    return components


def go_sum_components(path: Path | None) -> list[dict[str, Any]]:
    """Inventory the engine module graph from ``go.sum`` (offline, hash-bearing).

    ``go list -m -json all`` needs the module proxy for the pruned go.mod graph, which
    would make SBOM generation depend on the network; ``go.sum`` is committed inside the
    materialised engine tree, lists every module (path, version, h1: hash) and is exactly
    what ``go build`` verifies.  The h1: value is Go's dirhash format, not a raw file
    digest, so it is recorded as a property instead of a CycloneDX hash.
    """
    if path is None:
        return []
    if not path.is_file():
        raise SbomError(f"{path}: go.sum is missing (ci.yml go-engine job)")
    entries: dict[str, dict[str, Any]] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        parts = line.split()
        if len(parts) < 3:
            continue
        module, version, digest = parts[0], parts[1], parts[-1]
        if version.endswith("/go.mod"):
            # The go.mod-only entry carries no module content hash of its own; keep the
            # version mapping but prefer the full-module entry when it exists.
            version = version[: -len("/go.mod")]
            if not digest.startswith("h1:"):
                continue
        purl = f"pkg:golang/{module}@{version}"
        entry = entries.setdefault(
            purl,
            {
                "type": "library",
                "bom-ref": purl,
                "name": module,
                "version": version,
                "purl": purl,
                "properties": [{"name": "camdeck:ecosystem", "value": "golang"}],
            },
        )
        if digest.startswith("h1:"):
            entry["properties"] = [
                prop
                for prop in entry["properties"]
                if prop["name"] != "camdeck:go.sum"
            ] + [{"name": "camdeck:go.sum", "value": digest}]
    return list(entries.values())



def action_components(lock_path: Path) -> list[dict[str, Any]]:
    if not lock_path.is_file():
        return []
    with lock_path.open("rb") as handle:
        lock = tomllib.load(handle)
    table = lock.get("github_actions") or {}
    components: list[dict[str, Any]] = []
    for key, tag in table.items():
        slug, _, sha = str(key).partition("@")
        if "/" not in slug or len(sha) != 40:
            continue
        purl = f"pkg:github/{slug}@{sha}"
        components.append(
            {
                "type": "library",
                "bom-ref": purl,
                "name": slug,
                "version": sha,
                "purl": purl,
                "properties": [
                    {"name": "camdeck:ecosystem", "value": "github-actions"},
                    {"name": "camdeck:pin-tag", "value": str(tag)},
                ],
            }
        )
    return components


# --------------------------------------------------------------------------- rendering


def workspace_version(cargo_toml: Path) -> str:
    if not cargo_toml.is_file():
        return "0.0.0"
    with cargo_toml.open("rb") as handle:
        manifest = tomllib.load(handle)
    version = (manifest.get("workspace", {}).get("package", {}) or {}).get("version")
    return str(version) if version else "0.0.0"


def collect(
    repo_root: Path, go_modules: Path | None, go_sum: Path | None = None
) -> list[dict[str, Any]]:
    components: list[dict[str, Any]] = []
    components.extend(cargo_components(repo_root / "Cargo.lock"))
    components.extend(npm_components(repo_root / "apps" / "web" / "package-lock.json"))
    components.extend(python_components(repo_root / "requirements-ci.txt"))
    components.extend(go_components(go_modules))
    components.extend(go_sum_components(go_sum))
    components.extend(action_components(repo_root / "tools.lock.toml"))
    for component in components:
        component.setdefault("properties", [])
    components.sort(key=lambda item: (str(item["bom-ref"])))
    references = [str(component["bom-ref"]) for component in components]
    if len(references) != len(set(references)):
        duplicates = sorted({ref for ref in references if references.count(ref) > 1})
        raise SbomError("duplicate component bom-refs: " + ", ".join(duplicates))
    return components


def timestamp(epoch: int | None) -> str:
    when = dt.datetime.fromtimestamp(epoch, tz=dt.timezone.utc) if epoch is not None else dt.datetime.now(dt.timezone.utc)
    return when.replace(microsecond=0).isoformat().replace("+00:00", "Z")


def serial_number(components: list[dict[str, Any]], commit: str, generated_at: str) -> str:
    canonical = json.dumps(
        {"commit": commit, "timestamp": generated_at, "components": components},
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=True,
    )
    return f"urn:uuid:{uuid.uuid5(SERIAL_NAMESPACE, canonical)}"


def build_sbom(
    repo_root: Path,
    commit: str,
    go_modules: Path | None,
    epoch: int | None,
    go_sum: Path | None = None,
) -> dict[str, Any]:
    components = collect(repo_root, go_modules, go_sum)
    generated_at = timestamp(epoch)
    version = workspace_version(repo_root / "Cargo.toml")
    root_component = {
        "type": "application",
        "bom-ref": ROOT_BOM_REF,
        "name": "camdeck-fork",
        "version": version,
        "properties": [
            {"name": "camdeck:commit", "value": commit},
            {"name": "camdeck:sbom-generator", "value": GENERATOR_NAME},
        ],
    }
    ecosystems: dict[str, int] = {}
    for component in components:
        for prop in component["properties"]:
            if prop["name"] == "camdeck:ecosystem":
                ecosystems[prop["value"]] = ecosystems.get(prop["value"], 0) + 1
    return {
        "bomFormat": "CycloneDX",
        "specVersion": SPEC_VERSION,
        "serialNumber": serial_number(components, commit, generated_at),
        "version": 1,
        "metadata": {
            "timestamp": generated_at,
            "tools": [
                {
                    "vendor": "CamDeck Fork",
                    "name": GENERATOR_NAME,
                    "version": GENERATOR_VERSION,
                }
            ],
            "component": root_component,
            "properties": [
                {"name": "camdeck:commit", "value": commit},
                {"name": "camdeck:ecosystems", "value": json.dumps(ecosystems, sort_keys=True)},
                {"name": "camdeck:unsigned", "value": "true"},
            ],
        },
        "components": components,
        "dependencies": [
            {"ref": ROOT_BOM_REF, "dependsOn": [str(component["bom-ref"]) for component in components]}
        ],
    }


def validate(sbom: Any) -> None:
    if not isinstance(sbom, dict):
        raise SbomError("SBOM root is not an object")
    if sbom.get("bomFormat") != "CycloneDX":
        raise SbomError("bomFormat is not CycloneDX")
    if sbom.get("specVersion") != SPEC_VERSION:
        raise SbomError(f"specVersion is not {SPEC_VERSION}")
    serial = sbom.get("serialNumber", "")
    if not (isinstance(serial, str) and serial.startswith("urn:uuid:")):
        raise SbomError("serialNumber is not a urn:uuid")
    try:
        uuid.UUID(serial.removeprefix("urn:uuid:"))
    except ValueError as exc:
        raise SbomError(f"serialNumber is not a valid UUID: {exc}") from exc
    metadata = sbom.get("metadata")
    if not isinstance(metadata, dict):
        raise SbomError("metadata is missing")
    try:
        dt.datetime.fromisoformat(str(metadata.get("timestamp", "")).replace("Z", "+00:00"))
    except ValueError as exc:
        raise SbomError(f"metadata.timestamp is not ISO-8601: {exc}") from exc
    components = sbom.get("components")
    if not isinstance(components, list) or not components:
        raise SbomError("components is missing or empty")
    references: list[str] = []
    for component in components:
        if not isinstance(component, dict):
            raise SbomError("component is not an object")
        for field in ("type", "name", "bom-ref"):
            if not component.get(field):
                raise SbomError(f"component missing {field}: {component!r}")
        references.append(str(component["bom-ref"]))
        purl = str(component.get("purl", ""))
        if not purl.startswith("pkg:"):
            raise SbomError(f"component purl is missing/invalid: {purl!r}")
        for hash_entry in component.get("hashes", []) or []:
            if hash_entry.get("alg") != "SHA-256":
                continue
            content = str(hash_entry.get("content", ""))
            if not re.fullmatch(r"[0-9a-f]{64}", content):
                raise SbomError(f"invalid SHA-256 hash {content!r} for {component['bom-ref']}")
    if len(references) != len(set(references)):
        raise SbomError("duplicate bom-refs in components")
    if references != sorted(references):
        raise SbomError("components are not sorted by bom-ref (output would not be deterministic)")
    dependencies = sbom.get("dependencies")
    if not isinstance(dependencies, list) or not dependencies:
        raise SbomError("dependencies is missing")
    root_refs = {str(entry.get("ref")) for entry in dependencies if isinstance(entry, dict)}
    if ROOT_BOM_REF not in root_refs:
        raise SbomError("dependencies does not describe the root component")


# --------------------------------------------------------------------------- CLI


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--output", type=Path, help="write the CycloneDX JSON here")
    parser.add_argument("--verify", type=Path, help="validate an existing SBOM instead")
    parser.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    parser.add_argument("--commit", default="", help="commit SHA the SBOM describes")
    parser.add_argument("--go-modules", type=Path, default=None, help="`go list -m -json all` output")
    parser.add_argument(
        "--go-sum",
        type=Path,
        default=None,
        help="engine go.sum (offline module-graph inventory; what ci.yml uses)",
    )
    parser.add_argument(
        "--source-date-epoch",
        type=int,
        default=None,
        help="reproducible timestamp source (e.g. `git log -1 --format=%%ct`)",
    )
    args = parser.parse_args(argv)

    if args.verify:
        try:
            sbom = json.loads(args.verify.read_text(encoding="utf-8"))
            validate(sbom)
        except (OSError, json.JSONDecodeError, SbomError) as exc:
            print(f"FAIL {exc}", file=sys.stderr)
            return 1
        components = sbom.get("components") or []
        print(
            f"OK   {args.verify}: CycloneDX {sbom.get('specVersion')} "
            f"{sbom.get('serialNumber')} with {len(components)} component(s)"
        )
        return 0

    if not args.output:
        print("FAIL one of --output/--verify is required", file=sys.stderr)
        return 2
    try:
        sbom = build_sbom(
            args.repo_root,
            args.commit,
            args.go_modules,
            args.source_date_epoch,
            args.go_sum,
        )
        validate(sbom)
    except (OSError, SbomError) as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        return 1
    payload = json.dumps(sbom, indent=2, sort_keys=True) + "\n"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(payload, encoding="utf-8")
    print(
        f"wrote {args.output} ({len(sbom['components'])} components, "
        f"sha256 {sha256_hex(payload.encode())}, serial {sbom['serialNumber']})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
