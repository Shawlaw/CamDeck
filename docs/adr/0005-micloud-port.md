# ADR-0005 — Xiaomi cloud protocol port (`crates/micloud`)

- Status: accepted. QR/refresh/regions/device-list/PTZ ported and tested against a loopback
  mock; username+captcha/2FA live verification and the live-account run are **BLOCKED**;
  shared/family accounts are **deferred**
- Date: 2026-12-07
- Tasks: C06 (depends on C01 analysis, C05 `SecretStore`)
- Evidence: `.agent-local/evidence/C06/`, protocol spec `docs/protocol/xiaomi-cloud.md`

## Context

The fork replaces `micloud.py` (QR login, RC4-drop1024 signed CoreApi/MiotApi calls, PTZ)
and must also decide what to do about the *second* auth stack that upstream keeps inside
the patched Go engine (`pkg/xiaomi/cloud.go` + `internal/xiaomi/xiaomi.go` `apiAuth`).
C01 established the facts:

- the signing chain is byte-sensitive: `s_nonce = b64(sha256(b64d(ssecurity)‖b64d(nonce)))`,
  `rc4_hash__` over sorted *plaintext* params, `signature` over the *encrypted* params, RC4
  with a 1024-byte drop, the intentional `x-xiaomi-protocal-flag-cli` typo
  (`docs/upstream/protocol-endpoints.md` §1.2, `credential-flow.md` §2, §8);
- upstream stores tokens in plaintext in two files and has no rotation, no logout and no
  shared-account support (`credential-flow.md` §1-§4, `inventory.md` §2.7);
- there are two independent auth implementations, and a port of only one loses a login
  method (`credential-flow.md` §1).

Task-pack constraints: no real account or secret, loopback-only tests, Rust async
Tokio + reqwest/rustls + serde, TLS verification never disabled, cloud hosts allowlisted,
credentials only in the OS secret store with fail-closed behaviour.

## Decisions

### 1. Port `micloud.py` byte-exactly and prove it with golden vectors from the pinned file

The signing core (`signing.rs`) replicates `micloud.py:39-101`, `:298-351`, `:405-446`.
Parity is proven by `tests/reference/generate_golden_vectors.py`, which imports the pinned
`micloud.py` (SHA-256 checked) and records 43 vectors that
`crates/micloud/tests/golden_vectors.rs` compares byte-for-byte: RC4 across the 1024-byte
drop boundary, `s_nonce`, nonce layout, sorted-parameter signature for POST and GET, fully
assembled request bodies/queries (including unicode and a >3 KB payload), response decoding
and payload field order. `manifest.json` records per-file hashes so a hand-edited vector
fails the test.

*Rejected:* re-implementing the algorithm in Python and comparing two copies of our own
reading (proves nothing); testing only against the mock server (proves self-consistency,
not upstream parity). The generator is test-only and is never shipped — CamDeck Fork ships
no Python.

### 2. Keep the mock server's signature verification independent of the client

`tests/support/mod.rs` recomputes `s_nonce`, `rc4_hash__` and `signature` from the received
bytes and answers 401 + records a violation on mismatch; it also checks the protocol
headers, UA and `Accept-Encoding`. Two tests send hand-built requests (valid → 200,
tampered signature/payload → 401) to prove the verifier actually rejects. A mock that
accepts everything would make the whole suite meaningless.

### 3. Transport: reqwest + rustls (platform verifier), explicit redirect and cookie handling

`ReqwestTransport` uses reqwest with default features off, `rustls` (platform trust store)
and no `system-proxy`, so ambient proxy settings cannot re-route cloud traffic. Redirects
are **disabled** at the client level: the SSO `location` chain is followed explicitly
(`SsoContext::get_following`) so every hop is allowlist-checked and every `Set-Cookie` is
captured. Cookies are handled with a minimal in-memory jar instead of a cookie-store
feature (the jar never leaves the login session and is never serialized).

*Rejected:* a hand-written TLS stack or "insecure" TLS switch (violates the security
invariants); `native-tls`/OpenSSL (extra platform build surface); a cookie-jar feature
(another dependency and an implicit domain policy we do not want to trust).

### 4. Server-provided URLs are allowlisted everywhere, not just for the QR image

Upstream only allowlists the QR image (`server.py:413-424`) and follows any `location` URL
(`micloud.py:188-196`). The port validates **every** server-provided URL before connecting
(`EndpointSet::validate_server_url`): production requires HTTPS, port 443, no userinfo and
an exact host from the region table; the loopback test mode requires a loopback host. This
closes a redirect/SSRF-shaped gap rather than preserving it.

### 5. Credentials live in `SecretStore`; tokens are `SecretBytes` end to end

`Credentials` holds `passToken`/`serviceToken`/`ssecurity` as `SecretBytes`, exposes only
flags and relative times in `Debug`/`TokenState`, and persists a versioned JSON blob
exclusively through `SecretStore`. A refresh persists **before** installing the new token;
if the store fails, the refresh fails closed and the old credential stays. There is no file,
environment or config fallback anywhere in the crate.

The same rule now covers the wire types (C06-R03 repair): `HttpRequest`, `HttpResponse` and
`SsoJson` have hand-written `Debug` implementations that redact `Cookie`/`Set-Cookie`, drop
URL query strings and print bodies as a length, so an accidental `tracing::debug!("{request:?}")`
cannot print the refresh `passToken` or the SSO `serviceToken`.

