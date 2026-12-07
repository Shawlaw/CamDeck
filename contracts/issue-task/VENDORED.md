# Vendored protocol: `issue-task/v1` (frozen 1.0.0)

This directory contains a byte-identical copy of the frozen public contract published by
the authority repository `Shawlaw/UpstreamSync`. CamDeck Fork only **vendors** this
contract; it never edits it. Changes go upstream first (UpstreamSync PR + independent
review), then consumers re-vendor a new pinned release.

## Authority pin

| Item | Value |
|---|---|
| Authority repository | `Shawlaw/UpstreamSync` (public, MIT, default branch `main`) |
| Authority path | `contracts/issue-task/v1` |
| **Pinned commit SHA** | `f9a36ced026acfc596de4193cd2715e1fb7c3f85` |
| Commit subject | `feat(github): pinned REST transport and typed paginated client (U02) (#4)` |
| Commit date (UTC) | `2026-12-07T06:29:48Z` |
| Git tree SHA of `contracts/issue-task/v1` at that commit | `ad6252f515da0b1a1d8d717a0d251de217485010` |
| Contract version | `1.0.0` |
| `SHA256SUMS` file SHA-256 | `bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240` |
| Vendoring date (UTC) | `2026-12-07` |
| Vendored by | C12 (`task/c12-upstreamsync`) |

The authority repository has **no tags and no releases yet** (verified: `git tag -l`
empty at the pinned commit; `gh release list -R Shawlaw/UpstreamSync` empty). A full
commit SHA is therefore the execution dependency, not a tag.

## Rule: never use `latest` / `main` as an execution dependency

`latest`, `main`, branch names and floating refs are **not** execution dependencies.
Pin the full 40-character commit SHA (as above) and the `SHA256SUMS` digest. When the
authority publishes a tag/release, the tag must be resolved once to its full commit SHA
and that SHA must be reviewed and recorded here before anything runs.

## Files (13 = 12 hash-pinned files + `SHA256SUMS`)

The hashes below are the SHA-256 of the vendored bytes and match `SHA256SUMS` in
`v1/SHA256SUMS`, which in turn matches the authority tree at the pinned commit.

| SHA-256 | File |
|---|---|
| `62baddef4535b64a57c0be926125e346a0b567ad2b4105e088543468b185fb75` | `INTEGRATION.md` |
| `0f6a0f816dd2713c62c51234141f5817fcb6c216fc60b553ab36f310868e61ea` | `PROTOCOL.md` |
| `e4149d0a09200c690154586ee78b58d3c806a829a84941b30f4ee04c4e055ecc` | `REFERENCES.md` |
| `3ac7aa90a6f021f3a1cb1c0e573029b12be456c9d11e60985d8083443e601e59` | `state.schema.json` |
| `eba55e36140f98013735642577cf50a7d9cb7dbb9c8f1e32a8a6aefbd3b50e5e` | `task.schema.json` |
| `4e343679d11b36fc64c37cca19c604fc0d3dca7a69738643a296cc5a7da632d4` | `verdict.schema.json` |
| `eacd06372a324db75f0389f323dc3d60f61329f979c99abbabc551a47c630f31` | `verify_contract.py` |
| `5a016c8b173001e3a452f20afdcc43bc012710157114bb47de8f399943350b5f` | `fixtures/state.valid.json` |
| `760ff321af994ef9c10391eb4c2ba1dcd39f07dcdb4dc192af9f8d1c6907e3ce` | `fixtures/task.invalid.json` |
| `832729f709068c3ee52d2fe3df783803dee477ae30153c8c5f01bcbcf0a21fcd` | `fixtures/task.valid.json` |
| `3b14b5baab8fbabea5fe817242a9b51f3f4bfe002ac2d3985cd3c5812d24959d` | `fixtures/verdict.invalid.json` |
| `938caf2ee545fcbb808c762d4b6742f99ff228d4014de5d22bd58b45062c2ea5` | `fixtures/verdict.valid.json` |

`v1/SHA256SUMS` itself: `bdaff671c15819434da84adce211ec20ffad945ab4de9ec4d433c95e3ec61240`.

`v1/` must contain **exactly** these 13 files. In particular it must never contain a
`__pycache__/` directory: the authority verifier rejects any file absent from
`SHA256SUMS`, which is how a hand edit (or a stray byte-compiled file) is caught.

## Verification

Four independent checks must pass; all are reproducible offline from this checkout
(paths are relative to the CamDeck workspace root, where `.agent-local/` lives; the
`--authority` copy is optional but is what C12 used for byte-identity):

```console
# 1. Vendored manifest: every hash, no missing/unexpected file, optional byte-identity
#    against the task-pack copy (default path) and/or the authority clone.
python contracts/issue-task/verify_vendored.py \
  --taskpack .agent-local/taskpack/contracts/issue-task/v1 \
  --authority .agent-local/build/C12/authority-UpstreamSync/contracts/issue-task/v1

# 2. Authority CLI v0.1.0 installed from the pinned commit (isolated venv):
#    .agent-local/venv-upstreamsync/Scripts/upstream-sync.exe
upstream-sync contract verify --path contracts/issue-task/v1

# 3. Standalone verifier shipped by the authority (stdlib + jsonschema):
python contracts/issue-task/v1/verify_contract.py

# 4. C13 consumer: the committed authority lock (tools/cross-repo/authority-lock.json) is
#    verified offline against the vendored bytes, the pin table below, tools.lock.toml and
#    verify_vendored.py; it also re-runs the authority CLI when one is installed.
python tools/cross-repo/contract_consumer.py \
  --authority .agent-local/build/C12/authority-UpstreamSync
python tools/cross-repo/integration_policy.py     # 7 offline cross-repo policy checks
```

Check 4 is the C13 wiring and the one CI runs on every change
(`tools/cross-repo/`, [`docs/integration/cross-repo.md`](../../docs/integration/cross-repo.md)).
It is **independent** of `verify_vendored.py`: both recompute the hashes, so a defect in one
cannot hide in the other.

### Re-vendoring (a reviewed change, never an edit in place)

The v1 tree is strict (`additionalProperties: false`), so any byte change needs a negotiated
re-vendor. One reviewed PR updates all of: the vendored bytes, `v1/SHA256SUMS`,
`contracts/issue-task/VENDORED.md`, `verify_vendored.py`'s constants,
`tools.lock.toml` `[protocols]`, `tools/cross-repo/authority-lock.json`, and the pins in
`tools/upstream-sync/tests/test_contract.py`. `python tools/cross-repo/integration_policy.py`
fails while any of them disagree, and its negative tests prove a partial bump (new commit or
new version or new digest without new bytes) is rejected.

`.gitattributes` marks `contracts/issue-task/v1/**` as `-text`, so a Windows checkout
(`core.autocrlf=true`) cannot convert line endings and break the hash pin.

The C12 evidence bundle records the exact commands, outputs and exit codes under
`.agent-local/evidence/C12/` (gitignored).

## Authority equality evidence (recorded 2026-12-07)

At the pinned commit, all 13 files are byte-identical across three copies: the authority
clone (`gitsha f9a36ce`, tree `ad6252f5`), the task pack, and this vendored directory.
A per-file hash comparison is in the C12 evidence file
`01_authority_contract_compare.json`; any difference would have been reported as a
finding instead of choosing one copy. No difference was found.

## License

The authority repository is MIT licensed (verified via the GitHub API at the pinned
commit). `INTEGRATION.md`, `PROTOCOL.md` and `REFERENCES.md` are part of that repository.
The vendored copies are redistributed under the same MIT terms; the authority LICENSE
text lives in the upstream repository and is not duplicated here.
