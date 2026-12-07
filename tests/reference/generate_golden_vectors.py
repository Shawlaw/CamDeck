"""Generate golden vectors for the Rust Xiaomi cloud port (TEST-ONLY — NOT SHIPPED).

**Test-only, not shipped:** this file is a fixture generator. It is not part of the
application, is never imported by any shipped crate, and release bundles must exclude
`tests/` entirely — CamDeck Fork ships no Python. It exists so the Rust port can be proven
byte-exact against the pinned upstream source.

This script imports the **pinned upstream** `micloud.py` from the repository root and
records the output of its pure crypto/protocol functions for a fixed set of synthetic
inputs. `crates/micloud/tests/golden_vectors.rs` consumes the JSON files and asserts
byte-exact equality with the Rust implementation.

Why the upstream file is imported instead of re-implemented: the point of the golden
vectors is to prove the Rust port matches the *actual* Python source of truth. Re-typing
the algorithm here would only prove that two copies of my own reading agree.

`tests/micloud/golden/manifest.json` records this file's purpose next to the upstream
SHA-256. See `docs/protocol/xiaomi-cloud.md` §9 (Golden vectors) and ADR-0005.

Usage:
    py -3 tests/reference/generate_golden_vectors.py

Exit codes: 0 = vectors written, 1 = the pinned source does not match or validation failed.
"""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import pathlib
import sys
import urllib.parse

# --- pins ---------------------------------------------------------------------------

# SHA-256 of `micloud.py` in this worktree, which is byte-identical to the blob at the
# pinned baseline tag `v0.4.4` (8c5312809f805c6e5caa08323ac07c88eaab0b14).
PINNED_MICLOUD_SHA256 = "2a2825a1deecd2a8ded99d170f337c79d6d71d3fb05eb86b8e3f3de63a913ac9"
PINNED_MICLOUD_BLOB = "13d90dc87b36d7bbbe0944a83f52a1d4cc4baa7a"
BASELINE_COMMIT = "8c5312809f805c6e5caa08323ac07c88eaab0b14"
GENERATOR_VERSION = 1

ROOT = pathlib.Path(__file__).resolve().parents[2]
MICLOUD_PATH = ROOT / "micloud.py"
OUT_DIR = ROOT / "tests" / "micloud" / "golden"


