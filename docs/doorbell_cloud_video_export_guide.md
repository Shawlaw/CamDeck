# 小米 / 叮零智能门铃云端录像拉取与每日定时导出技术文档

> 适用设备：米家生态电池门铃 / 智能猫眼（如 `madv.cateye.dlc5jz` 叮零智能视频门铃 C5，以及同类 `.cateye.` / `.lock.` / `doorbell` 设备，也兼容普通小米摄像头云端事件录像）。  
> 本文沉淀自 CamDeck 实机联调与生产验证（参考实现：[micloud.py](../micloud.py)、[events.go](../engine_patch/new_files/internal/xiaomi/events.go)、[cloud.go](../engine_patch/go2rtc_camdeck.patch)），可直接用于在其他项目中搭建**每日定时自动导出门铃视频**的后台任务。

---

## 1. 为什么必须走云端事件接口（而不是 RTSP / P2P 直播）

电池门铃（如叮零 C5）平时处于深度休眠省电状态，不提供持续 RTSP 实时流；只有当有人经过、逗留或按门铃时，门铃才会被唤醒并把一段加密录像上传到小米 SmartCamera 云端（免费版通常滚动保留 3~7 天）。

因此，**每日定时导出门铃视频**的正确路线是直接对接小米云端 SmartCamera 事件接口，拉取当天所有事件片段、本地解密并无损合并为标准 MP4 归档。

```mermaid
flowchart LR
    A["1. passToken 换取<br/>serviceToken + ssecurity"] --> B["2. 查询设备列表<br/>拿到 did + model"]
    B --> C["3. 拉取事件列表<br/>/common/app/get/eventlist<br/>(limit<=50, nextTime翻页)"]
    C --> D["4. 拉取单条 m3u8<br/>/common/app/m3u8<br/>拿到 AES Key + IV + 分片URL"]
    D --> E["5. 下载加密分片<br/>AES-128-CBC 解密<br/>得独立 MP4"]
    E --> F["6. 修正 hev1->hvc1<br/>ffmpeg concat 无损合并<br/>归档输出 .mp4"]
```

---

## 2. 两条集成路线选择

| 路线 | 适合场景 | 优点 | 依赖 |
| :--- | :--- | :--- | :--- |
| **路线 A：独立直连小米云端（推荐）** | 独立部署在其他项目 / NAS / Docker / 服务器定时任务 | 完全独立，不依赖 CamDeck 运行 | Python 3.9+ + `cryptography`（或 `pycryptodome`）+ `ffmpeg` |
| **路线 B：复用 CamDeck 本地 `go2rtc` HTTP 代理** | 与 CamDeck 同机运行，想 10 分钟内写完脚本 | 免写 RC4 签名、免写 AES 解密与 `hvc1` 修补 | 本地运行中的 `go2rtc` (`127.0.0.1:1984`) + `ffmpeg` |

下面第 3~6 节完整说明**路线 A（完整协议细节）**，第 7 节给出**路线 A 独立 Python 导出脚本**，第 8 节给出**路线 B 极简脚本**。

---

## 3. 鉴权机制：`passToken` 自动刷新 `serviceToken` & `ssecurity`

### 3.1 凭证分工
- **长期凭证**（持久化到环境变量 / 密钥文件）：
  - `userId`：小米账号数字 UID
  - `passToken`：通过米家扫码登录获取，可长期使用（几个月甚至更久不失效）
- **短期会话凭证**（内存缓存，遇 `HTTP 401` 自动用 `passToken` 重刷）：
  - `serviceToken`：放入 HTTP Cookie / Query
  - `ssecurity`：Base64 编码的 16 字节密钥，用于所有接口的 RC4 签名加密以及缩略图 AES 解密

### 3.2 刷新会话接口
1. 发起 GET 请求：
   ```http
   GET https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId=<USER_ID>
   Cookie: userId=<USER_ID>; passToken=<PASS_TOKEN>
   User-Agent: APP/com.xiaomi.mihome APPV/6.0.103 iosPassportSDK/3.9.0 iOS/14.4 miHSTS
   ```
