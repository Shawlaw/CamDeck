"""
Mi Cloud & Xiaomi QR Login Client (Zero third-party dependencies).
Implements the protocol observed in Xiaomi Camera Viewer (IMILAB WindowsClient):
- QR code login via account.xiaomi.com/longPolling/loginUrl (sid=xiaomiio)
- RC4-drop1024 signed HTTP API (CoreApi / MiotApi) for /v2/home/device_list_page,
  /home/rpc/<did>, /miotspec/action, and /device/devicepass.
"""

from __future__ import annotations

import base64
import hashlib
import http.cookiejar
import json
import os
import random
import struct
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Dict, List, Optional, Tuple


USER_AGENT = "Android-7.1.1-1.0.0-ONEPLUS A3010-136-1234567890ABCDEF APP/xiaomi.smarthome APPV/62830"
QR_USER_AGENT = "APP/com.xiaomi.mihome APPV/6.0.103 iosPassportSDK/3.9.0 iOS/14.4 miHSTS"

REGION_HOSTS = {
    "cn": "https://api.io.mi.com/app",
    "de": "https://de.api.io.mi.com/app",
    "i2": "https://i2.api.io.mi.com/app",
    "ru": "https://ru.api.io.mi.com/app",
    "sg": "https://sg.api.io.mi.com/app",
    "us": "https://us.api.io.mi.com/app",
}


def strip_xiaomi_prefix(text: str) -> str:
    prefix = "&&&START&&&"
    if text.startswith(prefix):
        return text[len(prefix):]
    return text


def rc4_drop1024(key: bytes, data: bytes) -> bytes:
    """Pure-Python RC4 with 1024-byte keystream drop (matches RC4DropCoder)."""
    s = list(range(256))
    j = 0
    klen = len(key)
    for i in range(256):
        j = (j + s[i] + key[i % klen]) & 0xFF
        s[i], s[j] = s[j], s[i]

    i = 0
    j = 0
    for _ in range(1024):
        i = (i + 1) & 0xFF
        j = (j + s[i]) & 0xFF
        s[i], s[j] = s[j], s[i]

    out = bytearray(len(data))
    for idx, b in enumerate(data):
        i = (i + 1) & 0xFF
        j = (j + s[i]) & 0xFF
        s[i], s[j] = s[j], s[i]
        out[idx] = b ^ s[(s[i] + s[j]) & 0xFF]
    return bytes(out)


def generate_nonce(millis: Optional[int] = None) -> str:
    if millis is None:
        millis = int(time.time() * 1000)
    rand_bytes = os.urandom(8)
    minutes = int(millis / 60000)
    return base64.b64encode(rand_bytes + struct.pack(">I", minutes)).decode("ascii")


def signed_nonce(ssecurity: str, nonce: str) -> str:
    h = hashlib.sha256()
    h.update(base64.b64decode(ssecurity))
    h.update(base64.b64decode(nonce))
    return base64.b64encode(h.digest()).decode("ascii")


def generate_enc_signature(uri: str, method: str, s_nonce: str, params: Dict[str, str]) -> str:
    parts = [method.upper(), uri]
    for k in sorted(params.keys()):
        parts.append(f"{k}={params[k]}")
    parts.append(s_nonce)
    raw = "&".join(parts).encode("utf-8")
    return base64.b64encode(hashlib.sha1(raw).digest()).decode("ascii")


def encrypt_rc4(key_b64: str, plaintext: str) -> str:
    enc = rc4_drop1024(base64.b64decode(key_b64), plaintext.encode("utf-8"))
    return base64.b64encode(enc).decode("ascii")


def decrypt_rc4(key_b64: str, ciphertext_b64: str) -> bytes:
    return rc4_drop1024(base64.b64decode(key_b64), base64.b64decode(ciphertext_b64))