def load_micloud():
    """Loads the pinned `micloud.py` as a module, after checking its hash."""
    # Hashes are computed with CRLF normalized to LF so the pin survives a Windows
    # checkout (git may materialize the worktree with CRLF while the pinned blob is LF).
    normalized = MICLOUD_PATH.read_bytes().replace(b"\r\n", b"\n")
    digest = hashlib.sha256(normalized).hexdigest()
    if digest != PINNED_MICLOUD_SHA256:
        raise SystemExit(
            f"micloud.py hash mismatch: {digest} != {PINNED_MICLOUD_SHA256}; "
            "refusing to generate vectors from an unpinned source"
        )
    spec = importlib.util.spec_from_file_location("micloud_pinned", MICLOUD_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def deterministic_bytes(length: int, seed: int) -> bytes:
    """Deterministic pseudo-random bytes (no RNG in the generator, so reruns are stable)."""
    out = bytearray()
    counter = 0
    while len(out) < length:
        block = hashlib.sha256(f"camdeck-c06-{seed}-{counter}".encode()).digest()
        out.extend(block)
        counter += 1
    return bytes(out[:length])


def build_signed_request(micloud, method: str, path: str, ssecurity_b64: str, nonce_b64: str, data_json: str):
    """Reproduces `MiCloudClient.request_rc4` (`micloud.py:313-324`) / `_request_rc4_get` (`:411-420`).

    The upstream methods perform network I/O, so the assembly is repeated here line by
    line on top of the *upstream* primitives (`signed_nonce`, `generate_enc_signature`,
    `encrypt_rc4`) and `urllib.parse.urlencode`.
    """
    s_nonce = micloud.signed_nonce(ssecurity_b64, nonce_b64)
    params = {"data": data_json}
    params["rc4_hash__"] = micloud.generate_enc_signature(path, method, s_nonce, params)
    enc_params = {k: micloud.encrypt_rc4(s_nonce, v) for k, v in params.items()}
    enc_params["signature"] = micloud.generate_enc_signature(path, method, s_nonce, enc_params)
    if method == "POST":
        enc_params["ssecurity"] = ssecurity_b64
    enc_params["_nonce"] = nonce_b64
    encoded = urllib.parse.urlencode(enc_params)
    return {
        "s_nonce": s_nonce,
        "rc4_hash": params["rc4_hash__"],
        "signature": enc_params["signature"],
        "encrypted_params": [[k, v] for k, v in enc_params.items()],
        "body": encoded if method == "POST" else "",
        "query": encoded if method == "GET" else "",
    }


def main() -> int:
    micloud = load_micloud()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    counts: dict[str, int] = {}
    manifest_files: dict[str, str] = {}

    def write(name: str, payload: dict, count_key: str, count: int) -> None:
        path = OUT_DIR / f"{name}.json"
        text = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
        path.write_text(text, encoding="utf-8", newline="\n")
        # Hash LF-normalized so the manifest is checkout-independent.
        manifest_files[path.name] = hashlib.sha256(
            text.encode("utf-8").replace(b"\r\n", b"\n")
        ).hexdigest()
        counts[count_key] = count
        print(f"wrote {path.relative_to(ROOT)} ({count} vectors)")

    # --- synthetic inputs (clearly not real credentials) ---------------------------
    ssecurity = b64(b"camdeck-c06-synthetic-ssecurity-0001")
    ssecurity_2 = b64(b"camdeck-c06-synthetic-ssecurity-0002-with-longer-body")
    nonce = b64(deterministic_bytes(8, 1) + (29_000_000).to_bytes(4, "big"))
    nonce_2 = b64(deterministic_bytes(8, 2) + (29_000_001).to_bytes(4, "big"))

    # --- RC4-drop1024 --------------------------------------------------------------
    rc4_vectors = []
    for seed, (key_len, plain_len) in enumerate(
        [(16, 0), (16, 1), (32, 1023), (32, 1024), (32, 1025), (32, 4096), (31, 64)]
    ):
        key = deterministic_bytes(key_len, 10 + seed)
        plaintext = deterministic_bytes(plain_len, 100 + seed)
        ciphertext = micloud.rc4_drop1024(key, plaintext)
        assert micloud.rc4_drop1024(key, ciphertext) == plaintext
        rc4_vectors.append(
            {
                "name": f"key{key_len}-plain{plain_len}",
                "key_b64": b64(key),
                "plaintext_b64": b64(plaintext),
                "ciphertext_b64": b64(ciphertext),
            }
        )
    write(
        "rc4",
        {"generated_by": "generate_golden_vectors.py", "upstream": "micloud.py:46-68", "vectors": rc4_vectors},
        "rc4",
        len(rc4_vectors),
    )

    # --- s_nonce -------------------------------------------------------------------
    snonce_vectors = []
    for index, (ssec, non) in enumerate(
        [
            (ssecurity, nonce),
            (ssecurity_2, nonce_2),
            (ssecurity, nonce_2),
            (b64(b"x"), b64(b"y")),
        ]
    ):
        snonce_vectors.append(
            {
                "name": f"snonce-{index}",
                "ssecurity_b64": ssec,
                "nonce_b64": non,
                "s_nonce_b64": micloud.signed_nonce(ssec, non),
            }
        )
    write(
        "s_nonce",
        {"generated_by": "generate_golden_vectors.py", "upstream": "micloud.py:79-83", "vectors": snonce_vectors},
        "s_nonce",
        len(snonce_vectors),
    )

    # --- nonce layout --------------------------------------------------------------
    nonce_vectors = []
    original_urandom = micloud.os.urandom
    try:
        for millis, seed in [
            (1_700_000_000_000, 21),
            (1_766_000_000_123, 22),
            (0, 23),
        ]:
            fixed = deterministic_bytes(8, seed)
            micloud.os.urandom = lambda n, fixed=fixed: fixed[:n]
            nonce_vectors.append(
                {
                    "name": f"nonce-{millis}",
                    "now_ms": millis,
                    "random_b64": b64(fixed),
                    "nonce_b64": micloud.generate_nonce(millis),
                }
            )
    finally:
        micloud.os.urandom = original_urandom
    write(
        "nonce",
        {"generated_by": "generate_golden_vectors.py", "upstream": "micloud.py:71-76", "vectors": nonce_vectors},
        "nonce",
        len(nonce_vectors),
    )

    # --- signature over sorted parameters ------------------------------------------
    s_nonce = micloud.signed_nonce(ssecurity, nonce)
    signature_vectors = []
    parameter_sets = [
        ("data-only", [("data", '{"limit":200}')]),
        (
            "sorted-vs-insertion",
            [("z", "last"), ("a", "first"), ("m", "middle"), ("data", "{}")],
        ),
        (
            "encrypted-shape",
            [
                ("data", b64(b"cipher-data")),
                ("rc4_hash__", b64(b"cipher-hash")),
            ],
        ),
        ("empty-value", [("data", ""), ("rc4_hash__", "")]),
        ("special-chars", [("data", "a b+c/d=e&f"), ("rc4_hash__", "+/=")]),
        ("unicode", [("data", "摄像头"), ("rc4_hash__", "值")]),
    ]
    for name, pairs in parameter_sets:
        for method in ("POST", "GET"):
            params = dict(pairs)
            signature_vectors.append(
                {
                    "name": f"{name}-{method.lower()}",
                    "method": method,
                    "uri": "/v2/home/device_list_page" if method == "POST" else "/common/app/m3u8",
                    "s_nonce_b64": s_nonce,
                    "params": [[k, v] for k, v in params.items()],
                    "signature_b64": micloud.generate_enc_signature(
                        "/v2/home/device_list_page" if method == "POST" else "/common/app/m3u8",
                        method,
                        s_nonce,
                        params,
                    ),
                }
            )
    write(
        "signature",
        {"generated_by": "generate_golden_vectors.py", "upstream": "micloud.py:86-92", "vectors": signature_vectors},
        "signature",
        len(signature_vectors),
    )

    # --- fully assembled signed requests -------------------------------------------
    request_cases = [
        (
            "device-list-page1",
            "POST",
            "/v2/home/device_list_page",
            micloud.json.dumps(
                {
                    "getVirtualModel": False,
                    "getHuamiDevices": 0,
                    "get_split_device": False,
                    "support_smart_home": True,
                    "limit": 200,
                },
                separators=(",", ":"),
            ),
            ssecurity,
            nonce,
        ),
        (
            "device-list-page2",
            "POST",
            "/v2/home/device_list_page",
            micloud.json.dumps(
                {
                    "getVirtualModel": False,
                    "getHuamiDevices": 0,
                    "get_split_device": False,
                    "support_smart_home": True,
                    "limit": 200,
                    "next_start_did": "synthetic-did-0002",
                },
                separators=(",", ":"),
            ),
            ssecurity,
            nonce,
        ),
        (
            "rpc-set-motor",
            "POST",
            "/home/rpc/synthetic-did-0001",
            micloud.json.dumps({"id": 123456, "method": "set_motor", "params": [2]}, separators=(",", ":")),
            ssecurity,
            nonce,
        ),
        (
            "miot-action",
            "POST",
            "/miotspec/action",
            micloud.json.dumps(
                {"params": {"did": "synthetic-did-0001", "siid": 2, "aiid": 1, "in": ["on"]}},
                separators=(",", ":"),
            ),
            ssecurity_2,
            nonce_2,
        ),
        (
            "cloud-m3u8-get",
            "GET",
            "/common/app/m3u8",
            micloud.json.dumps(
                {
                    "did": "synthetic-did-0001",
                    "model": "chuangmi.camera.ipc019",
                    "fileId": "synthetic-file-0001",
                    "isAlarm": True,
                    "videoCodec": "H265",
                },
                separators=(",", ":"),
            ),
            ssecurity,
            nonce,
        ),
        (
            "unicode-model",
            "POST",
            "/v2/home/device_list_page",
            micloud.json.dumps(
                {
                    "getVirtualModel": False,
                    "getHuamiDevices": 0,
                    "get_split_device": False,
                    "support_smart_home": True,
                    "limit": 200,
                    "note": "摄像头 · 双摄",
                },
                separators=(",", ":"),
                ensure_ascii=False,
            ),
            ssecurity,
            nonce,
        ),
        (
            "large-payload",
            "POST",
            "/v2/home/device_list_page",
            micloud.json.dumps(
                {
                    "getVirtualModel": False,
                    "getHuamiDevices": 0,
                    "get_split_device": False,
                    "support_smart_home": True,
                    "limit": 200,
                    "note": "x" * 3000,
                },
                separators=(",", ":"),
            ),
            ssecurity_2,
            nonce,
        ),
    ]
    request_vectors = []
    for name, method, path, data_json, ssec, non in request_cases:
        assembled = build_signed_request(micloud, method, path, ssec, non, data_json)
        request_vectors.append(
            {
                "name": name,
                "method": method,
                "path": path,
                "ssecurity_b64": ssec,
                "nonce_b64": non,
                "data_json": data_json,
                **assembled,
            }
        )
    write(
        "signed_requests",
        {
            "generated_by": "generate_golden_vectors.py",
            "upstream": "micloud.py:313-324 (POST), micloud.py:411-420 (GET)",
            "vectors": request_vectors,
        },
        "signed_requests",
        len(request_vectors),
    )

    # --- response decoding ---------------------------------------------------------
    response_vectors = []
    for name, plaintext, method in [
        ("json-post", '{"code":0,"result":{"list":[]}}', "POST"),
        ("json-get", '{"code":0,"data":{"events":[]}}', "GET"),
        ("playlist-get", "#EXTM3U\n#EXTINF:2,\nseg-0.mp4\n", "GET"),
    ]:
        ciphertext = micloud.encrypt_rc4(s_nonce, plaintext)
        assert micloud.decrypt_rc4(s_nonce, ciphertext).decode("utf-8") == plaintext
        response_vectors.append(
            {
                "name": name,
                "method": method,
                "s_nonce_b64": s_nonce,
                "plaintext": plaintext,
                "ciphertext_b64": ciphertext,
            }
        )
    write(
        "responses",
        {
            "generated_by": "generate_golden_vectors.py",
            "upstream": "micloud.py:348-351, micloud.py:444-446",
            "vectors": response_vectors,
        },
        "responses",
        len(response_vectors),
    )

    # --- payload JSON strings (field order is part of the signature) ---------------
    payloads = {
        "device-list-page1": {
            "getVirtualModel": False,
            "getHuamiDevices": 0,
            "get_split_device": False,
            "support_smart_home": True,
            "limit": 200,
        },
        "device-list-page2": {
            "getVirtualModel": False,
            "getHuamiDevices": 0,
            "get_split_device": False,
            "support_smart_home": True,
            "limit": 200,
            "next_start_did": "synthetic-did-0002",
        },
        "rpc-set-power": {"id": 654321, "method": "set_power", "params": ["on"]},
        "rpc-set-motor": {"id": 123456, "method": "set_motor", "params": [2]},
        "miot-action": {"params": {"did": "synthetic-did-0001", "siid": 2, "aiid": 1, "in": ["on"]}},
        "cloud-m3u8": {
            "did": "synthetic-did-0001",
            "model": "chuangmi.camera.ipc019",
            "fileId": "synthetic-file-0001",
            "isAlarm": True,
            "videoCodec": "H265",
        },
        "unicode-note": {"note": "摄像头 · 双摄", "limit": 200},
    }
    payload_vectors = [
        {
            "name": name,
            "data_json": micloud.json.dumps(value, separators=(",", ":"), ensure_ascii=False),
        }
        for name, value in payloads.items()
    ]
    write(
        "payloads",
        {
            "generated_by": "generate_golden_vectors.py",
            "upstream": "micloud.py:313 (json.dumps separators, ensure_ascii=False)",
            "vectors": payload_vectors,
        },
        "payloads",
        len(payload_vectors),
    )

    # --- manifest ------------------------------------------------------------------
    manifest = {
        "generator": pathlib.Path(__file__).name,
        "generator_version": GENERATOR_VERSION,
        "purpose": "TEST-ONLY: generates golden vectors for the Rust port; not part of the "
        "application and must be excluded from release bundles (no Python is shipped)",
        "upstream_file": "micloud.py",
        "upstream_sha256": PINNED_MICLOUD_SHA256,
        "upstream_git_blob": PINNED_MICLOUD_BLOB,
        "baseline_commit": BASELINE_COMMIT,
        "baseline_tag": "v0.4.4",
        "python_version": sys.version.split()[0],
        "note": "Synthetic inputs only. No real account, token, ssecurity or device id.",
        "hash_normalization": "CRLF normalized to LF before hashing (git autocrlf safe)",
        "vector_counts": counts,
        "files": manifest_files,
    }
    manifest_path = OUT_DIR / "manifest.json"
    manifest_text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    manifest_path.write_text(manifest_text, encoding="utf-8", newline="\n")
    print(f"wrote {manifest_path.relative_to(ROOT)}")
    print(f"total vectors: {sum(counts.values())} across {len(counts)} files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