2. 响应体以 `&&&START&&&` 开头，去掉该前缀后按 JSON 解析：
   - 确认 `code == 0`
   - 取出 `ssecurity`（Base64 字符串，解码后固定 16 字节）和 `location`（STS 跳转 URL）
3. 带 CookieJar 发起 `GET <location>`（跟随重定向），从最终 CookieJar 中提取 `serviceToken`（以及可选 `cUserId`）。

> **定时任务建议**：每次任务启动刷新一次即可；运行中若任意接口返回 `HTTP 401`，重新执行一次上述 3 步并重试当前请求。

---

## 4. 核心加密与签名协议：RC4-drop1024

小米 SmartCamera 云端接口（`business.smartcamera.api.io.mi.com` / `processor.smartcamera.api.io.mi.com`）采用 **RC4-drop1024 加密 GET**。

### 4.1 算法步骤
给定请求路径 `path`（如 `"/common/app/get/eventlist"`）和紧凑 JSON 字符串 `data_json`（无多余空格）：

1. **生成 `nonce`**（12 字节后 Base64）：
   ```text
   nonce_bytes = random_bytes(8) || big_endian_uint32(unix_timestamp_ms // 60000)
   nonce       = base64(nonce_bytes)
   ```
2. **派生 `signed_nonce`**：
   ```text
   signed_nonce_bytes = SHA256(base64_decode(ssecurity) || base64_decode(nonce))
   signed_nonce       = base64(signed_nonce_bytes)
   ```
3. **计算明文哈希 `rc4_hash__`**：
   ```text
   # 参数键按字典序拼接，此时仅有 data
   sig_str    = "GET&" + path + "&data=" + data_json + "&" + signed_nonce
   rc4_hash__ = base64(SHA1(utf8(sig_str)))
   ```
4. **RC4-drop1024 加密参数值**：
   - 使用密钥 `signed_nonce_bytes` 初始化标准 RC4 S-Box，**先空跑并丢弃前 1024 字节密钥流**，再对明文做异或。
   - 分别加密 `data` 和 `rc4_hash__` 并做 Base64：
     ```text
     enc_data = base64(RC4_drop1024(signed_nonce_bytes, utf8(data_json)))
     enc_hash = base64(RC4_drop1024(signed_nonce_bytes, utf8(rc4_hash__)))
     ```
5. **计算密文签名 `signature`**：
   ```text
   sig_str2  = "GET&" + path + "&data=" + enc_data + "&rc4_hash__=" + enc_hash + "&" + signed_nonce
   signature = base64(SHA1(utf8(sig_str2)))
   ```
6. **拼装最终 URL Query**：
   - `data = enc_data`
   - `rc4_hash__ = enc_hash`
   - `signature = signature`
   - `_nonce = nonce`
   - （下载 `/common/app/m3u8` 与 `/miot/camera/app/v1/img` 时建议额外附带 `ssecurity=<ssecurity>` 和 `yetAnotherServiceToken=<serviceToken>`）

### 4.2 请求头与响应解密
请求头：
```http
User-Agent: Android-7.1.1-1.0.0-ONEPLUS A3010-136-1234567890ABCDEF APP/xiaomi.smarthome APPV/62830
Accept-Encoding: identity
x-xiaomi-protocal-flag-cli: PROTOCAL-HTTP2
MIOT-ENCRYPT-ALGORITHM: ENCRYPT-RC4
Cookie: userId=<USER_ID>; yetAnotherServiceToken=<SERVICE_TOKEN>; serviceToken=<SERVICE_TOKEN>; locale=zh_CN; timezone=GMT+08:00; is_daylight=0; dst_offset=0; channel=MI_APP_STORE
```

响应解密：
- 若响应文本以 `{` 或 `#EXTM3U` 开头，说明已是明文，直接解析。
- 否则对响应文本先 `base64_decode`，再用**同一次请求的 `signed_nonce_bytes`** 做 `RC4_drop1024` 解密即可得到明文 JSON / m3u8。

---

## 5. 调出门铃视频的五步接口明细