class QRLoginSession:
    """Manages one asynchronous Xiaomi QR code login flow."""

    def __init__(self) -> None:
        self.id = hashlib.md5(os.urandom(16)).hexdigest()[:12]
        self.status = "init"  # init | waiting | success | expired | error
        self.error = ""
        self.qr_url = ""
        self.login_url = ""
        self.lp_url = ""
        self.result: Dict[str, str] = {}
        self.created_at = time.time()
        self._stop = threading.Event()
        self._jar = http.cookiejar.CookieJar()
        self._opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self._jar))
        self._device_id = "".join(random.choices("abcdefghijklmnopqrstuvwxyz0123456789", k=16))

    def start(self) -> Dict[str, Any]:
        params = {
            "_group": "DEFAULT",
            "_qrsize": "240",
            "qs": "?sid=xiaomiio&_json=true",
            "bizDeviceType": "",
            "callback": "https://sts.api.io.mi.com/sts",
            "_hasLogo": "false",
            "theme": "",
            "sid": "xiaomiio",
            "needTheme": "false",
            "showActiveX": "false",
            "serviceParam": json.dumps(
                {"checkSafePhone": False, "checkSafeAddress": False, "lsrp_score": 0.0},
                separators=(",", ":"),
            ),
            "_locale": "zh_CN",
            "_sign": "",
            "_dc": str(int(time.time() * 1000)),
        }
        url = "https://account.xiaomi.com/longPolling/loginUrl?" + urllib.parse.urlencode(params)
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": QR_USER_AGENT,
                "Cookie": f"deviceId={self._device_id}; sdkVersion=3.9",
            },
        )
        with self._opener.open(req, timeout=15) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
        data = json.loads(strip_xiaomi_prefix(raw))
        if data.get("code") != 0:
            self.status = "error"
            self.error = data.get("desc") or data.get("description") or "Failed to create QR login session"
            return self.to_dict()

        self.qr_url = data.get("qr", "")
        self.login_url = data.get("loginUrl", "")
        self.lp_url = data.get("lp", "")
        self.status = "waiting"

        t = threading.Thread(target=self._poll_loop, daemon=True)
        t.start()
        return self.to_dict()

    def stop(self) -> None:
        self._stop.set()

    def _poll_loop(self) -> None:
        deadline = time.time() + 240
        while not self._stop.is_set() and time.time() < deadline:
            try:
                req = urllib.request.Request(
                    self.lp_url,
                    headers={"User-Agent": QR_USER_AGENT},
                )
                with self._opener.open(req, timeout=65) as resp:
                    raw = resp.read().decode("utf-8", errors="replace")
                data = json.loads(strip_xiaomi_prefix(raw))
                code = data.get("code")
                if code == 0:
                    user_id = str(data.get("userId", ""))
                    pass_token = str(data.get("passToken", ""))
                    ssecurity = str(data.get("ssecurity", ""))
                    location = str(data.get("location", ""))
                    service_token = ""
                    if location:
                        loc_req = urllib.request.Request(
                            location,
                            headers={"User-Agent": QR_USER_AGENT},
                        )
                        try:
                            with self._opener.open(loc_req, timeout=15) as _:
                                pass
                        except urllib.error.HTTPError:
                            pass
                        for c in self._jar:
                            if c.name == "serviceToken" and c.value:
                                service_token = c.value
                    self.result = {
                        "userId": user_id,
                        "passToken": pass_token,
                        "ssecurity": ssecurity,
                        "serviceToken": service_token,
                    }
                    self.status = "success"
                    return
                if code in (70016, 70022, 87001):
                    # Still waiting or transient
                    time.sleep(1.0)
                    continue
                # Timeout / expired
                if "timeout" in str(data.get("desc", "")).lower():
                    continue
                self.status = "error"
                self.error = data.get("desc") or f"QR login failed (code={code})"
                return
            except urllib.error.URLError as e:
                if "timed out" in str(e).lower():
                    continue
                time.sleep(2.0)
            except Exception as e:
                if "timed out" in str(e).lower():
                    continue
                self.status = "error"
                self.error = str(e)
                return

        if self.status == "waiting":
            self.status = "expired"

    def to_dict(self) -> Dict[str, Any]:
        return {
            "id": self.id,
            "status": self.status,
            "error": self.error,
            "qr_url": self.qr_url,
            "login_url": self.login_url,
            "userId": self.result.get("userId", ""),
        }


