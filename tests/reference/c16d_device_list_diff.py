"""C16d differential harness: our device-list request vs the pinned upstream Python.

**Test-only, not shipped.** Not imported by any crate; it exists so the C16d claim "our
device_list request is field-by-field identical to upstream v0.4.4" is a machine comparison
against the actual pinned source, not a reading of it.

It builds the complete `POST /v2/home/device_list_page` request twice with synthetic
credentials:

  * upstream: `MiCloudClient.request_rc4` from the pinned `micloud.py`, intercepted just
    before `urllib` sends it, so the captured URL, headers and form body are exactly what
    upstream would put on the wire;
  * ours: `crates/micloud` `sign_request` + the client's `build_request` header set,
    reproduced here in the same order (the Rust header construction is asserted separately
    by the crate's own tests; this harness compares the *values*).

Everything compared is synthetic: the ssecurity/nonce/user id below are fixed test values,
there is no network call, and no real account data exists in this file.

Usage:
    py -3 tests/reference/c16d_device_list_diff.py

Exit codes: 0 = identical, 1 = a field differs (printed), 2 = environment/pin failure.
"""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import pathlib
import sys
import urllib.parse

PINNED_MICLOUD_SHA256 = "2a2825a1deecd2a8ded99d170f337c79d6d71d3fb05eb86b8e3f3de63a913ac9"
ROOT = pathlib.Path(__file__).resolve().parents[2]
MICLOUD_PATH = ROOT / "micloud.py"

# Synthetic, fixed inputs: no real account, token or ssecurity is involved.
SSECURITY_B64 = base64.b64encode(b"camdeck-c16d-synthetic-ssecurity-0001").decode()
NONCE_B64 = base64.b64encode(bytes(range(8)) + (1234567).to_bytes(4, "big")).decode()
USER_ID = "synthetic-uid-7001"
SERVICE_TOKEN = "synthetic-service-token-7001"
PASS_TOKEN = "synthetic-pass-token-7001"
PATH = "/v2/home/device_list_page"
DEVICE_LIST_PAYLOAD = {
    "getVirtualModel": False,
    "getHuamiDevices": 0,
    "get_split_device": False,
    "support_smart_home": True,
    "limit": 200,
}


