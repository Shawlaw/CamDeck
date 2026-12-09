# Credentials, IPC and engine supervision — security design (C05)

- Status: **implemented and evidenced on Windows x64; macOS runtime and the Go-side
  pipe reader remain BLOCKED** (see §9).
- Task: C05 (SecretStore + sidecar supervisor + session authentication + pipe
  injection), branch `task/c05-security`, base `48d101a`.
- Owned crates: `crates/security`, `crates/engine`. Nothing else was modified.
- Host: Windows 11 (`Windows-11-10.0.28000-SP0`), Rust `1.95.0` MSVC,
  `x86_64-pc-windows-msvc`.
- Evidence: `.agent-local/evidence/C05/` (gitignored). Every claim in this document
  maps to a file in §11 and to a test command in §10.

Related: `docs/adr/0002-secret-store-and-sidecar-ipc.md` (decision record),
`docs/adr/0001-fork-bootstrap.md` (workspace layout), task-pack `SECURITY.md`.

---

## 1. What this boundary protects

| Asset | Where it lives | Must never appear in |
|---|---|---|
| Xiaomi account credentials (`passToken`, `serviceToken`, `ssecurity`, session blob) | OS secret store only, per account | logs, argv, environment, temp files, crash reports, issues/PRs, CI |
| Engine session key (32 random bytes, per app run) | app memory + engine child memory, delivered over an inherited pipe | argv, environment, any file, any log, the loopback socket |
| Per-stream capability tokens (≤ 60 s, per stream, per op set) | app memory + UI/player memory | logs, long-term storage |
| Engine config YAML (contains only a loopback port) | memory only, handed over on the same pipe | disk |

The threat model is *offline and adjacent disclosure*: another OS user, a copied
profile, a backup, a crash dump of our own process, telemetry, CI logs, support
bundles. A malicious process **running as the same user** is explicitly *out of scope*
for prevention (it can call the same OS APIs and read the same process memory); it is
part of the residual risk register in §8 and is why the control API never transmits
the session key (§6.2).

## 2. Hard invariants and where they are enforced

