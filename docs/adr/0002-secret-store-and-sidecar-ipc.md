# ADR-0002 — Secret store and sidecar IPC security

- Status: accepted (Windows implementation verified; macOS and the Go reader BLOCKED)
- Date: 2026-12-07
- Tasks: C05 (consumed by C06, C08, C10, C14)
- Evidence: `.agent-local/evidence/C05/`, design in `docs/security/credentials.md`

## Context

The fork must store Xiaomi account credentials and hand a per-run session key plus an
engine configuration to a separately spawned go2rtc engine child, then authenticate the
loopback control/media API that the UI talks to. The task pack freezes these rules:

- credentials live only in the OS secret store, failure is closed, one namespace per
  account, no plaintext fallback;
- account tokens never appear in logs, argv, environment, long-lived files or crash
  reports;
- the Rust→Go hand-off is a controlled anonymous pipe / inherited handle, verified for
  cleanup;
- the engine binds loopback by default, has no `exec`/shell surface and no generic RTSP
  or arbitrary-URL input;
- the control interface uses a random session key with strict Host/Origin checks; media
  signalling uses short-lived, minimally scoped capabilities rather than the session key;
- same-user malicious processes remain a residual risk, and that must be stated, not
  hidden.

The supervisor chooses the engine's loopback port before the child binds it (the child
needs the port in its YAML). That race is the reason for the unusually defensive
authentication decision below.

## Decisions

### 1. One narrow `SecretStore` trait, fail closed, no fallback path parameter

`SecretStore` (`crates/security/src/store/mod.rs`) has `store/load/delete/is_available/
backend_name` and is `dyn`-safe. Backend selection is by platform only. There is
deliberately no API surface through which a degraded backend could receive a path to
persist plaintext: the only path-shaped input is a diagnostic directory that the
unsupported backend records and never creates. If the vault is unavailable, operations
return `Unavailable`/`Unsupported` and the caller must surface the failure.

*Rejected:* a "development file store" behind a feature flag (too easy to enable
accidentally, impossible to prove absent in release); a config-file encrypted with a
DPAPI blob (still a plaintext-capable code path and a wider attack surface than the OS
vault); environment-variable storage (leaks into child processes and crash reports).

### 2. Windows Credential Manager generic credentials, chunked above 2560 B

Credentials are `CRED_TYPE_GENERIC` items under
`CamDeckFork/secret/v1/<sha256-prefix-of-account>/…`. Because one blob is limited to
`CRED_MAX_CREDENTIAL_BLOB_SIZE` (2560 B), secrets are chunked with a 64-byte metadata
record written last as the commit point, a random generation id in chunk names, a
SHA-256 integrity digest, and post-commit purge of stale generations. Load validates all
bounds and the digest before returning anything; corrupt entries are `Corrupt`, never a
partial value. Account ids are hashed into the target names so the vault does not reveal
which account a secret belongs to. The vault is a single non-transactional per-user
resource, so multi-call operations are serialized with a process-wide lock, `delete`
verifies cleanup (deterministic chunk names from the metadata, then bounded-retry
enumeration) and `purge_all()` exists as the maintenance/reset primitive; the real-vault
tests run serially for the same reason.

*Rejected:* storing the secret as the credential's `UserName`/`Comment` (no binary
blob, leaks into UI tools); DPAPI-encrypting a file in the profile (protection boundary
is the same user, so it adds no security over the vault but adds code); splitting into
"one credential per account" only (fails the 2560 B limit for the Xiaomi session blob).

### 3. Deliver the session key and engine config over an inherited anonymous pipe

The supervisor creates an anonymous stdin pipe, writes one line
`CAMDECK-PIPE/1 <key-b64url> <len> <sha256>\n`, then the YAML body, then closes the pipe
(EOF). The key is never in argv (the argv is exactly `[absolute_binary_path]`), the
environment, a temp file or a log. The YAML is rendered in memory and validated
loopback-only before sending; no engine config file is written.

*Rejected:* `-config <path>` temp file (plaintext config/token on disk, needs cleanup and
an ACL story); environment variables (inherited by grandchildren, visible in process
tools and crash reports); argv (visible in process listings/telemetry, trivially logged);
a named pipe with a world-openable name (ACL/DACL complexity, convertible to a
network-reachable attack surface); a global-mutex + memory-mapped text file (the
literal "global mutex text files" anti-pattern in the task pack); a Windows message-only
window/COM channel (much more code, same trust boundary).

### 4. Control API: HMAC-signed requests and a server proof — never a bearer key

