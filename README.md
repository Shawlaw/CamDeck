<p align="center">
  <img src="assets/logo.png" width="120" height="120" alt="CamDeck Logo" />
</p>

<h1 align="center">CamDeck</h1>

<p align="center">
  <strong>小米 / 创米摄像机原生桌面监控客户端（Windows 64/32 位主力，同步支持 macOS，附 iOS / iPadOS 源码）</strong>
</p>

<p align="center">
  <a href="https://github.com/lovemelong1/CamDeck/releases/latest">
    <img src="https://img.shields.io/github/v/release/lovemelong1/CamDeck?label=Release&color=10B981" alt="Latest Release" />
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/License-MIT-3B82F6" alt="MIT License" />
  </a>
  <img src="https://img.shields.io/badge/Platform-Win%20x64%20%7C%20Win%20x86%20%7C%20macOS%20%7C%20iOS-334155" alt="Platforms" />
</p>

因为官方原版创米 Windows 客户端仍停留在十年前的旧架构，在 Windows 高分屏下发虚、多开几路高清也狂吃 CPU，所以基于定制 `go2rtc` 和 `libmpv` 重新做了一套原生桌面端。不用给摄像机刷固件，支持小米官方扫码登录，装完就能直接看多路实时画面和回看录像。

---

## 与原版创米 Windows 客户端的主要区别

| 项目 | 原版创米 Windows 端 | CamDeck |
|---|---|---|
| **架构** | 旧版 32 位 | **原生 64 位主力**（同时提供 Win10/11 32 位兼容版与 Apple Silicon macOS 版） |
| **高分屏显示** | 缩放发虚 | 支持 Windows Per-Monitor V2 DPI 适配与矢量图标 |
| **解码方式** | 旧渲染管线 | `libmpv` 原生硬解，Windows 走 D3D11 硬件解码，Mac 走 VideoToolbox |
| **操作方式** | 快捷操作较少 | 空格播放/待机、上下键调音量、Ctrl+滚轮按指针放大、Ctrl+拖动换位 |
| **回看与录像** | 入口分散 | 常驻底部紧凑 SD 卡 `1×/4×/16×` 时间轴 + 悬浮云台摇杆 + 原画 MP4 直录 |
| **待机与开源** | 闭源、更新停滞 | 不看的画面默认待机不拉流；MIT 开源，代码和补丁全部公开 |

---

## 界面截图

### 深色 4 宫格（黑白皮肤与主屏高亮）
![CamDeck 深色 4 宫格](docs/screenshots/camdeck_dark_grid.png)

### 浅色主副屏 + 底部 SD 卡时间轴回看
![CamDeck 浅色主题与 SD 卡时间轴回看](docs/screenshots/camdeck_light_playback.png)

---

## 主要功能

- **多路布局与双皮肤**：单屏、4 宫格、左右/上下主副屏、9 宫格；深色与浅色两套皮肤，顶部一键切换。
- **按需播放**：不看的画面保持待机状态，不拉流也不解码；点一下播放或按空格即可切换。
- **常用桌面操作**：
  - `Space`：当前画面播放 / 待机（SD 卡回看时为暂停 / 继续）
  - `↑` / `↓`：调节音量 ±5%，`M` 静音切换（取消静音后标题栏展开音量滑块，也支持滚轮微调）
  - `Ctrl + 滚轮`（Mac 支持 `Cmd`）：按鼠标所在位置放大画面，放大后可左键拖动平移
  - `Ctrl + 左键拖动`：多宫格下直接拖动交换画面位置；双击任意画面单屏放大或还原
- **悬浮云台摇杆与外网远程查看**：支持局域网低延迟直连云台控制；外出使用蜂窝网络或异地 Wi-Fi 时自动通过 P2P 打洞与云中继远程连接家中摄像机。
- **回看与录制**：
  - **常驻底部 SD 卡时间轴**：默认常驻底部直接拖拽快寻与点击跳转，支持按天切换、缩放、`1× / 4× / 16×` 倍速与一键「实时」回播。
  - **门铃与云端事件录像**：支持叮零门铃/猫眼及小米摄像头云端事件分页拉取、缩略图解密预览与全平台 HEVC 播放（附 [门铃云端录像定时导出文档](docs/doorbell_cloud_video_export_guide.md)）。
  - **本地录像与截图**：零转码直录原画质 MP4，支持一键按原分辨率截图。
- **平台支持与实测数据**：
  - **Windows 10 / 11 (64-bit & 32-bit)**：主力测试平台，均提供安装版 `Setup.exe` 与免安装绿色便携包 `Portable.zip`。
    - *Windows 同机同卡 20 轮实测（Ryzen 5 5600G + RTX 4070 SUPER，任务管理器同口径，CamDeck 含 `go2rtc` 整套进程 vs 原版 32 位 WOW64 `IMI Camera`）*：
      - **单路实时**：CPU 均值 **0.24%**（峰值 0.67%） vs **9.14%**（峰值 9.46%，约低 **97%**）；GPU 任务管理器口径 **10.67%** vs **7.34%**（CamDeck 默认启用 `spline36/catmull_rom` 锐利缩放，单路 GPU 略高约 3%）；物理工作集 **351 MB** vs **276 MB**
      - **多路同屏**：CPU 均值 **1.05%**（峰值 1.77%） vs **13.70%**（峰值 15.50%，约低 **92%**）；GPU 任务管理器口径 **12.07%**（峰值 17.49%） vs **17.90%**（峰值 22.97%，约低 **33%**）；物理工作集 **448 MB** vs **450 MB**（基本持平）
    - 可运行仓库内的 `tools/bench_win_compare.bat` 在自己机器上复测。
  - **macOS (Apple Silicon)**：提供独立 `.dmg`（无需 Python 或 Homebrew）；实测在 Apple M1 上单开 1 路 H.265 实时监控（15 秒采样）时，CamDeck 整套进程内存约 **286 MB**（对比 Mac 运行米家 App 约 **689 MB**，少约 58%），系统能耗指标 **13.6 vs 16.8**。
  - **iOS / iPadOS 原生端（`ios_native/`）**：支持原生音频开关、智能画质按需切换、低发热节能优化、无缝全屏切换以及 iPad 横屏防遮挡停靠布局（源码附于仓库，供 Xcode 自行编译）。