| # | Invariant | Enforcement |
|---|---|---|
| S1 | Credentials only in the OS secret store; **no plaintext fallback** | `store::open_default_store` returns a platform backend or `UnsupportedSecretStore`; that type has no write path at all and every operation returns `Unsupported`. Test: `store::tests::unsupported_backend_is_never_available_and_never_writes` (asserts the recorded fallback directory stays absent and empty). |
| S2 | Secret types are zeroized, redacted and size-limited | `secret::SecretBytes`/`SessionKey` wrap `Zeroizing`, implement `Zeroize`+`ZeroizeOnDrop`, have no `Clone`/`Display`/`Serialize`, redacted `Debug`, explicit `expose_secret()`, `MAX_SECRET_BYTES = 32 KiB`. Zeroization proof: `tests/zeroize.rs` observes the heap buffer **inside `dealloc`** (after drop, before free) and requires all zeros. |
| S3 | Constant-time comparisons for credentials | `SecretBytes`/`SessionKey` `PartialEq`, `secret::ct_eq_str`, `mac::verify` use `subtle`. |
| S4 | Account namespaces are isolated and do not reveal the account id | Target names use `AccountId::namespace_tag()` = 128 bits of SHA-256 over a domain-separated id; `AccountId: Debug` prints only the tag. Test: `store::tests::namespace_tag_does_not_leak_the_account_id`, `store::windows::tests::target_names_do_not_contain_account_id`, `store::windows::tests::windows_credential_manager_isolates_accounts`. |
| S5 | Secrets > 2560 B survive the Windows blob limit by chunking, atomically | §4. Tests: `windows_credential_manager_chunks_payload_above_blob_limit` (7000 B → 3 chunks, exact roundtrip), `windows_credential_manager_replace_purges_stale_generation`, `windows_credential_manager_delete_clears_orphan_chunks`, `meta_record_roundtrip_and_tamper_rejection`, `chunk_planning_is_exact`. |
| S6 | The session key and engine config reach the child only through an inherited anonymous pipe | §6.1. `pipe::encode_handshake`/`read_handshake` + `supervisor::spawn_once` (stdin pipe, then EOF). The mock sidecar records digests only. Test: `lifecycle::no_secret_in_argv_env_or_workdir` scans argv dump, environment dump and **every file** under the temp root for the key in raw/hex/base64 form. |
| S7 | The control API is loopback-only and authenticated without putting the key on the wire | §6.2. `LoopbackEndpoint` only admits `127.0.0.1`/`::1` literals (no DNS), requests are HMAC-signed, responses carry a server proof. Tests: `client::tests::endpoint_accepts_loopback_literals_only`, `client::tests::server_proof_verification_requires_the_key`, `lifecycle::unauthorized_control_requests_are_rejected`, `lifecycle::fake_engine_without_server_proof_is_rejected`. |
| S8 | The engine process tree is killed on crash, restart, stop, drop and panic | Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `CREATE_SUSPENDED` hand-off so the child cannot run before it is inside the job (§7). Tests: `lifecycle::drop_kills_child_tree` (child **and grandchild** PIDs dead), `lifecycle::crash_is_detected_and_restarted_without_orphans`, `lifecycle::start_health_authenticated_request_stop`. |
| S9 | Restarts are bounded with backoff, no busy loop, errors surfaced | `RestartPolicy` + `run_supervisor` (`delay_for` doubling, capped, `max_restarts`), crash-during-start is surfaced immediately via `try_wait`. Tests: `supervisor::tests::restart_backoff_is_bounded_and_monotonic`, `lifecycle::failed_starts_are_bounded_and_surface_the_error` (exactly 1 start + 2 restarts, then `Failed`). |
| S10 | Per-stream capabilities are short-lived and minimally scoped | §6.3. Tests: `token::tests::expiry_is_enforced_including_the_boundary`, `scope_violations_are_rejected`, `tampering_is_rejected`, `lifecycle::capability_tokens_are_scoped_and_expire`. |
| S11 | The engine binary is executed from an absolute path; no shell, no `PATH`, no argv | `SupervisorConfig::new` rejects relative paths and `..`; `Command::new(binary)` only, argv = `[binary_path]`; the test asserts the child sees exactly one argv entry. Tests: `supervisor::tests::config_rejects_relative_paths_and_accepts_absolute_ones`, `lifecycle::invalid_configuration_is_rejected_before_spawn`, `lifecycle::start_health_authenticated_request_stop`. |
| S12 | The generated engine config never opens a non-loopback surface | `EngineConfig::render_validated_yaml` + `validate_yaml` reject wildcard binds, non-loopback listeners and STUN/TURN keys. Tests: `config::tests::*`, `lifecycle::non_loopback_is_rejected`. |

## 3. Secret material types (`crates/security/src/secret.rs`)

- `SecretBytes`: heap buffer, `Zeroizing<Vec<u8>>`, no `Clone`, no `Display`, redacted
  `Debug`, `len`, `expose_secret`, `expose_secret_utf8`, `wipe`, constant-time `eq`.
- `SessionKey`: 32 bytes, `Zeroizing<[u8; 32]>`, `generate()` from the OS CSPRNG,
  canonical base64url-only parsing (a second encoding of the same bytes is rejected so a
  comparison cannot be bypassed by encoding tricks), `to_base64()` returns a
  `SecretBytes`, `fingerprint()` is a one-way SHA-256 prefix for log correlation only.
- `random_bytes(n)` for protocol nonces, bounded by `MAX_SECRET_BYTES`.
- `Password`-like values are **not** modelled as `String` anywhere in the boundary.

## 4. Windows Credential Manager backend (`crates/security/src/store/windows.rs`)

`CRED_TYPE_GENERIC` items under `CamDeckFork/secret/v1/<tag>/…`, persisted for the
current user. `CRED_MAX_CREDENTIAL_BLOB_SIZE` is 2560 B, so larger secrets are chunked:

```text
CamDeckFork/secret/v1/<tag>/m           64-byte metadata, written LAST (commit point)
CamDeckFork/secret/v1/<tag>/g<gen>/0    chunk 0, <= 2560 B
CamDeckFork/secret/v1/<tag>/g<gen>/1    chunk 1, <= 2560 B
…                                       at most 13 chunks (32 KiB / 2560 B)
```

Metadata record: magic `CDKMETA1` (8), random generation id (8), total length (u64 LE),
chunk length (2560, u32 LE), chunk count (u32 LE), SHA-256 of the payload (32).