> 以下域名以中国大陆区（`cn`）为例；若为海外区（如 `sg` / `de` / `us` / `ru`），在 `business.` / `processor.` 前加 `<region>.` 前缀（如 `sg.business.smartcamera.api.io.mi.com`）。

### Step 1：获取门铃 `did` 和 `model`（一次性配置即可）
- 接口：`POST https://api.io.mi.com/app/v2/home/device_list_page`（同样是 RC4-drop1024 加密，method 为 `POST`，payload `{}`）
- 从返回的 `result.list[]` 中找到门铃设备，记录：
  - `did`：设备唯一 ID（字符串）
  - `model`：设备型号（例如叮零 C5 为 `madv.cateye.dlc5jz`）

### Step 2：分页拉取事件录像列表
- 接口：`GET https://business.smartcamera.api.io.mi.com/common/app/get/eventlist`
- Payload：
  ```json
  {
    "did": "<DOORBELL_DID>",
    "model": "madv.cateye.dlc5jz",
    "doorBell": true,
    "eventType": "Default",
    "needMerge": true,
    "sortType": "DESC",
    "region": "CN",
    "language": "zh_CN",
    "beginTime": 1796300000000,
    "endTime": 1796390000999,
    "limit": 50
  }
  ```
- **关键参数约束**：
  - `doorBell`：门铃/猫眼/智能锁设备必须传 `true`（普通摄像头传 `false`）。
  - `limit`：**小米服务端硬性限制 `1 <= limit <= 50`**；传 `60` 会直接返回 `{"code": 400201, "description": "参数不合法"}`！
  - `beginTime` / `endTime`：Unix **毫秒**时间戳。
- 响应关键字段：
  ```json
  {
    "code": 0,
    "description": "成功",
    "data": {
      "isContinue": true,
      "nextTime": 1796301529000,
      "thirdPartPlayUnits": [
        {
          "fileId": "500000000000000001",
          "createTime": 1796387347000,
          "duration": 7.174,
          "eventType": "Pass",
          "isAlarm": true,
          "imgStoreId": "CAMERA_IMG_..."
        }
      ]
    }
  }
  ```
- **翻页逻辑**（一天超过 50 条或拉多天时必需）：
  1. 必须先判断 `code == 0`，否则抛出错误并告警，切勿当成“无录像”。
  2. 若 `data.isContinue == true` 且 `beginTime < data.nextTime < current_endTime`，则令 `current_endTime = data.nextTime - 1` 请求下一页。
  3. 用 `fileId` 去重。
- 常见 `eventType` 映射（多个标签以 `:` 分隔，如 `Pass:Stay`）：
  - `Pass` → 有人经过，`Stay` → 有人逗留，`Ring` / `Bell` / `Doorbell` → 有人按铃，`PeopleMotion` → 有人出现，`ObjectMotion` → 画面变动，`Package` → 快递动态，`Face` → 人脸识别。

### Step 3：获取单条事件的 HLS m3u8 与加密分片地址
- 接口：`GET https://business.smartcamera.api.io.mi.com/common/app/m3u8`
- Payload：
  ```json
  {
    "did": "<DOORBELL_DID>",
    "model": "madv.cateye.dlc5jz",
    "fileId": "500000000000000001",
    "isAlarm": true,
    "videoCodec": "H265"
  }
  ```
- 响应为标准 `#EXTM3U` 文本，典型结构：
  ```m3u8
  #EXTM3U
  #EXT-X-VERSION:3
  #EXT-X-TARGETDURATION:6
  #EXT-X-KEY:METHOD=AES-128,URI="https://...key...",IV=0x0123456789abcdef0123456789abcdef
  #EXTINF:4.250,
  https://...segment_0...
  #EXTINF:2.924,
  https://...segment_1...
  #EXT-X-ENDLIST
  ```
- 解析规则：
  1. 遇到 `#EXT-X-KEY:`，提取 `URI="..."` 和 `IV=0x...`（十六进制解码为 16 字节）；带登录 `Cookie` 请求 `URI` 拿到 **16 字节原始二进制 AES 密钥**（同一条 m3u8 内的相同 Key URI 可缓存复用）。
  2. 按顺序收集每一条 `https://...` 分片 URL 及其当前生效的 `(key, iv)`。