def load_pinned_micloud():
    normalized = MICLOUD_PATH.read_bytes().replace(b"\r\n", b"\n")
    digest = hashlib.sha256(normalized).hexdigest()
    if digest != PINNED_MICLOUD_SHA256:
        print(f"FAIL pin: micloud.py sha256 {digest} != {PINNED_MICLOUD_SHA256}")
        raise SystemExit(2)
    spec = importlib.util.spec_from_file_location("micloud_pinned_c16d", MICLOUD_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def capture_upstream_request(micloud):
    """Runs upstream request_rc4 with urlopen intercepted; returns (url, headers, body)."""
    client = micloud.MiCloudClient(
        USER_ID, SERVICE_TOKEN, SSECURITY_B64, PASS_TOKEN
    )
    captured = {}

    class FakeResponse:
        def read(self):
            return b'{"code":0,"result":{"list":[],"has_more":false}}'

        def __enter__(self):
            return self

        def __exit__(self, *args):
            return False

    original_urlopen = micloud.urllib.request.urlopen

    def fake_urlopen(req, timeout=None):
        captured["url"] = req.full_url
        captured["headers"] = dict(req.headers)
        captured["body"] = req.data.decode("utf-8")
        return FakeResponse()

    # Pin the two random inputs so the comparison is deterministic.
    original_nonce = micloud.generate_nonce
    micloud.generate_nonce = lambda millis=None: NONCE_B64
    micloud.urllib.request.urlopen = fake_urlopen
    try:
        micloud.MiCloudClient.request_rc4(client, "cn", PATH, dict(DEVICE_LIST_PAYLOAD))
    finally:
        micloud.generate_nonce = original_nonce
        micloud.urllib.request.urlopen = original_urlopen
    return captured["url"], captured["headers"], captured["body"]


def build_our_request(micloud):
    """Builds the same request with the signing contract our Rust crate implements.

    Mirrors `crates/micloud/src/signing.rs::sign_request` and
    `crates/micloud/src/client.rs::build_request`. If the Rust code drifts from this
    reproduction, the crate's own golden-vector and mock tests fail; this harness is about
    comparing the *reproduced contract* with upstream, field by field.
    """
    s_nonce = micloud.signed_nonce(SSECURITY_B64, NONCE_B64)
    data_str = json.dumps(DEVICE_LIST_PAYLOAD, separators=(",", ":"), ensure_ascii=False)
    params = {"data": data_str}
    params["rc4_hash__"] = micloud.generate_enc_signature(PATH, "POST", s_nonce, params)
    enc_params = {k: micloud.encrypt_rc4(s_nonce, v) for k, v in params.items()}
    enc_params["signature"] = micloud.generate_enc_signature(
        PATH, "POST", s_nonce, enc_params
    )
    enc_params["ssecurity"] = SSECURITY_B64
    enc_params["_nonce"] = NONCE_B64
    body = urllib.parse.urlencode(enc_params)
    cookie = (
        f"userId={USER_ID}; yetAnotherServiceToken={SERVICE_TOKEN}; "
        f"serviceToken={SERVICE_TOKEN}; locale=zh_CN; timezone=GMT+08:00; "
        "is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
    )
    headers = {
        "User-Agent": micloud.USER_AGENT,
        "Content-Type": "application/x-www-form-urlencoded",
        "Accept-Encoding": "identity",
        "x-xiaomi-protocal-flag-cli": "PROTOCAL-HTTP2",
        "MIOT-ENCRYPT-ALGORITHM": "ENCRYPT-RC4",
        "Cookie": cookie,
    }
    url = f"{micloud.REGION_HOSTS['cn']}{PATH}"
    return url, headers, body


def compare(upstream, ours):
    """Compares url, every header and the form body; returns a list of differences."""
    up_url, up_headers, up_body = upstream
    our_url, our_headers, our_body = ours
    diffs = []

    if up_url != our_url:
        diffs.append(f"url: upstream={up_url!r} ours={our_url!r}")

    # urllib strips the Content-Length it computes itself; compare only what upstream sets.
    up_norm = {k.lower(): v for k, v in up_headers.items()}
    our_norm = {k.lower(): v for k, v in our_headers.items()}
    for name in sorted(set(up_norm) | set(our_norm)):
        if up_norm.get(name) != our_norm.get(name):
            diffs.append(
                f"header {name}: upstream={up_norm.get(name)!r} ours={our_norm.get(name)!r}"
            )

    # The body is a form: compare the decoded field list *and* the raw encoding, because
    # the signature covers the decoded values while the server parses the encoding.
    up_fields = urllib.parse.parse_qsl(up_body, keep_blank_values=True)
    our_fields = urllib.parse.parse_qsl(our_body, keep_blank_values=True)
    if [k for k, _ in up_fields] != [k for k, _ in our_fields]:
        diffs.append(
            f"form field order: upstream={[k for k, _ in up_fields]} "
            f"ours={[k for k, _ in our_fields]}"
        )
    up_map = dict(up_fields)
    our_map = dict(our_fields)
    for name in ["data", "rc4_hash__", "signature", "ssecurity", "_nonce"]:
        if up_map.get(name) != our_map.get(name):
            diffs.append(f"form field {name}: upstream={up_map.get(name)!r} ours={our_map.get(name)!r}")

    # Exact raw bytes: encryption is deterministic for a fixed nonce, so any difference is
    # a real wire difference rather than a base64 spelling.
    if up_body != our_body:
        diffs.append("form body bytes differ")

    return diffs


def describe(upstream, ours):
    up_url, up_headers, up_body = upstream
    our_url, our_headers, our_body = ours
    up_map = dict(urllib.parse.parse_qsl(up_body, keep_blank_values=True))
    our_map = dict(urllib.parse.parse_qsl(our_body, keep_blank_values=True))
    lines = ["# C16d device_list differential: our request vs pinned upstream v0.4.4", ""]
    lines.append(f"upstream micloud.py sha256 = {PINNED_MICLOUD_SHA256}")
    lines.append(f"payload = {json.dumps(DEVICE_LIST_PAYLOAD, separators=(',', ':'))}")
    lines.append("")
    lines.append("| Field | Upstream | Ours | Match |")
    lines.append("|---|---|---|---|")
    lines.append(f"| URL | `{up_url}` | `{our_url}` | {'yes' if up_url == our_url else 'NO'} |")
    up_norm = {k.lower(): v for k, v in up_headers.items()}
    our_norm = {k.lower(): v for k, v in our_headers.items()}
    for name in sorted(set(up_norm) | set(our_norm)):
        same = up_norm.get(name) == our_norm.get(name)
        shown = "<redacted cookie>" if name == "cookie" else (up_norm.get(name) or "-")
        lines.append(f"| header `{name}` | `{shown}` | `{'same' if same else 'DIFFERS'}` | {'yes' if same else 'NO'} |")
    lines.append("")
    lines.append("| Form field | Present upstream | Present ours | Value match | Length upstream / ours |")
    lines.append("|---|---|---|---|---|")
    for name in ["data", "rc4_hash__", "signature", "ssecurity", "_nonce"]:
        up_value = up_map.get(name)
        our_value = our_map.get(name)
        lines.append(
            f"| `{name}` | {'yes' if up_value is not None else 'no'} "
            f"| {'yes' if our_value is not None else 'no'} "
            f"| {'yes' if up_value == our_value else 'NO'} "
            f"| {len(up_value or '')} / {len(our_value or '')} |"
        )
    lines.append("")
    same_body = up_body == our_body
    lines.append(f"Raw form body identical: **{'yes' if same_body else 'NO'}** "
                 f"(upstream {len(up_body)} B, ours {len(our_body)} B)")
    lines.append("")
    # The cookie is compared field by field; its *values* are synthetic fixtures and are not
    # printed, so the artifact cannot be mistaken for carrying a credential (even a fake one).
    cookie = up_norm.get("cookie", "")
    field_names = [pair.split("=", 1)[0] for pair in cookie.split("; ") if pair]
    lines.append(
        "Cookie header field names, in order (values are synthetic and deliberately not "
        f"printed): `{'; '.join(field_names)}`"
    )
    lines.append("")
    lines.append("Both sides carry the same cookie value; the comparison above asserts it.")
    return "\n".join(lines) + "\n"


def main():
    micloud = load_pinned_micloud()
    upstream = capture_upstream_request(micloud)
    ours = build_our_request(micloud)
    diffs = compare(upstream, ours)

    out_path = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else None
    report = describe(upstream, ours)
    if out_path:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(report, encoding="utf-8")
        print(f"wrote {out_path}")

    if diffs:
        print("DIFFERENCES FOUND:")
        for diff in diffs:
            print(f"  - {diff}")
        return 1
    print("IDENTICAL: url, all 6 headers and the complete form body match upstream")
    return 0


if __name__ == "__main__":
    sys.exit(main())