- **Atomic replace**: chunks of a new random generation are written first; only then is
  `m` overwritten. A reader follows `m`, so it sees either the complete old value or the
  complete new value. Old-generation chunks are purged best-effort after the commit and
  again by the next `store`/`delete` (a crashed store can leave unreferenced chunks;
  `windows_credential_manager_delete_clears_orphan_chunks` proves they are reclaimed and
  never readable).
- **Failure before commit**: the already written chunks of the new generation are
  deleted and the old `m` is untouched, so the previous value stays readable.
- **Load**: validates magic, bounds (`chunk_count`, `total_len ≤ 32 KiB`,
  `chunk_len == 2560`), exact chunk lengths and the SHA-256 digest. Any mismatch is
  `SecretError::Corrupt`; a partial or spliced secret is never returned.
- **Delete**: removes `m` first (the value becomes unreadable immediately), then
  enumerates and deletes the remaining namespace. `NotFound` when nothing existed.
- `is_available()` probes by reading a non-existent target (`ERROR_NOT_FOUND` = working).

### Concurrency, cleanup and maintenance

The Windows vault is a single, non-transactional per-user resource. Two consequences are
handled explicitly:

- The backend serializes every multi-call operation (`store`/`load`/`delete`/probe) with
  a process-wide lock (`VAULT_LOCK`), and `delete` removes the chunks it can name
  deterministically from the metadata record before it enumerates leftovers with a
  bounded retry. Without this, concurrent vault activity made `CredEnumerateW` report a
  transient `ERROR_NOT_FOUND` and a cleanup step could silently see nothing.
- The real-vault integration tests are serialized (`CREDENTIAL_TEST_LOCK`). In a
  development iteration before both locks existed, parallel test threads left test
  credential records in the vault; they were removed with `cmdkey /delete:<target>` for
  the exact `CamDeckFork` targets and the final state is empty
  (`06_credential_manager_cleanup.txt`). This is documented rather than hidden because it
  is exactly the kind of residue a security review must be able to see.
- `WindowsCredentialStore::purge_all()` is the maintenance/reset primitive (logout-all,
  vault repair, CI cleanup). It only ever deletes target names under
  `CamDeckFork/secret/v1/`, never another application's credentials, and it cannot read
  secret values. Its destructive test is `#[ignore]`d by default
  (`windows_credential_manager_purge_all_removes_every_namespace`); run it explicitly
  with `cargo test -p camdeck-security -- --ignored`.

Integration tests run against the **real** Windows Credential Manager with random
throw-away account ids (`camdeck-fork-c05-test-<random>`); every test uses an RAII guard
that deletes the metadata record first and then all leftover chunks, so a failing
assertion cannot leave a credential behind. After the suite, `cmdkey /list` filtered to
`CamDeckFork` is empty (evidence `06_credential_manager_cleanup.txt`).

### macOS Keychain — written, **not verified**

`store/macos.rs` implements the same `SecretStore` contract with
`security-framework` generic-password items (`service = "CamDeckFork/secret/v1"`,
`account = <tag>`). The C05 host has no macOS SDK, no `aarch64-apple-darwin` standard
library and no `rustup` to add one, so this module has **never been compiled, linked or
run**. It is excluded on Windows by `cfg(target_os = "macos")` and is marked BLOCKED in
§9. No claim of macOS credential support is made.

### Any other platform

`UnsupportedSecretStore`: `is_available() == false`, every operation `Unsupported`. The
optional "diagnostic directory" is never created and never written; the dedicated test
asserts both.

## 5. Secret store trait

`SecretStore` (`store/mod.rs`) is `Send + Sync + Debug`, `async_trait`-based and
`dyn`-safe (`Arc<dyn SecretStore>`), with `backend_name`, `is_available`, and async
`store`/`load`/`delete`. `SecretError` variants contain only backend names, OS error
codes and conditions — never secret material — so errors are safe to log, surface in the
UI and put into crash reports. `MemorySecretStore` exists only behind
`cfg(any(test, feature = "test-support"))`; release builds without the feature cannot
name it, and enabling `test-support` in a shipped build would be a review failure.

## 6. Injection and authentication protocols

### 6.1 Supervisor → engine handshake (inherited anonymous pipe, stdin)

```text
CAMDECK-PIPE/1 <session-key-b64url> <config-len-decimal> <config-sha256-hex>\n
<config-len bytes of UTF-8 engine YAML>
EOF                        (the supervisor closes stdin; the reader must see EOF)
```