### Step 4：下载分片、AES-128-CBC 解密并无损合并为标准 MP4
- **视频格式特点**：
  - 门铃返回的每个分片**不是**传统 `.ts`，而是一个**完整的独立 `ftypisom` MP4**（视频 `HEVC/H.265 1920x1080`，音频 `AAC 8kHz 单声道`），每段约 4~5 秒，一条 30 秒事件大约 7~8 个分片。
  - 每个分片整体用 `AES-128-CBC` + `PKCS#7` padding 加密。
- **解密流程**：
  1. `GET <segment_url>`（带 Cookie）获取密文字节（建议 3~4 并发下载，注意 m3u8 签名链接时效短，拉完即下）。
  2. 若 `raw[4:8] != b"ftyp"`，使用对应的 16 字节 `key` 和 `iv` 做 `AES-128-CBC` 解密，并去除末尾 PKCS#7 padding；解密后验证 `plain[4:8] == b"ftyp"`。
- **合并与 Apple/全平台兼容（关键）**：
  - 小米原片里的 HEVC sample entry FourCC 写的是 **`hev1`**，这会导致 **iPhone 相册、macOS QuickTime、Safari、Final Cut** 全部打不开或黑屏！
  - 合并时只需通过 `ffmpeg` 无损转封装并加上 **`-tag:v hvc1 -movflags +faststart`**，零重新编码（毫秒级完成、零画质损失），即可在 iOS / macOS / Windows / Android / 浏览器全平台完美播放：
    ```bash
    # 生成 concat 清单 list.txt:
    # file '/tmp/seg_000.mp4'
    # file '/tmp/seg_001.mp4'
    ffmpeg -y -f concat -safe 0 -i list.txt \
      -c copy -tag:v hvc1 -movflags +faststart \
      /path/to/output.mp4
    ```
  - 如果不经过 `ffmpeg`（例如在 Go/Swift/Python 中直接输出单段 MP4），需要按 MP4 box 路径 `moov -> trak -> mdia -> minf -> stbl -> stsd` 精准把 `hev1` 4 字节改为 `hvc1`（不要全局字符串替换，防止误改 `mdat` 媒体数据）。

### Step 5（可选）：同时导出封面缩略图 JPEG
- 接口：`GET https://processor.smartcamera.api.io.mi.com/miot/camera/app/v1/img`
- Payload：
  ```json
  {
    "did": "<DOORBELL_DID>",
    "fileId": "500000000000000001",
    "stoId": "<imgStoreId>",
    "segmentIv": "<base64(随机16字节IV)>"
  }
  ```
- 解密方式：若响应前两字节不是 `FF D8`，用 **`key = base64_decode(ssecurity)`** 和**你刚生成的 16 字节 `IV`** 做 `AES-128-CBC + PKCS#7` 解密，即得标准 JPEG 图片。

---

## 6. 每日定时导出的工程最佳实践与避坑清单

### 6.1 调度与去重设计
1. **滑动冗余窗口**：每天定时运行（如每天 `01:00` 或每 6 小时一次）时，查询窗口建议取 **过去 26~48 小时**（而不是严卡 24 小时），避免跨零点、网络抖动或某次任务失败导致漏视频。
2. **基于 `fileId` 的幂等记录**：在本地维护一个 `exported_ids.json` 或 SQLite 表，记录已成功导出的 `fileId`；每次拉到列表后跳过已存在项，写入最终 MP4 时先写 `.part` 临时文件再原子 `os.replace()` 重命名，确保中途崩溃不会留下坏文件。
3. **目录与文件名规范**（按事件时间显式转 `Asia/Shanghai`）：
   ```text
   /data/doorbell_archive/
     └── 2026-12-04/
         ├── 20261204_214202_有人经过_5s_500000000000000001.mp4
         └── 20261204_214202_有人经过_5s_500000000000000001.jpg  (可选缩略图)
   ```
4. **礼貌并发与重试**：分片下载并发控制在 `3~4`，单条事件之间间隔 `0.2~0.5s`，避免触发小米云端频控。