*Rejected:* keeping derived `Debug` on the wire types (the invariant was only true for
`Credentials`, not for everything a log line can reach); a feature-gated "debug headers"
switch (an easy way to turn a leak back on).

*Rejected:* keeping upstream's `config.json` shape (plaintext, two writers) and encrypting
it with DPAPI (same protection boundary, more code); storing the blob in a second cache file
for "offline" use (a plaintext-capable path).

### 6. One refresh path, single-flight, proactive horizon

All refresh triggers (proactive expiry, missing token, 401) go through
`refresh_single_flight`, keyed on a generation counter: concurrent callers wait for the
winner. A 401 is handled as "refresh once, replay once" — never as a retry — and a second
401 is `AuthExpired` (terminal). Only `Network`/`Timeout`/`RateLimited`/`Server` are retried,
with exponential backoff, `Retry-After` capped by `max_delay`, and CSPRNG jitter. Requests
are cancellable futures with no detached task; an in-flight drop guard keeps accounting
honest.

*Rejected:* per-request refresh (thundering herd on a 401 storm — proven by the concurrency
test); unbounded retries (rate-limit budget); retrying 401 (hides a revoked credential).

### 6a. Sign-out is authoritative over an in-flight refresh (C06-R01 repair)

A refresh that is already on the wire when the user signs out must not resurrect the
credential. `sign_out()` publishes a `signed_out` intent flag first, then takes the refresh
mutex; the refresh re-checks the flag **and** the generation counter after its SSO
round-trip, while still holding the mutex, and aborts before `SecretStore::store` or
`set_credentials`. Re-login (`install_credentials`/`load_credentials`) clears the flag.
The regression is a real concurrency test with a delayed mock refresh
(`tests/signout_race.rs`), not a unit-test mock of the race.

*Rejected:* relying on the generation counter alone (a refresh could pass the check just
before sign-out bumps it and still persist after the delete); taking the mutex in
`sign_out()` without the flag (it would block until the refresh completed, and the refresh
would still install the credential the user just rejected).

### 7. Second auth stack: port the state machine, inject the credential hash, do not invent it

Upstream implements username+credential login, captcha and 2FA inside the Go engine; the
Python client has no equivalent, and the base Go file (`pkg/xiaomi/cloud.go`) is **not** in
this repository (only patch hunks are). The port therefore implements
`CredentialLogin` as a typed state machine (`Idle → Credentials → Captcha|TwoFactor →
Authenticated|Failed`) with the `serviceLogin`/`serviceLoginAuth2` request shape documented
in the brief and the `apiAuth` hunks, and it takes the SSO `hash` from an injected
`CredentialHasher` instead of guessing a hash function.

Consequence: production wiring of credential login is **BLOCKED** until the Go reader is
implemented and verified against a live account on the same code path; the state machine and
the mock scenarios are the current evidence. The raw credential is never stored, logged or
sent: only the hasher's output goes on the wire (asserted by a test that scans the mock's
recorded request bodies).

*Rejected:* implementing a "likely" MD5/`hash` derivation (silent wrong-login failures,
unprovable, and it would put a credential-derivation function into shipped code without
source evidence); dropping the stack entirely (would regress a login method the fork still
needs).

### 8. Shared / family accounts: deferred, hook only

C01 proved upstream has **no** shared-account implementation: no family/shared API in
`micloud.py`/`server.py`, only `getVirtualModel:false` (`micloud.py:358`); the sharing grep
finds one incidental XDG path hit (`docs/upstream/inventory.md` §2.7,
`protocol-endpoints.md` §1.4, feature-matrix DEV-02 = deferred). The port does not invent
one. It provides the data-model hook (`camdeck_core::Camera.shared_from`, added additively
with `serde(default)` so previously serialized cameras still load, and
`device::CloudDevice.shared_from`), always `None`, so a future implementation does not have
to reshape the model. Streaming a device shared by another account is unconfirmed (C01 U1).

### 9. No live test

Every test uses the loopback mock or the golden vectors; no cloud egress happens in the test
suite (the test endpoint policy cannot reach a non-loopback host). A live run needs the
owner's authorization, an isolated machine and a dedicated account, and would still not be
CI-able. It is recorded as BLOCKED with the exact open questions (region/TLS/SSO behaviour,
captcha semantics, token TTL) in `docs/protocol/xiaomi-cloud.md` §13.

## Consequences

- `crates/micloud` depends on `camdeck-security` (SecretBytes, SecretStore, CSPRNG) and
  `camdeck-core` (Camera/Capabilities).
- `camdeck_core::Camera` gained one additive field (`shared_from`); existing serialized
  data and `Camera::new` callers are unaffected (`cargo test -p camdeck-core` passes).
- C08/C10 consume `CloudClient` (object-safe) for device lists and PTZ; SmartCamera event
  models are the next addition and can reuse `signed_get_text`/`SignedGetHost`.
- Packaging (C11) must exclude `tests/reference/*.py` and `tests/micloud/golden/*.json`;
  nothing Python or fixture-like may ship.
- The mock server and golden vectors are the regression net for any future protocol change:
  a body/query difference fails immediately with a byte diff.
- Before any user-facing "password login" claim, the BLOCKED items must be closed and this
  ADR superseded with live evidence naming the base/head SHAs and the account isolation.