- Anonymous pipe only (`Stdio::piped()`), never argv, environment, a temp file or a log.
- The child reads one bounded line, decodes the key (canonical base64url, exactly 32
  bytes), reads exactly `config-len` bytes, verifies SHA-256 and requires EOF.
- The config is validated loopback-only by the supervisor *before* it is sent, and again
  structurally by the mock receiver.
- The session key stays in child memory and is used only for HMACs (§6.2) and capability
  tokens (§6.3). It is never transmitted over the loopback socket.
- Reference implementations: `pipe::write_handshake`/`read_handshake` (Rust) and
  `camdeck-mock-sidecar` (executable contract). The Go reader is C10's deliverable; until
  then the mock proves the mechanism end-to-end.

### 6.2 Control API: signed requests + server proof (no key on the wire)

Session-authenticated `GET` requests carry:

```text
X-CamDeck-Timestamp: <unix seconds>          (accepted within ±30 s)
X-CamDeck-Nonce:     <16 hex chars>          (8 random bytes per request)
X-CamDeck-Signature: hex(HMAC-SHA-256(key, CONTROL_REQUEST_DOMAIN
                                     | "GET" | path | timestamp | nonce | host))
```

and every session-authenticated response must carry:

```text
X-CamDeck-Server-Proof: hex(HMAC-SHA-256(key, CONTROL_RESPONSE_DOMAIN
                                          | status | nonce))
```

The client verifies the server proof before trusting any body
(`HttpClientError::ServerProofMissing` / `ServerProofInvalid`). This closes the
port-selection race (§8, R4): a process that wins the loopback port never learns the
session key (it is not transmitted) and cannot answer as the engine (it cannot forge the
proof). Strict `Host` and `Origin` checks are part of the same contract; the mock
implements them and `lifecycle::unauthorized_control_requests_are_rejected` exercises
them.

Replay of a captured signed request is possible only inside the 30 s window and only for
the identical path (the signature covers method, path, timestamp, nonce, host); the
impact is a replayed read of the same control endpoint, not key disclosure. Documented in
§8 (R5).

### 6.3 Per-stream capability tokens

`c1.<claims-b64url>.<mac-b64url>` where claims = `{"v":1,"s":<stream>,"e":<expiry>,
"o":<op mask>,"n":<nonce>}` and the MAC is HMAC-SHA-256 over the claims with the session
key. `verify` checks length/structure/version, MAC (constant time), claim validity,
expiry (`now >= exp` → expired), stream match (constant time) and required operation.
TTL is capped at 300 s, default 60 s; issuing a longer TTL fails. The token is a bearer
credential for exactly one stream and one operation set — it cannot drive the control
API (a capability token on `/control/*` is rejected: `lifecycle::unauthorized_control_requests_are_rejected`).

### 6.4 Control client hardening

`crates/engine/src/client.rs` is a minimal HTTP/1.1 client written by hand:
loopback literal only (no DNS, no `localhost`), fixed header set, no proxy environment
variables, no redirect following (`3xx` → error), no chunked responses, bounded head
(16 KiB) and body (256 KiB), strict per-request deadline and a separate connect deadline.
Error values carry only `io::ErrorKind`, status codes or a proof condition.

## 7. Engine supervision and process-tree cleanup

`crates/engine/src/supervisor.rs`:

1. Bind `127.0.0.1:0`, take the port, close the listener (race → §8 R4, mitigated by
   signed requests and retrying health checks).
2. Render + validate the in-memory YAML (loopback only, no ICE servers).
3. Create a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (non-inheritable handle).
4. Spawn the absolute binary with `CREATE_SUSPENDED | CREATE_NO_WINDOW`, stdin = pipe,
   stdout/stderr = **pipes read by a bounded, redacted sink** (C17): each line is
   control-stripped, URL and `key=value` /credential pairs are redacted, bounded
   to 512 chars, forwarded at most 2000 lines per child, then persisted to the rotated
   `player-diagnostics.log` (see `docs/operations/player-diagnostics.md`). The default sink
   in the library discards everything, so the crate itself never writes a file.
5. Assign the **suspended** child to the job, then resume its single primary thread
   (`THREAD_SUSPEND_RESUME`): no child code can run before it is inside the job, so no
   grandchild can escape.
6. Write the handshake, close stdin, then health-check with retries until the startup
   deadline (fresh connection each attempt; if the child exits early, surface it at once).