### 6.2 实测踩过的 6 个坑
1. **`limit > 50` 直接报错**：`/common/app/get/eventlist` 传 `limit=60` 会返回 `code=400201 参数不合法`，务必单页 `<= 50` 并用 `nextTime` 翻页。
2. **必须校验业务 `code == 0`**：HTTP 状态码可能是 `200`，但 JSON 里 `code != 0`，不校验会误以为“当天没录像”。
3. **`hev1` 导致苹果生态无法播放**：导出时务必带 `-tag:v hvc1`，否则同步到 iCloud / iPhone / Mac 无法预览。
4. **时区偏差 8 小时**：`createTime` 是 UTC 毫秒，在 Docker 容器、Linux 服务器或 iOS 沙盒里默认时区常为 UTC；归档目录和文件名务必显式使用 `ZoneInfo("Asia/Shanghai")`（或目标本地时区）。
5. **门铃必须 `doorBell: true`**：漏传或传 `false` 在部分猫眼/门铃机型上会查不到事件。
6. **分片直链时效很短**：拉取 `m3u8` 后应立即下载分片，不要把 m3u8 里的分段 URL 缓存到队列里过几分钟再下。

---

## 7. 路线 A：独立每日导出 Python 参考脚本（可直接迁移到其他项目）

安装依赖（仅需一个加密库 + 系统 `ffmpeg`）：
```bash
pip install cryptography
# macOS: brew install ffmpeg   |   Ubuntu/Debian: apt-get install -y ffmpeg
```

运行示例（配合 `crontab` 每天凌晨 1 点跑）：
```bash
export MI_USER_ID="<你的小米UID>"
export MI_PASS_TOKEN="<你的passToken>"
export MI_DOORBELL_DID="<门铃DID>"
export MI_DOORBELL_MODEL="madv.cateye.dlc5jz"
export EXPORT_DIR="/data/doorbell_archive"
python3 export_doorbell_daily.py --hours 36
```