class MiCloudClient:
    """RC4-drop1024 authenticated Mi Cloud API client (CoreApi / MiotApi)."""

    def __init__(
        self,
        user_id: str,
        service_token: str,
        ssecurity: str,
        pass_token: str = "",
        on_token_refreshed: Optional[Any] = None,
    ) -> None:
        self.user_id = str(user_id)
        self.service_token = service_token
        self.ssecurity = ssecurity
        self.pass_token = pass_token
        self._on_token_refreshed = on_token_refreshed

    def refresh_service_token(self) -> bool:
        """Use passToken + userId to refresh serviceToken & ssecurity (matches SSO flow)."""
        if not self.user_id or not self.pass_token:
            return False
        jar = http.cookiejar.CookieJar()
        opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
        url = f"https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId={urllib.parse.quote(self.user_id)}"
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": QR_USER_AGENT,
                "Cookie": f"userId={self.user_id}; passToken={self.pass_token}",
            },
        )
        with opener.open(req, timeout=15) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
        data = json.loads(strip_xiaomi_prefix(raw))
        if data.get("code") != 0 or not data.get("location"):
            return False
        new_ssec = str(data.get("ssecurity") or self.ssecurity or "")
        loc_req = urllib.request.Request(data["location"], headers={"User-Agent": QR_USER_AGENT})
        with opener.open(loc_req, timeout=15) as _:
            pass
        new_st = ""
        for c in jar:
            if c.name == "serviceToken" and c.value:
                new_st = str(c.value)
        if not (new_st and new_ssec):
            return False
        self.ssecurity = new_ssec
        self.service_token = new_st
        if callable(self._on_token_refreshed):
            try:
                self._on_token_refreshed(self.user_id, self.service_token, self.ssecurity)
            except Exception:
                pass
        return True

    def request_rc4(
        self,
        region: str,
        path: str,
        payload: Dict[str, Any],
        host_override: str = "",
        _retry: bool = True,
    ) -> Dict[str, Any]:
        if not (self.service_token and self.ssecurity):
            if not self.refresh_service_token():
                raise RuntimeError("Missing serviceToken/ssecurity; please re-login.")

        reg = self._normalize_region(region)
        base = host_override or REGION_HOSTS[reg]
        url = base + path
        data_str = json.dumps(payload, separators=(",", ":"), ensure_ascii=False)
        nonce = generate_nonce()
        s_nonce = signed_nonce(self.ssecurity, nonce)

        params = {"data": data_str}
        params["rc4_hash__"] = generate_enc_signature(path, "POST", s_nonce, params)
        enc_params = {k: encrypt_rc4(s_nonce, v) for k, v in params.items()}
        enc_params["signature"] = generate_enc_signature(path, "POST", s_nonce, enc_params)
        enc_params["ssecurity"] = self.ssecurity
        enc_params["_nonce"] = nonce

        body = urllib.parse.urlencode(enc_params).encode("utf-8")
        headers = {
            "User-Agent": USER_AGENT,
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept-Encoding": "identity",
            "x-xiaomi-protocal-flag-cli": "PROTOCAL-HTTP2",
            "MIOT-ENCRYPT-ALGORITHM": "ENCRYPT-RC4",
            "Cookie": (
                f"userId={self.user_id}; "
                f"yetAnotherServiceToken={self.service_token}; "
                f"serviceToken={self.service_token}; "
                "locale=zh_CN; timezone=GMT+08:00; is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
            ),
        }
        req = urllib.request.Request(url, data=body, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw = resp.read().decode("utf-8", errors="replace").strip()
        except urllib.error.HTTPError as e:
            if e.code == 401 and _retry and self.pass_token:
                if self.refresh_service_token():
                    return self.request_rc4(region, path, payload, host_override=host_override, _retry=False)
            raise

        if raw.startswith("{"):
            return json.loads(raw)
        dec = decrypt_rc4(s_nonce, raw).decode("utf-8", errors="replace")
        return json.loads(dec)

    def get_devices(self, region: str) -> List[Dict[str, Any]]:
        all_devs: List[Dict[str, Any]] = []
        next_did = ""
        for _ in range(10):
            payload: Dict[str, Any] = {
                "getVirtualModel": False,
                "getHuamiDevices": 0,
                "get_split_device": False,
                "support_smart_home": True,
                "limit": 200,
            }
            if next_did:
                payload["next_start_did"] = next_did
            res = self.request_rc4(region, "/v2/home/device_list_page", payload)
            result = res.get("result") or {}
            items = result.get("list") or []
            all_devs.extend(items)
            if not result.get("has_more"):
                break
            next_did = result.get("next_start_did") or ""
            if not next_did:
                break
        return all_devs

    def rpc(self, region: str, did: str, method: str, params: Any) -> Dict[str, Any]:
        payload = {"id": int(time.time() * 1000) % 1000000, "method": method, "params": params}
        return self.request_rc4(region, f"/home/rpc/{did}", payload)

    @staticmethod
    def _validate_rpc_response(res: Dict[str, Any], action: str) -> Dict[str, Any]:
        if not isinstance(res, dict):
            raise RuntimeError(f"{action} 响应异常: {res}")
        if res.get("code") != 0:
            raise RuntimeError(f"{action} 被云端拒绝: code={res.get('code')} {res.get('message') or ''}".strip())
        if res.get("error"):
            raise RuntimeError(f"{action} 设备报错: {res.get('error')}")
        inner = res.get("result")
        if isinstance(inner, dict):
            if inner.get("code") not in (None, 0):
                raise RuntimeError(f"{action} 设备执行失败: code={inner.get('code')} {inner.get('message') or ''}".strip())
            if inner.get("error"):
                raise RuntimeError(f"{action} 设备报错: {inner.get('error')}")
        return res

    def set_power(self, region: str, did: str, on: bool) -> Dict[str, Any]:
        res = self.rpc(region, did, "set_power", ["on" if on else "off"])
        return self._validate_rpc_response(res, "电源控制")

    def miot_action(self, region: str, did: str, siid: int, aiid: int, in_params: Optional[List[Any]] = None) -> Dict[str, Any]:
        payload = {"params": {"did": str(did), "siid": siid, "aiid": aiid, "in": in_params or []}}
        return self.request_rc4(region, "/miotspec/action", payload)

    def _request_rc4_get(self, region: str, path: str, payload: Dict[str, Any], host: str, _retry: bool = True) -> str:
        """RC4-encrypted GET request used by Xiaomi Smart Camera business APIs (auto-refreshes token on 401)."""
        if not (self.service_token and self.ssecurity):
            if not self.refresh_service_token():
                raise RuntimeError("小米云端鉴权失败（passToken 无效或需要重新扫码登录）")

        data_str = json.dumps(payload, separators=(",", ":"), ensure_ascii=False)
        nonce = generate_nonce()
        s_nonce = signed_nonce(self.ssecurity, nonce)
        params = {"data": data_str}
        params["rc4_hash__"] = generate_enc_signature(path, "GET", s_nonce, params)
        enc_params = {k: encrypt_rc4(s_nonce, v) for k, v in params.items()}
        enc_params["signature"] = generate_enc_signature(path, "GET", s_nonce, enc_params)
        enc_params["_nonce"] = nonce

        url = f"{host}{path}?{urllib.parse.urlencode(enc_params)}"
        headers = {
            "User-Agent": USER_AGENT,
            "Accept-Encoding": "identity",
            "x-xiaomi-protocal-flag-cli": "PROTOCAL-HTTP2",
            "MIOT-ENCRYPT-ALGORITHM": "ENCRYPT-RC4",
            "Cookie": (
                f"userId={self.user_id}; "
                f"yetAnotherServiceToken={self.service_token}; "
                f"serviceToken={self.service_token}; "
                "locale=zh_CN; timezone=GMT+08:00; is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
            ),
        }
        req = urllib.request.Request(url, headers=headers, method="GET")
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw = resp.read().decode("utf-8", errors="replace").strip()
        except urllib.error.HTTPError as e:
            if e.code == 401 and _retry and self.pass_token:
                if self.refresh_service_token():
                    return self._request_rc4_get(region, path, payload, host, _retry=False)
                raise RuntimeError("小米云端 serviceToken 刷新失败（请重新扫码登录）") from e
            raise

        if raw.startswith("{") or raw.startswith("#EXTM3U"):
            return raw
        return decrypt_rc4(s_nonce, raw).decode("utf-8", errors="replace")

    @staticmethod
    def _normalize_region(region: str) -> str:
        reg = (region or "cn").strip().lower()
        if reg not in REGION_HOSTS:
            raise ValueError(f"Unsupported Xiaomi cloud region: {region!r}")
        return reg

    @classmethod
    def _smartcamera_biz_host(cls, region: str) -> str:
        reg = cls._normalize_region(region)
        return "https://business.smartcamera.api.io.mi.com" if reg == "cn" else f"https://{reg}.business.smartcamera.api.io.mi.com"

    def get_cloud_events(self, region: str, did: str, model: str, hours: int = 24, limit: int = 50) -> List[Dict[str, Any]]:
        """Fetch Xiaomi Smart Camera cloud motion/event clips for the last N hours."""
        biz_host = self._smartcamera_biz_host(region)
        now_ms = int(time.time() * 1000)
        begin_ms = now_ms - max(1, hours) * 3600 * 1000
        is_doorbell = any(k in (model or "").lower() for k in (".cateye.", ".lock.", "doorbell"))
        safe_limit = min(max(1, int(limit)), 50)
        payload = {
            "did": str(did),
            "model": model,
            "doorBell": is_doorbell,
            "eventType": "Default",
            "beginTime": begin_ms,
            "endTime": now_ms + 999,
            "limit": safe_limit,
            "needMerge": True,
            "sortType": "DESC",
            "region": region.upper(),
            "language": "zh_CN",
        }
        raw_txt = self._request_rc4_get(region, "/common/app/get/eventlist", payload, biz_host)
        res = json.loads(raw_txt)
        if res.get("code") not in (None, 0):
            raise RuntimeError(f"云端录像接口报错: code={res.get('code')} {res.get('description') or ''}".strip())
        data = res.get("data") or res.get("result") or {}
        raw_events = data.get("thirdPartPlayUnits") or data.get("events") or data.get("list") or []
        label_map = {
            "Pass": "有人经过",
            "Stay": "有人逗留",
            "Ring": "有人按铃",
            "Bell": "有人按铃",
            "PeopleMotion": "有人移动",
            "ObjectMotion": "画面变动",
            "FenceIn": "区域闯入",
            "BabyCry": "宝宝哭声",
            "Pet": "宠物出现",
            "Doorbell": "按门铃",
            "Face": "人脸识别",
            "AI": "AI事件",
        }
        out: List[Dict[str, Any]] = []
        for ev in raw_events:
            if not isinstance(ev, dict):
                continue
            file_id = str(ev.get("fileId") or ev.get("file_id") or "")
            if not file_id:
                continue
            create_ms = int(ev.get("createTime") or ev.get("create_time") or 0)
            dur = int(round(float(ev.get("duration") or 0)))
            raw_type = str(ev.get("eventType") or ev.get("type") or "Motion")
            tags = [label_map.get(t, t) for t in raw_type.split(":") if t]
            etype = " · ".join(dict.fromkeys(tags[:2])) or "动态事件"
            out.append({
                "fileId": file_id,
                "did": str(did),
                "model": model,
                "createTimeMs": create_ms,
                "durationSec": dur,
                "eventType": etype,
                "isAlarm": bool(ev.get("isAlarm", True)),
            })
        return out

    def get_cloud_m3u8(self, region: str, did: str, model: str, file_id: str, is_alarm: bool = True) -> str:
        """Fetch HLS m3u8 playlist content for a Xiaomi Cloud event clip."""
        biz_host = self._smartcamera_biz_host(region)
        payload = {
            "did": str(did),
            "model": model,
            "fileId": str(file_id),
            "isAlarm": bool(is_alarm),
            "videoCodec": "H265",
        }
        return self._request_rc4_get(region, "/common/app/m3u8", payload, biz_host)

    def ptz_move(self, region: str, did: str, direction: str) -> Dict[str, Any]:
        """
        Attempt camera PTZ control via standard MiIO RPC (classic chuangmi/mijia models).
        direction: up | down | left | right | stop
        """
        dir_map = {"up": 0, "down": 1, "left": 2, "right": 3, "stop": 4}
        if direction not in dir_map:
            raise ValueError(f"不支持的云台方向: {direction}")
        op = dir_map[direction]
        res = self.rpc(region, did, "set_motor", [op])
        try:
            return self._validate_rpc_response(res, "云台控制(set_motor)")
        except RuntimeError as first_err:
            # Only fall back to motor_control if the first RPC returned a structured rejection
            res2 = self.rpc(region, did, "motor_control", [op])
            try:
                return self._validate_rpc_response(res2, "云台控制(motor_control)")
            except RuntimeError:
                raise RuntimeError(f"云台控制失败（当前机型可能需要新版 MIoT 协议）：{first_err}")


if __name__ == "__main__":
    import os
    import sys

    args = sys.argv[1:]

    def _pick_account(cfg: Dict[str, Any], want_uid: str = "") -> tuple[str, Dict[str, Any]]:
        accounts = cfg.get("accounts") or {}
        if want_uid and want_uid in accounts:
            return str(want_uid), accounts[want_uid]
        if want_uid:
            raise KeyError(f"Account UID not found: {want_uid}")
        uid, acc = next(iter(accounts.items()))
        return str(uid), acc

    def _make_persist_cb(cfg_path: str):
        _cli_cfg_lock = threading.RLock()

        def _persist(u: str, stoken: str, ssec: str) -> None:
            tmp = ""
            try:
                with _cli_cfg_lock:
                    c = json.loads(open(cfg_path, encoding="utf-8").read())
                    a = c.setdefault("accounts", {}).setdefault(str(u), {"userId": str(u)})
                    a["serviceToken"] = stoken
                    a["ssecurity"] = ssec
                    a["updated_at"] = time.time()
                    p = os.path.dirname(os.path.abspath(cfg_path))
                    b = os.path.basename(cfg_path)
                    tmp = os.path.join(p, f".{b}.{os.getpid()}.{threading.get_ident()}.{int(time.time() * 1000)}.tmp")
                    data = json.dumps(c, ensure_ascii=False, indent=2).encode("utf-8")
                    if os.name != "nt":
                        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    else:
                        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL)
                    with os.fdopen(fd, "wb") as fp:
                        fp.write(data)
                        fp.flush()
                        os.fsync(fp.fileno())
                    os.replace(tmp, cfg_path)
            except Exception:
                if tmp and os.path.exists(tmp):
                    try:
                        os.unlink(tmp)
                    except Exception:
                        pass
        return _persist

    want_uid = ""
    if "--uid" in args:
        idx = args.index("--uid")
        if idx + 1 < len(args):
            want_uid = args[idx + 1]
            del args[idx : idx + 2]

    is_alarm = True
    if "--is-alarm" in args:
        idx = args.index("--is-alarm")
        if idx + 1 < len(args):
            is_alarm = str(args[idx + 1]).strip().lower() not in ("0", "false", "no")
            del args[idx : idx + 2]

    if len(args) >= 5 and args[0] == "--cloud-events":
        cfg_path, reg, did, model = args[1], args[2], args[3], args[4]
        try:
            cfg = json.loads(open(cfg_path, encoding="utf-8").read())
            uid, acc = _pick_account(cfg, want_uid)
            cli = MiCloudClient(
                uid,
                acc.get("serviceToken", ""),
                acc.get("ssecurity", ""),
                acc.get("passToken", ""),
                on_token_refreshed=_make_persist_cb(cfg_path),
            )
            events = cli.get_cloud_events(reg, did, model, hours=24, limit=50)
            print(json.dumps(events, ensure_ascii=False))
        except Exception as exc:
            print(json.dumps({"error": str(exc)}, ensure_ascii=False), file=sys.stderr)
            sys.exit(1)
    elif len(args) >= 6 and args[0] == "--cloud-m3u8":
        cfg_path, reg, did, model, file_id = args[1], args[2], args[3], args[4], args[5]
        try:
            cfg = json.loads(open(cfg_path, encoding="utf-8").read())
            uid, acc = _pick_account(cfg, want_uid)
            cli = MiCloudClient(
                uid,
                acc.get("serviceToken", ""),
                acc.get("ssecurity", ""),
                acc.get("passToken", ""),
                on_token_refreshed=_make_persist_cb(cfg_path),
            )
            print(cli.get_cloud_m3u8(reg, did, model, file_id, is_alarm=is_alarm))
        except Exception as exc:
            print(json.dumps({"error": str(exc)}, ensure_ascii=False), file=sys.stderr)
            sys.exit(1)