Every session-authenticated request carries `X-CamDeck-Timestamp`, `X-CamDeck-Nonce` and
`X-CamDeck-Signature` = HMAC-SHA-256 over method, path, timestamp, nonce and host, keyed
with the session key. Every response must carry `X-CamDeck-Server-Proof` = HMAC over the
status and the request nonce. The client refuses to trust a response without a valid
proof.

Why: the supervisor picks the engine port before the child binds it. A bearer header
would hand the session key to whichever same-user process wins that race, and a bare
`200 OK` health check would let that process masquerade as the engine. With signed
requests the key never leaves memory; with the server proof the impersonator is
detected, the start attempt fails closed and the supervisor retries on a new port. The
test `lifecycle::fake_engine_without_server_proof_is_rejected` demonstrates both failure
modes (`ServerProofMissing`, `ServerProofInvalid`).

*Rejected:* `Authorization: Bearer <session-key>` plus TLS on loopback (self-signed cert
distribution, pinning and rotation are more moving parts for the same net effect; there
is no confidentiality requirement left once the key is not sent); a shared file with the
key (forbidden); trusting `200 OK` because "only our child can bind that port" (false:
the port is chosen before the child binds); `SO_PEERCRED`-style checks (no equivalent
that distinguishes our child from a same-user impostor on Windows loopback).

Accepted residual: a same-user process that wins the race can still observe nonces and
signatures (not the key) and can deny service; replay is limited to the ±30 s window and
the exact signed path. See `docs/security/credentials.md` §8 R4/R5.

### 5. Windows Job Object containment with a suspended hand-off

One Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` per engine instance, handle not
inheritable. The child is spawned `CREATE_SUSPENDED`, assigned to the job while it cannot
execute, then its primary thread is resumed. This removes the "child spawns a grandchild
before we assign it" escape window. `TerminateJobObject` is called on crash, restart, stop
and drop; closing the last job handle is the kernel-level second kill switch (kills even
on panic). If the job cannot be created or assigned, the engine is not started.

*Rejected:* `taskkill /T <pid>` (shell-equivalent surface, race-prone, requires spawning
a helper process, cannot be relied on during `Drop`); tracking PIDs manually and killing
them one by one (grandchildren escape, PID reuse); `tokio::process::Command::kill` alone
(kills only the direct child — the reason for the whole decision); Unix process groups
(the correct analogue, but macOS verification is BLOCKED, see `docs/security/
credentials.md` §9).

### 6. Per-stream capability tokens instead of the session key in the UI

The UI/player receives `c1.<claims>.<mac>` tokens: HMAC-SHA-256 over
`{version, stream id, expiry, allowed ops, nonce}` keyed with the session key, TTL ≤ 300 s
(default 60 s), verified by the engine (or the mock) with constant-time MAC and stream
comparison. A token is bound to one stream and an explicit op mask and cannot call the
control API. Logout/rotation of the session key invalidates all outstanding tokens at
once, which is why no revocation list is needed.

*Rejected:* handing the session key to the WebView (one XSS or devtools session would
own the whole engine); long-lived per-device tokens (unbounded blast radius, needs
storage and revocation); JWT with a shared/asymmetric key (HMAC with the already-shared
session key is smaller and does not add a key-distribution problem).

### 7. Restart policy, health checks and log handling

Bounded exponential backoff (`max_restarts`, `base_delay`, capped `max_delay`) with no
busy loop; early child exit during startup is surfaced immediately. Health checks retry
with fresh connections until the startup deadline to absorb the port/startup race, but a
non-200 answer or a missing/invalid server proof fails immediately. Child stdout/stderr
are discarded (`Stdio::null()`) so engine output cannot leak into application logs; a
redacted structured log pipe is deferred to C08/C10.

## Consequences

- `camdeck-engine` depends on `camdeck-security` for the session key, HMAC helpers, pipe
  protocol and capability tokens; `crates/core` is untouched.
- C10 must implement the Go side of `CAMDECK-PIPE/1` and the signed control API, or the
  real engine cannot be supervised. Until then `camdeck-mock-sidecar` is the contract and
  the lifecycle tests are the evidence.
- macOS has no verified backend or process-tree cleanup; both are BLOCKED and must be
  implemented and tested on a Mac before macOS support is claimed.
- The packaging task (C11) must exclude `camdeck-mock-sidecar` from release artifacts;
  it is built by the workspace but is a test double, never shipped.
- Any future mutation endpoints on the control API must extend the signed-request scheme
  (and consider replay protection stronger than the ±30 s window).
