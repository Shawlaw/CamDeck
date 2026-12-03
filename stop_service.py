#!/usr/bin/env python3
"""Gracefully stop running ImiCamera Viewer background server."""

import platform
import urllib.request


def main() -> None:
    stopped = False
    try:
        req = urllib.request.Request("http://127.0.0.1:8787/api/shutdown", method="POST")
        with urllib.request.urlopen(req, timeout=2.5) as resp:
            stopped = resp.status == 200
    except Exception:
        stopped = False

    if platform.system() == "Windows":
        try:
            import ctypes
            msg = (
                "ImiCamera 后台监控服务与 go2rtc 流引擎已安全停止。"
                if stopped
                else "当前未检测到正在运行的 ImiCamera 后台服务。"
            )
            ctypes.windll.user32.MessageBoxW(0, msg, "ImiCamera 监控台", 0x40)
        except Exception:
            pass


if __name__ == "__main__":
    main()