---

## 下载与安装

前往 [Releases](../../releases) 下载对应压缩包或安装程序，无需额外安装 Python 或 FFmpeg：

| 平台 | 文件 | 说明 |
|---|---|---|
| **Windows 10 / 11 (64 位 x64)** | `CamDeck-0.4.2-Win10-x64-Setup.exe`<br>`CamDeck-0.4.2-Win10-x64-Portable.zip` | 主力推荐，Qt6 + 64 位硬解，安装版或绿色便携版（内置老显卡/无 Vulkan 兜底库） |
| **Windows 10 / 11 (32 位 x86)** | `CamDeck-0.4.2-Win10-x86-Setup.exe`<br>`CamDeck-0.4.2-Win10-x86-Portable.zip` | 适配 32 位 Windows 10 / 11 电脑（Qt5 + 32 位硬解，零依赖） |
| **macOS 15+ (Apple Silicon)** | `CamDeck-0.4.2-macOS-arm64.dmg` | Apple Silicon 独立版（支持 macOS 15 Sequoia 及以上全系系统；更早系统可从源码运行） |

### Windows 首次运行提示
免费开源版未购买商业代码签名证书，首次运行 `Setup.exe` 时若 Windows Defender SmartScreen 弹出「Windows 已保护你的电脑」，点击 **「更多信息」→「仍要运行」** 即可（也可先核对 Release 里的 `SHA256SUMS.txt` 校验值或直接自行从源码编译）。

### macOS 首次打开提示
免费开源版未购买 Apple 公证签名，下载后首次打开如果提示「已损坏」或「无法验证开发者」，将 `CamDeck.app` 拖入「应用程序」后在终端执行一次以下命令即可：

```bash
xattr -cr /Applications/CamDeck.app
```

---

## 快捷键一览

| 快捷键 / 手势 | 作用 |
|---|---|
| `Space` | 播放 / 待机（SD 回看时暂停 / 继续） |
| `←` / `→` | SD 回看精调 `-5s` / `+5s`（按住 `Shift` 为 `±30s`） |
| `↑` / `↓` | 音量 +5% / -5% |
| `M` | 静音 / 取消静音 |
| `Ctrl`（Mac `Cmd`）+ 滚轮 | 按鼠标位置放大 / 缩小画面 |
| 放大后左键拖动 | 平移查看细节 |
| `Ctrl`（Mac `Cmd`）+ 左键拖动 | 交换多宫格画面顺序 |
| 双击画面 | 单屏放大 / 还原 |
| `S` / `H` / `F11` | 折叠侧边栏 / 无边框模式 / 全屏 |
| `Ctrl+R` / `Ctrl+,` / `Esc` | 回看抽屉 / 设置 / 退出放大或全屏 |

---

## 隐私与说明

- **本地直连**：软件只在你的电脑与小米官方服务 / 局域网摄像机之间通信，不经过任何第三方服务器，也没有统计埋点。
- **数据存放**：账号配置、录像和截图仅保存在本机目录（Windows 在 `%LOCALAPPDATA%\CamDeck\` 或便携目录，macOS 在 `~/Library/Application Support/CamDeck/`）。
- **协议兼容**：兼容主流小米 / 创米摄像机（MISS / CS2 / TUTK 协议，H.264 / H.265）；遇到不兼容的型号欢迎提 Issue 反馈。

---

## 从源码运行与打包

<details>
<summary>展开查看开发者命令</summary>

- **构建定制 go2rtc 流引擎**：安装 Go 1.24+，运行 `python3 engine_patch/build_engine.py --target all`（生成 `bin/go2rtc`、`bin/go2rtc_sd4.exe` 与 32 位 `bin/go2rtc_win32.exe`）
- **运行桌面端**：安装 Python 3.11+ 与 `PySide6`（Windows 将 64 位 `libmpv-2.dll` 放到 `bin/`，macOS `brew install mpv`），运行 `python desktop_app.py`
- **打包 Windows 安装包与便携包**：`python build_win10_installer.py --arch all`（支持 `--arch x64` / `--arch x86` / `--arch all`）
- **打包 macOS 独立 `.app` 与 `.dmg`**：`python3 build_mac_app.py`
- **备用 Web 端**：`python3 server.py`
- **运行单元测试**：`python -m unittest discover -s tests -v`

</details>

---

## 致谢与免责声明

- 使用了 [go2rtc](https://github.com/AlexxIT/go2rtc)（定制补丁见 `engine_patch/go2rtc_camdeck.patch`）、[mpv / libmpv](https://mpv.io/)、[FFmpeg](https://ffmpeg.org/)、[Qt / PySide6](https://www.qt.io/)，详见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。
- 本项目按 [MIT License](LICENSE) 开源，为第三方个人作品，与小米集团及创米科技无任何官方关联，请仅用于管理您本人拥有权限的设备。
