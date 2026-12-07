# CamDeck NAS / Docker 部署指南

CamDeck 提供原生多架构 Docker 镜像（`linux/amd64` + `linux/arm64`），适用于 **群晖（Synology）、飞牛（fnOS）、绿联（UGREEN）、极空间（ZSpace）、威联通（QNAP）、Unraid、软路由与 Linux 服务器**。

---

## 核心特性

- **单端口看全部画面**：内置同源安全反向代理与 WebSocket 隧道（`/go2rtc/*`），浏览器只需访问 `8787` 端口即可观看多路实时画面（MSE H.265 / WebRTC）、控制云台与回看 SD 卡，**不对外暴露 `go2rtc` 的 `1984` 管理端口与账号凭据**；天然支持 Nginx / 群晖反代 / Lucky / Cloudflare Tunnel 的 HTTPS（`wss://`）。
- **开机自动预注册 RTSP 流**：NAS 重启后后台自动为已登录账号注册所有摄像机（含 26 款双摄独立通道）的按需 RTSP 流（默认 `8554` 端口），**Home Assistant / Frigate / 群晖 Surveillance Station / NVR 无需人工打开网页即可自动重连**。
- **SD 卡时间轴与 `1× / 4× / 16×` 平滑倍速回放**：内置 `v0.4.4+` 壁钟锁相环平滑倍速引擎，支持直接在浏览器查看日期、点击时间轴秒寻与倍速快进。
- **内置 FFmpeg 无损录像 & H.264 兜底**：镜像已内置 `ffmpeg`，支持零转码 MP4 录像直存 `/data/recordings`；当浏览器不支持 H.265 时可自动兜底转码 H.264。
- **内置 Web 鉴权与防爆破**：配置 `CAMDECK_PASSWORD` 后自动启用 HMAC-SHA256 `HttpOnly` 会话 Cookie 门禁与登录限流（每分钟最多 10 次失败），并支持可选 RTSP 端口账号密码（`CAMDECK_RTSP_USER` / `CAMDECK_RTSP_PASSWORD`）。

---

## 一、Docker Compose 一键部署（推荐）

新建目录（例如 `/volume1/docker/camdeck`），将仓库根目录的 [`docker-compose.yml`](../docker-compose.yml) 复制进去：

```yaml
services:
  camdeck:
    image: ghcr.io/lovemelong1/camdeck:latest
    container_name: camdeck
    restart: unless-stopped
    network_mode: host
    volumes:
      - ./data:/data
    environment:
      TZ: Asia/Shanghai
      CAMDECK_PORT: "8787"
      CAMDECK_RTSP_PORT: "8554"
      CAMDECK_WEBRTC_PORT: "8555"
      # 建议开启 Web 登录密码（不设置则局域网免密直开）
      CAMDECK_USER: "admin"
      CAMDECK_PASSWORD: "请替换成你的强密码"
```

启动容器：

```bash
docker compose up -d
```

打开浏览器访问 `http://<你的NAS局域网IP>:8787`，解锁后点击左上角 **「+ 登录」**，用手机「米家 App」扫码登录小米账号即可自动加载全部摄像机。

> **为什么推荐 `network_mode: host`？**
> 1. 局域网内摄像机可走低延迟直连（无需绕云中继）；
> 2. WebRTC UDP 端口无需额外配置 NAT 候选地址。
>
> 如果你的 NAS（例如部分云主机或端口冲突环境）需要使用 **Bridge 桥接模式**，请注释 `network_mode: host`，改为映射端口：
> ```yaml
> ports:
>   - "8787:8787"
>   - "8554:8554"
>   - "8555:8555/tcp"
>   - "8555:8555/udp"
> environment:
>   CAMDECK_WEBRTC_CANDIDATES: "192.168.1.100:8555"  # 改为你的 NAS 局域网 IP
> ```

---

## 二、常见 NAS 图形界面部署要点