核心实现骨架（`export_doorbell_daily.py`）：
```python
#!/usr/bin/env python3
"""独立小米/叮零门铃云端录像定时导出脚本（支持翻页、AES解密、hvc1无损合并、fileId去重）。"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.cookiejar
import json
import os
import re
import struct
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

UA_APP = "Android-7.1.1-1.0.0-ONEPLUS A3010-136-1234567890ABCDEF APP/xiaomi.smarthome APPV/62830"
UA_SSO = "APP/com.xiaomi.mihome APPV/6.0.103 iosPassportSDK/3.9.0 iOS/14.4 miHSTS"
TZ = ZoneInfo("Asia/Shanghai")

LABEL_MAP = {
    "pass": "有人经过",
    "stay": "有人逗留",
    "ring": "有人按铃",
    "bell": "有人按铃",
    "doorbell": "有人按铃",
    "peoplemotion": "有人出现",
    "objectmotion": "画面变动",
    "package": "快递动态",
    "face": "人脸识别",
}


def rc4_drop1024(key: bytes, data: bytes) -> bytes:
    s = list(range(256))
    j = 0
    klen = len(key)
    for i in range(256):
        j = (j + s[i] + key[i % klen]) & 0xFF
        s[i], s[j] = s[j], s[i]
    i = j = 0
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


def aes_cbc_decrypt_pkcs7(key: bytes, iv: bytes, ciphertext: bytes) -> bytes:
    dec = Cipher(algorithms.AES(key), modes.CBC(iv)).decryptor()
    plain = dec.update(ciphertext) + dec.finalize()
    if plain:
        pad = plain[-1]
        if 1 <= pad <= 16 and plain[-pad:] == bytes([pad]) * pad:
            plain = plain[:-pad]
    return plain


def translate_label(event_type: str) -> str:
    parts = [p.strip() for p in re.split(r"[:|, ]+", event_type or "") if p.strip()]
    labels = []
    for p in parts:
        lbl = LABEL_MAP.get(p.lower(), p)
        if lbl not in labels:
            labels.append(lbl)
    return "_".join(labels[:2]) or "门前动态"


class MiDoorbellCloud:
    def __init__(self, user_id: str, pass_token: str, region: str = "cn") -> None:
        self.user_id = user_id
        self.pass_token = pass_token
        self.region = region.lower()
        self.service_token = ""
        self.ssecurity = ""

    def _host(self, sub: str) -> str:
        if self.region and self.region != "cn":
            return f"https://{self.region}.{sub}.smartcamera.api.io.mi.com"
        return f"https://{sub}.smartcamera.api.io.mi.com"

    def refresh_session(self) -> None:
        jar = http.cookiejar.CookieJar()
        opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
        url = (
            "https://account.xiaomi.com/pass/serviceLogin"
            f"?sid=xiaomiio&_json=true&passive=true&hidden=false&userId={urllib.parse.quote(self.user_id)}"
        )
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": UA_SSO,
                "Cookie": f"userId={self.user_id}; passToken={self.pass_token}",
            },
        )
        raw = opener.open(req, timeout=15).read().decode("utf-8", errors="replace")
        if raw.startswith("&&&START&&&"):
            raw = raw[len("&&&START&&&"):]
        data = json.loads(raw)
        if data.get("code") != 0 or not data.get("location"):
            raise RuntimeError(f"passToken 登录失败: {data}")
        self.ssecurity = str(data["ssecurity"])
        opener.open(urllib.request.Request(data["location"], headers={"User-Agent": UA_SSO}), timeout=15).read()
        for c in jar:
            if c.name == "serviceToken" and c.value:
                self.service_token = c.value
        if not (self.service_token and self.ssecurity):
            raise RuntimeError("未能获取 serviceToken 或 ssecurity")

    def _cookie_header(self) -> str:
        return (
            f"userId={self.user_id}; yetAnotherServiceToken={self.service_token}; "
            f"serviceToken={self.service_token}; locale=zh_CN; timezone=GMT+08:00; "
            "is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
        )

    def rc4_get(self, sub: str, path: str, payload: dict, include_token: bool = False, retry: bool = True) -> bytes:
        if not (self.service_token and self.ssecurity):
            self.refresh_session()
        data_str = json.dumps(payload, separators=(",", ":"), ensure_ascii=False)
        nonce_bytes = os.urandom(8) + struct.pack(">I", int(time.time() * 1000) // 60000)
        nonce = base64.b64encode(nonce_bytes).decode("ascii")
        s_nonce_bytes = hashlib.sha256(base64.b64decode(self.ssecurity) + nonce_bytes).digest()
        s_nonce = base64.b64encode(s_nonce_bytes).decode("ascii")

        def sign(params: dict[str, str]) -> str:
            parts = ["GET", path] + [f"{k}={params[k]}" for k in sorted(params)] + [s_nonce]
            return base64.b64encode(hashlib.sha1("&".join(parts).encode()).digest()).decode("ascii")

        p = {"data": data_str}
        p["rc4_hash__"] = sign(p)
        enc = {k: base64.b64encode(rc4_drop1024(s_nonce_bytes, v.encode())).decode("ascii") for k, v in p.items()}
        enc["signature"] = sign(enc)
        enc["_nonce"] = nonce
        if include_token:
            enc["ssecurity"] = self.ssecurity
            enc["yetAnotherServiceToken"] = self.service_token

        url = f"{self._host(sub)}{path}?{urllib.parse.urlencode(enc)}"
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": UA_APP,
                "Accept-Encoding": "identity",
                "x-xiaomi-protocal-flag-cli": "PROTOCAL-HTTP2",
                "MIOT-ENCRYPT-ALGORITHM": "ENCRYPT-RC4",
                "Cookie": self._cookie_header(),
            },
        )
        try:
            raw = urllib.request.urlopen(req, timeout=20).read()
        except urllib.error.HTTPError as exc:
            if exc.code == 401 and retry:
                self.refresh_session()
                return self.rc4_get(sub, path, payload, include_token=include_token, retry=False)
            raise
        trimmed = raw.strip()
        if trimmed.startswith((b"{", b"#EXTM3U", b"\xff\xd8")):
            return raw
        try:
            return rc4_drop1024(s_nonce_bytes, base64.b64decode(trimmed))
        except Exception:
            return raw

    def list_events(self, did: str, model: str, begin_ms: int, end_ms: int, max_pages: int = 10) -> list[dict]:
        collected: list[dict] = []
        seen: set[str] = set()
        cur_end = end_ms
        is_doorbell = any(k in model.lower() for k in (".cateye.", ".lock.", "doorbell"))
        for _ in range(max_pages):
            payload = {
                "did": did,
                "model": model,
                "doorBell": is_doorbell,
                "eventType": "Default",
                "needMerge": True,
                "sortType": "DESC",
                "region": self.region.upper(),
                "language": "zh_CN",
                "beginTime": begin_ms,
                "endTime": cur_end,
                "limit": 50,  # 严禁超过 50
            }
            resp = json.loads(self.rc4_get("business", "/common/app/get/eventlist", payload).decode("utf-8"))
            if resp.get("code") != 0:
                raise RuntimeError(f"eventlist 报错: code={resp.get('code')} {resp.get('description')}")
            data = resp.get("data") or {}
            units = data.get("thirdPartPlayUnits") or []
            added = 0
            for u in units:
                fid = str(u.get("fileId") or "")
                if fid and fid not in seen:
                    seen.add(fid)
                    collected.append(u)
                    added += 1
            next_t = int(data.get("nextTime") or 0)
            if not data.get("isContinue") or added == 0 or next_t <= begin_ms or next_t >= cur_end:
                break
            cur_end = next_t - 1
        return collected

    def download_event_mp4(self, did: str, model: str, event: dict, out_path: Path) -> None:
        m3u8_text = self.rc4_get(
            "business",
            "/common/app/m3u8",
            {
                "did": did,
                "model": model,
                "fileId": str(event["fileId"]),
                "isAlarm": bool(event.get("isAlarm", True)),
                "videoCodec": "H265",
            },
            include_token=True,
        ).decode("utf-8", errors="replace")

        key_cache: dict[str, bytes] = {}
        cur_key, cur_iv = b"", b""
        segs: list[tuple[str, bytes, bytes]] = []
        for raw_line in m3u8_text.splitlines():
            line = raw_line.strip()
            if line.startswith("#EXT-X-KEY:"):
                m = re.search(r'URI="([^"]+)"(?:.*IV=0x([0-9A-Fa-f]+))?', line)
                if m:
                    key_uri = m.group(1)
                    if m.group(2):
                        cur_iv = bytes.fromhex(m.group(2))
                    if key_uri not in key_cache:
                        kreq = urllib.request.Request(key_uri, headers={"Cookie": self._cookie_header()})
                        key_cache[key_uri] = urllib.request.urlopen(kreq, timeout=15).read()
                    cur_key = key_cache[key_uri]
            elif line.startswith(("https://", "http://")):
                segs.append((line, cur_key, cur_iv))

        if not segs:
            raise RuntimeError(f"事件 {event['fileId']} 的 m3u8 中无视频分片")

        def fetch_one(item: tuple[int, str, bytes, bytes]) -> tuple[int, bytes]:
            idx, seg_url, key, iv = item
            sreq = urllib.request.Request(seg_url, headers={"Cookie": self._cookie_header()})
            raw = urllib.request.urlopen(sreq, timeout=25).read()
            if len(key) == 16 and len(iv) == 16 and raw[4:8] != b"ftyp":
                raw = aes_cbc_decrypt_pkcs7(key, iv, raw)
            if raw[4:8] != b"ftyp":
                raise RuntimeError(f"分片 {idx} 解密校验失败")
            return idx, raw

        with tempfile.TemporaryDirectory(prefix="doorbell_") as td:
            td_path = Path(td)
            with ThreadPoolExecutor(max_workers=4) as pool:
                results = sorted(pool.map(fetch_one, [(i, u, k, iv) for i, (u, k, iv) in enumerate(segs)]))
            seg_files: list[Path] = []
            for idx, data in results:
                p = td_path / f"seg_{idx:03d}.mp4"
                p.write_bytes(data)
                seg_files.append(p)

            list_file = td_path / "list.txt"
            list_file.write_text("".join(f"file '{p.as_posix()}'\n" for p in seg_files), encoding="utf-8")

            out_path.parent.mkdir(parents=True, exist_ok=True)
            tmp_out = out_path.with_suffix(".part.mp4")
            subprocess.run(
                [
                    "ffmpeg", "-y", "-loglevel", "error",
                    "-f", "concat", "-safe", "0", "-i", str(list_file),
                    "-c", "copy", "-tag:v", "hvc1", "-movflags", "+faststart",
                    str(tmp_out),
                ],
                check=True,
            )
            os.replace(tmp_out, out_path)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--hours", type=int, default=36, help="回溯小时数（默认36h防漏抓）")
    args = ap.parse_args()

    uid = os.environ["MI_USER_ID"]
    pass_token = os.environ["MI_PASS_TOKEN"]
    did = os.environ["MI_DOORBELL_DID"]
    model = os.environ.get("MI_DOORBELL_MODEL", "madv.cateye.dlc5jz")
    export_dir = Path(os.environ.get("EXPORT_DIR", "./doorbell_exports"))
    state_file = export_dir / ".exported_ids.json"

    exported: set[str] = set()
    if state_file.exists():
        exported = set(json.loads(state_file.read_text(encoding="utf-8")))

    cli = MiDoorbellCloud(uid, pass_token, region="cn")
    now_ms = int(time.time() * 1000)
    begin_ms = now_ms - args.hours * 3600 * 1000
    events = cli.list_events(did, model, begin_ms, now_ms + 999)
    print(f"拉取到 {len(events)} 条事件，已归档 {len(exported)} 条")

    for ev in reversed(events):  # 从旧到新导出
        fid = str(ev["fileId"])
        if fid in exported:
            continue
        dt = datetime.fromtimestamp(int(ev["createTime"]) / 1000.0, tz=TZ)
        day_dir = export_dir / dt.strftime("%Y-%m-%d")
        label = translate_label(str(ev.get("eventType") or ""))
        dur = max(1, int(round(float(ev.get("duration") or 0))))
        out_mp4 = day_dir / f"{dt.strftime('%Y%m%d_%H%M%S')}_{label}_{dur}s_{fid}.mp4"
        cli.download_event_mp4(did, model, ev, out_mp4)
        exported.add(fid)
        state_file.parent.mkdir(parents=True, exist_ok=True)
        state_file.write_text(json.dumps(sorted(exported), indent=2), encoding="utf-8")
        print(f"已导出: {out_mp4}")
        time.sleep(0.3)


if __name__ == "__main__":
    main()
```