7. Watchdog: on child exit → `TerminateJobObject` (kills grandchildren) → reap → bounded
   backoff → restart; on stop → terminate, reap, `Stopped`.
8. `Drop` sends stop and terminates the job synchronously; closing the last job handle is
   the second kill switch (`KILL_ON_JOB_CLOSE`), so even a panic path leaves no orphan.
   `kill_on_drop(true)` is a third belt.

Failure is closed: if the job object cannot be created/configured, or the suspended child
cannot be assigned/resumed, the engine is **not run** (`SupervisorError::Job`). There is
no "run without containment" path. Non-Windows platforms return
`SupervisorError::Unsupported` instead of leaking a tree.

## 8. Residual risks (accepted, documented, for C14/C15 review)

| # | Risk | Impact | Mitigation / status |
|---|---|---|---|
| R1 | Malicious process running as the same user | Can call the same Credential Manager APIs and read process memory | Out of scope for prevention; Windows CM still protects offline copies/other users. Real-device/security review C14. |
| R2 | Memory scraping of a live process (debugger, minidump, pagefile) | Could recover tokens/session key | `Zeroizing` reduces lifetime after use; no core-dump opt-out is implemented; pagefile/hibernation is OS-level. C14 hardening candidate. |
| R3 | OS secret store compromise (credential vault extraction, DPAPI master key theft as the same user) | Full credential disclosure | Platform limitation; documented in the threat model. |
| R4 | Loopback port race: supervisor picks a port before the child binds it | A same-user process could win the port | The session key is never transmitted (§6.2); the fake server cannot produce the server proof, so health fails closed and the supervisor retries with a new port; `lifecycle::fake_engine_without_server_proof_is_rejected` proves detection. Residual: a port thief can observe nonces/signatures (not the key) and deny service. |
| R5 | Replay of a captured signed request within ±30 s | Replays the same control read | Signature binds method/path/timestamp/nonce/host; nonce is random per request; server proof binds the response. No key disclosure. C14 can add per-endpoint idempotency if a mutating control API appears. |
| R6 | Capability token sent as a bearer over loopback | A same-user sniffer could reuse it for the same stream/op within ≤60 s | Minimal scope (one stream, one op set), short TTL, no control-API power, revocable by rotating the session key on logout. |
| R7 | Child stdout/stderr captured into the diagnostics log | Engine output could contain a source URL or token | C17 redacts at the Rust side before any sink sees it: URLs → `<url>`, `key=value` pairs whose key names a credential → `<redacted>`, 32+ char token-shaped runs → `<redacted>`, control characters stripped, 512-char line bound, 2000 lines/child, 256 KiB file + one rotation. Proven by `crates/engine/tests/engine_log.rs` (real child, real pipes) and the per-field token test in `session_diagnostics`. Residual: the real Go engine's log format was not exercised in this environment (mock sidecar only). |
| R8 | Engine config delivered to the child is in child memory | A same-user process could read it from the child's memory | Config contains only the loopback port; no secret. |
| R9 | PID-reuse in the liveness assertions of the tests | A recycled PID could make a dead child look alive (test-only) | The window is milliseconds and the tests also assert the supervisor state; acceptable for test evidence. |
| R10 | macOS Keychain backend unverified | Unknown runtime behaviour (prompts, item limits) | BLOCKED, §9. Must not be treated as implemented. |
| R11 | Go-side pipe reader not implemented | The real engine cannot consume the handshake yet | BLOCKED on C10; mock sidecar is the executable contract. |
| R12 | `headers` in `HttpResponse` retains server headers (non-secret) | None identified | Headers may contain the server proof (a MAC over a nonce, not the key). |
| R13 | Test-only `MemorySecretStore` kept behind `test-support` | If enabled in a release build it would store secrets in RAM only | Feature is off by default and documented as release-forbidden. |
| R14 | `cmdkey`/Credential Manager target names visible to the same user | Reveals only the hashed account tag and chunk layout | No account id or token is in target names; documented R1 covers same-user access. |

## 9. BLOCKED items (not claimed as done)

1. **macOS Keychain runtime and compile check** — no macOS host/SDK/target on the C05
   machine and no `rustup` to add `aarch64-apple-darwin`. `store/macos.rs` is written but
   unverified; treat macOS credential support as unproven. Owner: macOS/real-device task
   (C14) on a Mac.