- **群晖（Container Manager）**：进入「项目 → 新增」，粘贴上方 `docker-compose.yml` 即可；持久化目录 `./data` 建议建在 `/volume1/docker/camdeck/data`。
- **飞牛（fnOS）**：进入「Docker → Compose → 新增项目」，选择存放路径并粘贴 `docker-compose.yml`，一键构建启动。
- **绿联 / 极空间 / 威联通**：拉取 `ghcr.io/lovemelong1/camdeck:latest`，网络选择 `host`（或映射 `8787`、`8554`），挂载持久化目录到容器 `/data`，按需填写 `CAMDECK_PASSWORD` 环境变量即可。

---

## 三、接入 Home Assistant / Frigate / 群晖监控

登录一次小米账号后，点击网页顶部 **「📡 RTSP」** 按钮即可查看全部摄像机的标准 RTSP 地址（支持一键复制 YAML）：

```text
rtsp://<NAS_IP>:8554/cam_<设备DID>
# 双摄机型的第 2 固定镜头：
rtsp://<NAS_IP>:8554/cam_<设备DID>_ch2
```

- 所有 RTSP 流均为 **按需拉流**，无人观看时不占带宽与 CPU；
- 如果设置了 `CAMDECK_RTSP_USER` 和 `CAMDECK_RTSP_PASSWORD`，地址格式为 `rtsp://<用户>:<密码>@<NAS_IP>:8554/cam_<设备DID>`。

---

## 四、反向代理与 HTTPS 公网访问

通过 Nginx / 群晖反向代理 / Lucky / Cloudflare Tunnel 用域名访问时，需要做两步配置：

1. 在环境变量中放行你的域名（防止 DNS Rebinding 攻击）：
   ```yaml
   CAMDECK_ALLOWED_HOSTS: "cam.example.com"
   ```
2. 在反向代理中开启 **WebSocket 支持**（`Upgrade` / `Connection` 头透传）并透传 `Host` 与 `X-Forwarded-Proto`：
   ```nginx
   location / {
       proxy_pass http://127.0.0.1:8787;
       proxy_http_version 1.1;
       proxy_set_header Upgrade $http_upgrade;
       proxy_set_header Connection "upgrade";
       proxy_set_header Host $host;
       proxy_set_header X-Forwarded-Proto $scheme;
       proxy_read_timeout 3600s;
   }
   ```
3. **公网暴露务必设置强密码 `CAMDECK_PASSWORD`**，且不建议直接将 `8554`（RTSP）端口暴露到公网（如需使用 RTSP 建议配合 `CAMDECK_RTSP_USER` / `CAMDECK_RTSP_PASSWORD` 或仅在局域网 / Tailscale / WireGuard 内访问）。

---

## 五、环境变量完整说明

| 变量名 | 默认值 | 说明 |
|---|---|---|
| `CAMDECK_PORT` | `8787` | Web 监控台与同源流代理端口 |
| `CAMDECK_RTSP_PORT` | `8554` | 标准 RTSP 转发端口 |
| `CAMDECK_WEBRTC_PORT` | `8555` | WebRTC 媒体端口（TCP/UDP） |
| `CAMDECK_GO2RTC_PORT` | `1984` | 容器内部 `127.0.0.1` 引擎端口（不对外暴露） |
| `CAMDECK_USER` | `admin` | Web 登录用户名（需配合 `CAMDECK_PASSWORD` 生效） |
| `CAMDECK_PASSWORD` | 空（不开启） | Web 访问密码，设置后自动开启 Cookie 鉴权与防爆破限流 |
| `CAMDECK_RTSP_USER` | 空 | 可选：RTSP 端口认证用户名 |
| `CAMDECK_RTSP_PASSWORD` | 空 | 可选：RTSP 端口认证密码 |
| `CAMDECK_ALLOWED_HOSTS` | 空 | 反向代理域名白名单，逗号分隔（如 `cam.example.com,nas.local`） |
| `CAMDECK_WEBRTC_CANDIDATES` | 空 | Bridge 模式下 WebRTC 外网/局域网候选地址（如 `192.168.1.100:8555`） |
| `TZ` | `Asia/Shanghai` | 容器时区（影响录像文件名与时间轴显示） |

---

## 六、本地自行构建镜像

```bash
# 海外 / 直连环境
docker build -t camdeck:local .

# 中国大陆网络可加速 Go 模块下载
docker build --build-arg GOPROXY=https://goproxy.cn,direct -t camdeck:local .
```