---

## 8. 路线 B：如果同机跑着 CamDeck 的 `go2rtc`（最省事的 5 行调用）

本项目定制引擎 [events.go](../engine_patch/new_files/internal/xiaomi/events.go) 已经把 RC4 签名、自动翻页、AES 解密、`hev1 -> hvc1` 修补和 Token 自动刷新全部封装成了本地回环 HTTP API（仅监听 `127.0.0.1:1984`）：

| 本地接口 | 用途 |
| :--- | :--- |
| `GET /api/xiaomi/events?id=<UID>&region=cn&did=<DID>&model=<MODEL>&days=2&limit=200` | 返回事件 JSON 列表（已自动翻页、每页 `<=50`） |
| `GET /api/xiaomi/events/m3u8?id=<UID>&region=cn&did=<DID>&model=<MODEL>&fileId=<FID>&isAlarm=1` | 返回**已脱密、可直接喂给 `ffmpeg`** 的本地 m3u8 |
| `GET /api/xiaomi/events/img?id=<UID>&region=cn&did=<DID>&fileId=<FID>&stoId=<IMG_STO_ID>` | 直接返回已解密 JPEG 缩略图 |

此时导出任意一条门铃视频只需一条命令（零加密代码）：
```bash
ffmpeg -y -i "http://127.0.0.1:1984/api/xiaomi/events/m3u8?id=<UID>&region=cn&did=<DID>&model=madv.cateye.dlc5jz&fileId=<FID>&isAlarm=1" \
  -c copy -movflags +faststart output.mp4
```