2. **Go-side pipe reader + signed control API** — C10 must implement
   `CAMDECK-PIPE/1` (see §6.1) and the signed request/response-proof contract (§6.2) in
   go2rtc's control layer. Until then the engine cannot be used as the real child; the
   mock sidecar proves the Rust side and the mechanism.
3. **Non-Windows process-tree cleanup** — fail-closed `Unsupported` for now; macOS
   process groups/`kill` semantics must be implemented and verified with a real child
   tree before macOS supervision is claimed.
4. **Real-device credentials** — no real Xiaomi account/token was used anywhere; all
   test credentials are random and deleted. Real-account validation belongs to C06/C14
   with the owner's isolated account.
5. **Real-engine log format review** — the supervisor now captures the child's stdout/stderr
   through the C17 redactor (§7 step 4, §8 R7) and that pipeline is proven against the mock
   sidecar. The pinned Go engine's own log format was **not** exercised here (no real engine
   binary run in this task's environment); a C10/real-run review should confirm the Go logger
   never prints the delivered config or the pass token. The Rust-side redactor is
   format-agnostic and bounds every line, so a leaked value would be redacted only if it is
   URL-shaped, key-named or token-shaped.

## 10. How to reproduce

```powershell
cargo test -p camdeck-security -p camdeck-engine          # full suite (this is the gate)
cargo test -p camdeck-security                            # vault unit tests + 1 zeroize proof
cargo test -p camdeck-engine --test lifecycle -- --nocapture
cargo clippy -p camdeck-security -p camdeck-engine --all-targets

# maintenance only: wipes every CamDeck Fork credential record of this user, then
# asserts the namespace is empty. Ignored by default because it also deletes real
# credentials a developer stored with the app.
cargo test -p camdeck-security -- --ignored
```

Raw outputs with exit codes are in `.agent-local/evidence/C05/` (§11). The real
Credential Manager tests skip cleanly (`SKIP: Windows Credential Manager is not available
on this machine`) when the vault is unavailable instead of failing.

## 11. Evidence index (`.agent-local/evidence/C05/`)

| File | Content |
|---|---|
| `01_environment.txt` | Host OS, rustc/cargo/rustup availability, toolchain pin |
| `02_security_tests.txt` | `cargo test -p camdeck-security -- --nocapture` + exit code |
| `03_engine_tests.txt` | `cargo test -p camdeck-engine -- --nocapture` + exit code |
| `04_combined_gate.txt` | `cargo test -p camdeck-security -p camdeck-engine` + exit code |
| `05_clippy.txt` | clippy for both owned crates (only the pre-existing `camdeck-core` warning) |
| `06_credential_manager_cleanup.txt` | `cmdkey /list` filtered to `CamDeckFork` before/after + explanation |
| `07_orphan_check.txt` | No `camdeck-mock-sidecar` process remains after the suite |
| `08_no_plaintext_fallback.txt` | grep showing the security crate has no file-write fallback |
| `09_git_status_diffstat.txt` | Files added/changed by this task + HEAD SHA |
| `10_repro_commands.txt` | Exact commands and their working directory |
| `11_test_inventory.txt` | Full test name inventory (`--list`) for invariant → test mapping |
| `12_maintenance_purge.txt` | Destructive purge test proving `purge_all()` leaves the namespace empty |

## 12. Review focus (highest-risk decisions)

1. **`src/store/windows.rs`** — FFI lifetime/handle handling, chunking commit ordering,
   bounds validation before allocation, delete ordering, test cleanup guard.
2. **`src/secret.rs` / `src/mac.rs` / `src/token.rs`** — zeroization, constant-time
   comparisons, no secret in `Debug`/errors, token claim validation before trust.
3. **`src/supervisor.rs::spawn_once`** — suspended-job hand-off ordering, fail-closed
   paths, stdin handshake, health-check retry semantics, restart budget.
4. **`src/job.rs`** — unsafe blocks: job handle ownership, `CloseHandle` exactly once,
   `ResumeThread` suspend-count check, non-inheritable handles.
5. **`src/client.rs`** — loopback-only parsing (no DNS), signed request canonicalisation,
   server-proof verification before body trust, redirect/transfer-encoding rejection.
6. **Test integrity** — the lifecycle tests must be real processes; check that the
   assertions read real PIDs and real files, and that no test double is used for the
   invariant it claims.
